// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A replica's visibility (ENG-60, ENG-61, GIT-28, GIT-30, FJ-18).
//!
//! A replica takes its source's visibility, mapped onto the destination and lowered to the
//! destination's ceiling, in the order its probe reports. A narrowing is written first, in
//! its own phase right after the sweeps and before any read or other write: an archived
//! replica is unarchived, narrowed and archived again, and a narrowing that fails halts the
//! repository. A repository the narrowing took out of the selection is then stopped. A
//! widening is written last, once everything else landed. A widening the destination drops
//! downgrades the instance's widening capability, once: its replicas stay private, which is
//! fail-closed, and are reported capped.

use strait_sdk::model::{ObjectKind, Origin, Repository, Visibility};
use strait_sdk::protocol::{
    Action, Outcome, ReadCopy, ReplicaObject, ReplicaRepository, Swept, WriteItem, Written,
};

use super::visibility_dropped;
use crate::replicate::capabilities::{ARCHIVING, Why};
use crate::replicate::drift::Access;
use crate::replicate::{Destination, Run, outcome_error, write_one};
use crate::store::{Authority, Replica, RepositoryStore, StopReason};
use crate::{ConnectorOperation, Error};

pub(crate) use crate::replicate::capabilities::WIDENING;

/// How open a visibility is: private, then internal, then public.
fn rank(visibility: Visibility) -> u8 {
    match visibility {
        Visibility::Private => 0,
        Visibility::Internal => 1,
        Visibility::Public => 2,
    }
}

/// The visibility a replica takes, and whether it is lower than its source's: a replica
/// its destination's ceiling or forge caps (ENG-60).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FinalVisibility {
    pub(crate) visibility: Visibility,
    pub(crate) capped: bool,
}

/// A replica's final visibility: the source's, mapped onto the destination (`public` to
/// public, `internal` and `private` to private), lowered to the ceiling, then to the
/// loosest value the destination's order holds; private when its probe reports none
/// (ENG-60).
pub(crate) fn final_visibility(
    source: Visibility,
    ceiling: Visibility,
    order: &[Visibility],
) -> FinalVisibility {
    let mapped = match source {
        Visibility::Public => Visibility::Public,
        Visibility::Internal | Visibility::Private => Visibility::Private,
    };
    let limit = if rank(ceiling) < rank(mapped) {
        ceiling
    } else {
        mapped
    };
    let visibility = order
        .iter()
        .copied()
        .filter(|held| rank(*held) <= rank(limit))
        .max_by_key(|held| rank(*held))
        .unwrap_or(Visibility::Private);
    FinalVisibility {
        visibility,
        capped: rank(visibility) < rank(mapped),
    }
}

impl Destination {
    /// The final visibility of a replica of `repository` here, by this destination's
    /// ceiling and its probe's order.
    pub(crate) fn final_visibility(&self, repository: &Repository) -> FinalVisibility {
        final_visibility(repository.visibility, self.ceiling, &self.visibilities)
    }
}

/// What a change of a replica's visibility came to.
enum Change {
    Done,
    /// The destination kept the replica as it was: its visibility was dropped.
    Dropped,
    /// The replica was found at it already.
    Unchanged,
    /// The replica can't be read: it is `disconnected` or `missing` now.
    Lost,
    /// A failure the next cycle may not meet.
    Transient(Outcome),
    Refused(Outcome),
}

/// The loosest visibility a replica may be at: the one Strait gave it, or a widening asked
/// for whose outcome isn't known, which may have landed (ENG-61).
fn loosest(replica: &Replica) -> Visibility {
    match replica.widening {
        Some(widening) if rank(widening) > rank(replica.visibility) => widening,
        _ => replica.visibility,
    }
}

/// Whether a replica looser than its source waits for a person to narrow it: halted, and its
/// destination refused to.
fn gave_up(replica: &Replica) -> bool {
    replica.authority == Authority::Halted && replica.narrowing_refused
}

/// Whether a failure may pass by itself: the forge failing or limiting, never refusing.
fn transient(outcome: &Outcome) -> bool {
    matches!(outcome, Outcome::Unavailable | Outcome::RateLimited { .. })
}

impl Run<'_> {
    /// The visibility to give a replica of `repository` now: its final visibility, private
    /// while the instance's widening capability is downgraded (FJ-18).
    pub(super) fn visibility_now(
        &self,
        destination: &Destination,
        repository: &Repository,
    ) -> Result<FinalVisibility, Error> {
        let wanted = destination.final_visibility(repository);
        if wanted.visibility != Visibility::Private && self.lowered(destination, None, WIDENING)? {
            return Ok(FinalVisibility {
                visibility: Visibility::Private,
                capped: true,
            });
        }
        Ok(wanted)
    }

    /// Whether a replica is looser than it may be, or a narrowing left it unarchived: a
    /// narrowing of it waits, and nothing else of its repository is written to it before
    /// that lands, so that no content its source made private reaches it, and none reaches
    /// a replica someone archived while its archive is lifted (ENG-7, ENG-61).
    pub(crate) fn narrowing_waits(
        &self,
        destination: &Destination,
        swept: &Swept,
    ) -> Result<bool, Error> {
        let Some(replica) = self
            .store
            .replica(&swept.repository.origin, &destination.id)?
        else {
            return Ok(false);
        };
        let wanted = destination.final_visibility(&swept.repository).visibility;
        Ok(rank(loosest(&replica)) > rank(wanted)
            || self.rearchives(destination, Some(swept), &replica)?)
    }

    /// Whether the archive a replica is owed is restored now, and holds back every other
    /// write to it until it is. One the destination refuses waits for the role it takes to
    /// be back, and holds back nothing (ENG-37, ENG-79); but where the source of `swept`
    /// isn't archived, a person archived the replica, and it gets nothing before that archive
    /// is back (ENG-7).
    pub(super) fn rearchives(
        &self,
        destination: &Destination,
        swept: Option<&Swept>,
        replica: &Replica,
    ) -> Result<bool, Error> {
        if !replica.rearchive {
            return Ok(false);
        }
        if swept.is_some_and(|swept| !swept.repository.archived) {
            return Ok(true);
        }
        Ok(!self.lowered(destination, Some(&replica.key.key), ARCHIVING)?)
    }

    /// A destination's narrowing phase (ENG-61, ENG-7): every replica that may be looser than
    /// its final visibility is narrowed, a `stopped` one included, since fail-closed wins over
    /// leaving a replica as is, a `halted` one too, which stays halted (ADR 0006), and a
    /// `disconnected` one once an access check reads it again; an archive a narrowing has yet to restore is restored; then each replica whose
    /// repository left the selection is stopped. A narrowing that fails for good halts the
    /// repository, and isn't asked for again before its source narrows anew; one the forge
    /// failing kept from landing is written next cycle, and its repository isn't stopped
    /// before it.
    ///
    /// On a destination whose queue is still at an earlier cycle's write, that queue keeps
    /// what it may be in the middle of: the archive it lifted, and a widening it asked for,
    /// which the state still names once the replica is narrowed.
    pub(crate) async fn narrow(
        &mut self,
        destination: &Destination,
        repositories: &[Swept],
    ) -> Result<(), Error> {
        let busy = destination.reach.is_busy();
        for (place, swept) in repositories.iter().enumerate() {
            if self.stopping() {
                return self.narrowings_wait(destination, &repositories[place..]);
            }
            let origin = &swept.repository.origin;
            let Some(mut replica) = self.store.replica(origin, &destination.id)? else {
                continue;
            };
            let wanted = destination.final_visibility(&swept.repository).visibility;
            let rearchives = !busy && self.rearchives(destination, Some(swept), &replica)?;
            let pending = rank(loosest(&replica)) > rank(wanted) || rearchives;
            // A replica Strait lost access to, whatever the selection says of it now, is
            // narrowed once it is readable again (ENG-32).
            if replica.authority == Authority::Disconnected && pending {
                if !self.writable(destination, origin).await? {
                    continue;
                }
                match self.store.replica(origin, &destination.id)? {
                    Some(readable) => replica = readable,
                    None => continue,
                }
            }
            match replica.authority {
                authority if authority.writes() => {}
                // A halted replica waits for a person, but is narrowed, and gets its archive
                // back.
                Authority::Stopped | Authority::Halted => {}
                _ => continue,
            }
            let looser = rank(loosest(&replica)) > rank(wanted);
            if !looser && replica.narrowing_refused {
                self.store
                    .set_narrowing_refused(origin, &destination.id, false)?;
            }
            let mut narrowed = false;
            if looser && !gave_up(&replica) {
                match self
                    .change_visibility(destination, swept, &replica, wanted)
                    .await?
                {
                    Change::Done => {
                        narrowed = true;
                        self.report.narrowed += 1;
                        tracing::warn!(
                            repository = %origin.key,
                            destination = %destination.id.destination,
                            visibility = %wanted,
                            "narrowed: the source's visibility narrowed"
                        );
                    }
                    // The replica is private already: what is left is its archive.
                    Change::Unchanged => {
                        if rearchives {
                            self.restore_archive(destination, origin, &replica).await?;
                        }
                    }
                    Change::Lost => continue,
                    Change::Transient(outcome) => {
                        tracing::warn!(
                            repository = %origin.key,
                            destination = %destination.id.destination,
                            "the narrowing hasn't landed, and is tried again: {outcome}"
                        );
                        self.failure();
                        continue;
                    }
                    Change::Refused(outcome) => {
                        self.halt_looser(destination, swept, &replica, &outcome)?;
                        continue;
                    }
                    // A narrowing never asks for what a destination forces.
                    Change::Dropped => {
                        let outcome = Outcome::refused("a narrowing the destination kept");
                        self.halt_looser(destination, swept, &replica, &outcome)?;
                        continue;
                    }
                }
            } else if rearchives {
                // What an earlier narrowing left unarchived: a narrowing this cycle
                // tried already.
                self.restore_archive(destination, origin, &replica).await?;
            }
            // One its queue may be writing to is stopped only for what it was narrowed for,
            // which later cycles couldn't tell.
            let left = !destination.selection.selects(&swept.repository) && (narrowed || !busy);
            if left && replica.authority.writes() {
                let reason = if narrowed {
                    StopReason::CannotHold
                } else {
                    StopReason::Deselected
                };
                let now = self.clock.now();
                if !self.store.stop(origin, &destination.id, reason, now)? {
                    // Its queue, still running, halted it meanwhile.
                    continue;
                }
                self.report.stopped += 1;
                tracing::info!(
                    repository = %origin.key,
                    destination = %destination.id.destination,
                    reason = reason.as_str(),
                    "stopped: the repository left the selection, and its replica is kept"
                );
            }
        }
        if busy {
            return Ok(());
        }
        self.restore_unswept(destination, repositories).await
    }

    /// Says how many of `repositories` have a replica left more open than its source once
    /// the narrowing phase ran out of time: its destination's drain starts with them, or
    /// the next cycle does.
    fn narrowings_wait(
        &self,
        destination: &Destination,
        repositories: &[Swept],
    ) -> Result<(), Error> {
        let mut replicas = 0;
        for swept in repositories {
            let replica = self
                .store
                .replica(&swept.repository.origin, &destination.id)?;
            let wanted = destination.final_visibility(&swept.repository).visibility;
            let open =
                |replica: Replica| !gave_up(&replica) && rank(loosest(&replica)) > rank(wanted);
            replicas += usize::from(replica.is_some_and(open));
        }
        if replicas > 0 {
            tracing::warn!(
                sync = %destination.id.sync,
                destination = %destination.id.destination,
                replicas,
                "replicas stay more open than their source until their narrowing is written: \
                 the cycle left no time for it"
            );
        }
        Ok(())
    }

    /// Forgets a replica's widening, whose outcome is known now, unless the destination's
    /// queue may still be asking for it: once that is done, the next cycle reads it again.
    fn widening_known(&mut self, destination: &Destination, origin: &Origin) -> Result<(), Error> {
        if !destination.reach.is_busy() {
            self.store.set_widening(origin, &destination.id, None)?;
        }
        Ok(())
    }

    /// Restores the archives owed on `destination` for repositories its sweep no longer
    /// reports, deleted or transferred out of the source (ENG-25): an archive Strait lifted
    /// doesn't wait for its source to be seen again. A replica Strait can't reach, or that
    /// is gone, is left as it is.
    async fn restore_unswept(
        &mut self,
        destination: &Destination,
        repositories: &[Swept],
    ) -> Result<(), Error> {
        for origin in self.store.rearchives(&destination.id)? {
            if self.stopping() {
                return Ok(());
            }
            if repositories
                .iter()
                .any(|swept| swept.repository.origin == origin)
            {
                continue;
            }
            let Some(replica) = self.store.replica(&origin, &destination.id)? else {
                continue;
            };
            if matches!(
                replica.authority,
                Authority::Disconnected | Authority::Missing
            ) || !self.rearchives(destination, None, &replica)?
            {
                continue;
            }
            self.restore_archive(destination, &origin, &replica).await?;
        }
        Ok(())
    }

    /// Widens a replica to its final visibility, the last step of its provisioning, or once
    /// its source widened (GIT-28). Whether it is at its final visibility now: a widening
    /// the destination drops leaves it private, and downgrades the instance's widening
    /// capability (FJ-18).
    pub(crate) async fn widen(
        &mut self,
        destination: &Destination,
        swept: &Swept,
    ) -> Result<bool, Error> {
        let origin = &swept.repository.origin;
        let Some(replica) = self.store.replica(origin, &destination.id)? else {
            return Ok(false);
        };
        if self.widened(destination, swept)? {
            return Ok(true);
        }
        let wanted = self
            .visibility_now(destination, &swept.repository)?
            .visibility;
        match self
            .change_visibility(destination, swept, &replica, wanted)
            .await?
        {
            Change::Done => {
                self.report.widened += 1;
                tracing::info!(
                    repository = %origin.key,
                    destination = %destination.id.destination,
                    visibility = %wanted,
                    "widened to its final visibility"
                );
                Ok(true)
            }
            Change::Unchanged => Ok(true),
            Change::Dropped => {
                self.downgrade_widening(destination)?;
                self.report.capped += 1;
                Ok(true)
            }
            Change::Lost => Ok(false),
            Change::Transient(outcome) => {
                tracing::warn!(
                    repository = %origin.key,
                    destination = %destination.id.destination,
                    "the widening is written next cycle: {outcome}"
                );
                self.failure();
                Ok(false)
            }
            Change::Refused(outcome) => Err(outcome_error(ConnectorOperation::Write, outcome)),
        }
    }

    /// Whether a replica is as wide as it is to be now: none is left to widen.
    pub(crate) fn widened(&self, destination: &Destination, swept: &Swept) -> Result<bool, Error> {
        let Some(replica) = self
            .store
            .replica(&swept.repository.origin, &destination.id)?
        else {
            return Ok(false);
        };
        let wanted = self
            .visibility_now(destination, &swept.repository)?
            .visibility;
        Ok(rank(wanted) <= rank(replica.visibility))
    }

    /// Records, once for the instance, that it keeps replicas private: one `capability`
    /// entry says so, then its widening capability is downgraded, so that a downgrade is
    /// never left without its entry (FJ-18, ADR 0014).
    pub(super) fn downgrade_widening(&mut self, destination: &Destination) -> Result<(), Error> {
        if self.downgrade(destination, None, WIDENING, Why::Dropped)? {
            tracing::warn!(
                instance = %destination.connected.instance,
                "the destination keeps its repositories private: replicas stay private"
            );
        }
        Ok(())
    }

    /// Gives a replica `wanted`, from what a read of it finds (ENG-29). A widening is
    /// recorded before it is asked for, and taken as maybe landed until an answer or a
    /// read says otherwise, so that a lost answer never leaves a public replica taken for a
    /// private one. An archived replica is unarchived first and archived again after,
    /// whatever the change came to, since an archived repository takes no visibility change
    /// on some forges; that it is to be archived again is recorded first, and kept until
    /// it is (ENG-61, FJ-18).
    async fn change_visibility(
        &mut self,
        destination: &Destination,
        swept: &Swept,
        replica: &Replica,
        wanted: Visibility,
    ) -> Result<Change, Error> {
        let origin = &swept.repository.origin;
        let current = match self.read_replica(destination, replica).await? {
            Ok(current) => current,
            Err(Outcome::NotFound | Outcome::NoAccess) => {
                return self.lost_or_refused(destination, swept, replica).await;
            }
            Err(outcome) => return Ok(Change::Transient(outcome)),
        };
        let narrowing = rank(wanted) < rank(loosest(replica));
        let there = if narrowing {
            rank(current.visibility) <= rank(wanted)
        } else {
            rank(current.visibility) >= rank(wanted)
        };
        if there {
            self.store
                .set_visibility(origin, &destination.id, current.visibility)?;
            self.widening_known(destination, origin)?;
            return Ok(Change::Unchanged);
        }
        let archived = current.archived == Some(true);
        self.store.set_archived(origin, &destination.id, archived)?;
        if archived
            && let Err(outcome) = self
                .unarchive_first(destination, origin, replica, current.visibility)
                .await?
        {
            return self
                .failed_change(destination, swept, replica, outcome)
                .await;
        }
        if !narrowing {
            self.store
                .set_widening(origin, &destination.id, Some(wanted))?;
        }
        let changed = self
            .update_replica(destination, replica, wanted, None)
            .await?;
        if archived || (replica.rearchive && !destination.reach.is_busy()) {
            self.archive_again(destination, origin, replica, wanted)
                .await?;
        }
        match changed {
            Ok(written) if visibility_dropped(&written) => {
                self.widening_known(destination, origin)?;
                Ok(Change::Dropped)
            }
            Ok(_) => {
                self.store.set_visibility(origin, &destination.id, wanted)?;
                self.widening_known(destination, origin)?;
                Ok(Change::Done)
            }
            Err(outcome) => {
                self.failed_change(destination, swept, replica, outcome)
                    .await
            }
        }
    }

    /// Reads the replica, as the destination holds it.
    pub(crate) async fn read_replica(
        &mut self,
        destination: &Destination,
        replica: &Replica,
    ) -> Result<Result<ReplicaRepository, Outcome>, Error> {
        let read = destination
            .connected
            .connector
            .read_copy(ReadCopy {
                kind: ObjectKind::Repository,
                replica: replica.key.clone(),
                copy: None,
                parent: None,
            })
            .await;
        match self.settle(&destination.connected, read)? {
            Ok(ReplicaObject::Repository(current)) => Ok(Ok(current)),
            Ok(_) => {
                let detail = "a replica read answered another kind".to_string();
                Err(outcome_error(
                    ConnectorOperation::Read,
                    Outcome::ProtocolError { detail },
                ))
            }
            Err(outcome) => Ok(Err(outcome)),
        }
    }

    /// Unarchives a replica for a write its destination refuses on an archived repository,
    /// at `visibility`, its visibility now. The state first keeps that it is to be archived
    /// again, so that a stop in between archives it again on the next cycle (ENG-25). The
    /// destination's refusal is the inner error.
    pub(super) async fn unarchive_first(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        replica: &Replica,
        visibility: Visibility,
    ) -> Result<Result<(), Outcome>, Error> {
        self.store.set_rearchive(origin, &destination.id, true)?;
        if let Err(outcome) = self
            .update_replica(destination, replica, visibility, Some(false))
            .await?
        {
            return Ok(Err(outcome));
        }
        self.store.set_archived(origin, &destination.id, false)?;
        Ok(Ok(()))
    }

    /// Archives a replica a narrowing unarchived again; until it is, the state keeps that
    /// it is to be, and each cycle tries.
    pub(super) async fn archive_again(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        replica: &Replica,
        visibility: Visibility,
    ) -> Result<(), Error> {
        let rearchived = self
            .update_replica(destination, replica, visibility, Some(true))
            .await?;
        match rearchived {
            // Archived first: until the archive is owed no more, a stop between the two
            // leaves a state the next cycle reads the replica again from.
            Ok(_) => {
                self.store.set_archived(origin, &destination.id, true)?;
                self.store.set_rearchive(origin, &destination.id, false)?;
            }
            Err(outcome) => {
                tracing::warn!(
                    replica = %replica.key.key,
                    destination = %destination.id.destination,
                    "the replica wasn't archived again, which the next cycle tries: {outcome}"
                );
                self.failure();
            }
        }
        Ok(())
    }

    /// Restores an archive a narrowing left undone, from what a read finds: one archived by
    /// now only needs the state to forget it.
    pub(super) async fn restore_archive(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        replica: &Replica,
    ) -> Result<(), Error> {
        match self.read_replica(destination, replica).await? {
            Ok(current) if current.archived == Some(true) => {
                self.store.set_archived(origin, &destination.id, true)?;
                self.store.set_rearchive(origin, &destination.id, false)?;
                Ok(())
            }
            Ok(current) => {
                self.archive_again(destination, origin, replica, current.visibility)
                    .await
            }
            Err(outcome) => {
                tracing::warn!(
                    replica = %replica.key.key,
                    destination = %destination.id.destination,
                    "the replica wasn't read to archive it again: {outcome}"
                );
                self.failure();
                Ok(())
            }
        }
    }

    /// One update of the replica: its visibility, or with `archived`, only that.
    pub(super) async fn update_replica(
        &mut self,
        destination: &Destination,
        replica: &Replica,
        visibility: Visibility,
        archived: Option<bool>,
    ) -> Result<Result<Written, Outcome>, Error> {
        let mask = if archived.is_some() {
            "archived"
        } else {
            "visibility"
        };
        let item = WriteItem {
            action: Action::Update,
            replica: Some(replica.key.clone()),
            copy: None,
            parent: None,
            mask: vec![mask.to_string()],
            object: ReplicaObject::Repository(ReplicaRepository {
                path: None,
                namespace: None,
                name: replica.key.path.name.clone(),
                visibility,
                archived,
                object_format: None,
                default_branch: None,
                features_off: None,
                description: None,
                topics: Vec::new(),
            }),
        };
        let written = write_one(&destination.connected, item).await;
        self.settle(&destination.connected, written)
    }

    /// What a failed update of the replica came to.
    async fn failed_change(
        &mut self,
        destination: &Destination,
        swept: &Swept,
        replica: &Replica,
        outcome: Outcome,
    ) -> Result<Change, Error> {
        match outcome {
            outcome if transient(&outcome) => Ok(Change::Transient(outcome)),
            Outcome::NotFound | Outcome::NoAccess => {
                self.lost_or_refused(destination, swept, replica).await
            }
            outcome => Ok(Change::Refused(outcome)),
        }
    }

    /// A replica that answered `not_found` or `no_access`: lost if an access check can't
    /// read it either (ENG-32), and otherwise refusing the change.
    async fn lost_or_refused(
        &mut self,
        destination: &Destination,
        swept: &Swept,
        replica: &Replica,
    ) -> Result<Change, Error> {
        let origin = &swept.repository.origin;
        Ok(
            match self.check_access(destination, origin, replica).await? {
                Access::Readable => Change::Refused(Outcome::NoAccess),
                Access::Lost => Change::Lost,
                Access::Unknown => Change::Transient(Outcome::Unavailable),
            },
        )
    }

    /// Halts a repository whose narrowing failed: its replica is looser than its source.
    fn halt_looser(
        &mut self,
        destination: &Destination,
        swept: &Swept,
        replica: &Replica,
        outcome: &Outcome,
    ) -> Result<(), Error> {
        let origin = &swept.repository.origin;
        let logged = self.halt(destination, origin, replica, Some("visibility"))?;
        self.store
            .set_narrowing_refused(origin, &destination.id, true)?;
        tracing::error!(
            repository = %origin.key,
            destination = %destination.id.destination,
            "halted: the replica couldn't be narrowed and is looser than its source; \
             a person resolves it: {outcome}"
        );
        logged
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORGEJO: [Visibility; 2] = [Visibility::Private, Visibility::Public];
    const GITLAB: [Visibility; 3] = [
        Visibility::Private,
        Visibility::Internal,
        Visibility::Public,
    ];

    fn held(source: Visibility, ceiling: Visibility, order: &[Visibility]) -> (Visibility, bool) {
        let held = final_visibility(source, ceiling, order);
        (held.visibility, held.capped)
    }

    #[test]
    fn a_replica_takes_the_sources_visibility_mapped_and_lowered_to_the_ceiling() {
        use Visibility::{Internal, Private, Public};
        // Under a `public` ceiling, public stays public; internal is private everywhere,
        // never GitLab's `internal`, which is any signed-in user (ADR 0009).
        for order in [&FORGEJO[..], &GITLAB[..]] {
            assert_eq!(held(Public, Public, order), (Public, false));
            assert_eq!(held(Internal, Public, order), (Private, false));
            assert_eq!(held(Private, Public, order), (Private, false));
        }
        // The default ceiling caps a public source.
        assert_eq!(held(Public, Private, &FORGEJO), (Private, true));
        assert_eq!(held(Private, Private, &FORGEJO), (Private, false));
        // An `internal` ceiling: GitLab holds it; Forgejo lowers it to private.
        assert_eq!(held(Public, Internal, &GITLAB), (Internal, true));
        assert_eq!(held(Public, Internal, &FORGEJO), (Private, true));
        // A destination whose probe reports no order takes private only.
        assert_eq!(held(Public, Public, &[]), (Private, true));
    }
}
