// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Labels and milestones the source no longer has (ENG-74, ADR 0013): deleting one takes it off
//! everything that carries it, so that the destination is asked first what does, in every state.
//! With nothing but Strait's copies there, it is deleted, and the forge takes it off them as the
//! source did. One a native object carries is kept: taken off Strait's copies, its description
//! saying what became of it, and looked at again each day until it can go, or until the source has
//! an object of its name again, which takes it over.

use strait_sdk::fingerprint;
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{
    Carrier, CarrierKind, Carriers, Outcome, ReadCopy, ReplicaLabel, ReplicaMilestone,
    ReplicaObject,
};

use super::copies::{CopyWrite, Wrote};
use super::removals::{KEPT, Removal, WITHDRAWN, Withdrawal};
use super::{Destination, Run};
use crate::Error;
use crate::render::deleted_description;
use crate::schedule::cadence::RECONCILIATION_INTERVAL;
use crate::store::{
    DeletionStore, ObjectStore, RecordedCopy, RejectionStore, Replica, Uses, Withdrawn,
};
use crate::sync_log::{Entry, Kind};

/// The one field written to a kept copy: its name stays, since another may collide with a native
/// object's, and so does a milestone's state, since a close would say that it is done.
const DESCRIPTION: &str = "description";

/// A repository's replica on a destination.
#[derive(Clone, Copy)]
struct At<'a> {
    destination: &'a Destination,
    repository: &'a Origin,
    replica: &'a Replica,
}

impl<'a> At<'a> {
    fn removal(self, withdrawn: &'a Withdrawn) -> Removal<'a> {
        Removal {
            origin: &withdrawn.origin,
            repository: self.repository,
            replica: self.replica,
            copy: &withdrawn.copy,
            parent: None,
            holder: None,
        }
    }
}

impl Run<'_> {
    /// Brings the copies of a repository's labels, or of its milestones, that the source no
    /// longer has to where they are to be: deleted, or kept for the native objects that carry
    /// them. Returns whether nothing is left to do for them until the next daily look, and none
    /// once the replica takes no more writes. As long as something is, one may have the name of an
    /// object still to be created, which waits for it.
    pub(super) async fn settle_withdrawn(
        &mut self,
        destination: &Destination,
        repository: &Origin,
        replica: &Replica,
        kind: ObjectKind,
    ) -> Result<Option<bool>, Error> {
        let at = At {
            destination,
            repository,
            replica,
        };
        let mut done = true;
        for withdrawn in self.store.withdrawn(repository, kind, &destination.id)? {
            if self.stopping() {
                return Ok(Some(false));
            }
            let now = self.clock.now();
            let settled = match withdrawn.kept {
                Some(checked) if now.duration_since(checked) < RECONCILIATION_INTERVAL => {
                    self.describe(at, &withdrawn).await?
                }
                _ => self.look_for_natives(at, &withdrawn).await?,
            };
            match settled {
                Withdrawal::Gone => self.report.count_removed(kind),
                Withdrawal::Waits => done = false,
                Withdrawal::Stays => {}
                Withdrawal::ReplicaLost => return Ok(None),
            }
        }
        Ok(Some(done))
    }

    /// Gives the copy kept under `name` to `origin`, a label or a milestone the source has that
    /// has none on the destination yet, if there is one: the source made it again, or another of
    /// that name (ENG-74). It is Strait's own, so that no native object is adopted.
    pub(super) fn take_over(
        &mut self,
        destination: &Destination,
        repository: &Origin,
        origin: &Origin,
        name: &str,
    ) -> Result<Option<RecordedCopy>, Error> {
        let name = fingerprint::of(&name);
        let kind = origin.kind;
        let kept = self
            .store
            .kept_as(repository, kind, &destination.id, &name)?;
        let Some(kept) = kept else {
            return Ok(None);
        };
        self.store.take_over(&kept, origin, &destination.id)?;
        tracing::info!(
            object = %origin.key,
            kind = %kind,
            from = %kept.key,
            destination = %destination.id.destination,
            "took over the copy kept from an object of the same name"
        );
        Ok(self.store.copy(origin, &destination.id)?)
    }

    /// Lists what carries a copy, and deletes it if that is nothing but Strait's own copies.
    async fn look_for_natives(
        &mut self,
        at: At<'_>,
        withdrawn: &Withdrawn,
    ) -> Result<Withdrawal, Error> {
        let (destination, origin) = (at.destination, &withdrawn.origin);
        let removing = (origin, at.repository, at.replica);
        if self.removal_set_aside(destination, removing)? {
            return Ok(Withdrawal::Stays);
        }
        let forge = self.answers(&destination.connected);
        let listed = destination
            .connected
            .connector
            .carriers(Carriers {
                kind: origin.kind,
                replica: at.replica.key.clone(),
                copy: withdrawn.copy.clone(),
            })
            .await;
        let listed = match self.settle(&destination.connected, listed)? {
            Ok(listed) => listed,
            Err(outcome) => {
                let removal = at.removal(withdrawn);
                let failed = (outcome, forge);
                return self.failed_withdrawal(destination, &removal, failed).await;
            }
        };
        let mut natives = Vec::new();
        for carrier in listed.carriers {
            if !self.is_a_copy(destination, &carrier)? {
                natives.push(named(&carrier));
            }
        }
        if natives.is_empty() || withdrawn.kept.is_none() {
            self.retry_creates(destination, at.repository, origin.kind)?;
        }
        if natives.is_empty() {
            self.store.pend_deletion(origin, &destination.id)?;
            let removal = at.removal(withdrawn);
            return self.remove_withdrawn(destination, removal).await;
        }
        // An earlier look, or its deletion, was refused.
        let refused = self.store.rejection(origin, &destination.id)?;
        if refused.is_some_and(|refused| refused.keys.source_fingerprint == WITHDRAWN) {
            let key = withdrawn.copy.key.clone();
            self.clear_rejection(&destination.id, origin, Some(key))?;
        }
        if withdrawn.kept.is_some() {
            let now = self.clock.now();
            self.store.check_kept(origin, &destination.id, now)?;
        } else if let Err(failed) = self.keep(at, withdrawn, &natives).await? {
            return Ok(failed);
        }
        self.describe(at, withdrawn).await
    }

    /// Whether what carries a copy is a copy of Strait's too. No merge or pull request is, as long
    /// as none is synced (SCOPE-23).
    fn is_a_copy(&self, destination: &Destination, carrier: &Carrier) -> Result<bool, Error> {
        let instance = &destination.connected.instance;
        Ok(match carrier.kind {
            CarrierKind::Issue => {
                self.store
                    .is_copy(instance, ObjectKind::Issue, &carrier.object.key)?
            }
            CarrierKind::ChangeRequest => false,
        })
    }

    /// Keeps a copy for the native objects that carry it, which the sync log names first
    /// (ENG-86); or what came of a copy that couldn't be read.
    async fn keep(
        &mut self,
        at: At<'_>,
        withdrawn: &Withdrawn,
        natives: &[String],
    ) -> Result<Result<(), Withdrawal>, Error> {
        let (destination, origin) = (at.destination, &withdrawn.origin);
        let name = match self.read_kept(at, withdrawn).await? {
            Ok(Stored::Label(label)) => label.name,
            Ok(Stored::Milestone(milestone)) => milestone.title,
            Err(failed) => return Ok(Err(failed)),
        };
        let entry = Entry {
            origin: Some(origin.clone()),
            copy: Some(destination.copy_of(&withdrawn.copy.key)),
            field: Some(origin.kind.to_string()),
            before: Some(natives.join(", ")),
            ..Entry::new(Kind::NativeObjectFound, self.clock.now())
        };
        self.log.append(&entry).map_err(Error::Log)?;
        tracing::warn!(
            object = %origin.key,
            kind = %origin.kind,
            repository = %at.repository.key,
            destination = %destination.id.destination,
            natives = natives.len(),
            "deleted at the source, and kept: objects Strait didn't write use it"
        );
        let (name, now) = (fingerprint::of(&name), self.clock.now());
        self.store.keep(origin, &destination.id, &name, now)?;
        self.report.count_kept(origin.kind);
        Ok(Ok(()))
    }

    /// Reads a copy that is kept, or tells what came of one that couldn't be.
    async fn read_kept(
        &mut self,
        at: At<'_>,
        withdrawn: &Withdrawn,
    ) -> Result<Result<Stored, Withdrawal>, Error> {
        let (destination, kind) = (at.destination, withdrawn.origin.kind);
        let forge = self.answers(&destination.connected);
        let read = destination
            .connected
            .connector
            .read_copy(ReadCopy {
                kind,
                replica: at.replica.key.clone(),
                copy: Some(withdrawn.copy.clone()),
                parent: None,
            })
            .await;
        let outcome = match self.settle(&destination.connected, read)? {
            Ok(ReplicaObject::Label(label)) => return Ok(Ok(Stored::Label(label))),
            Ok(ReplicaObject::Milestone(milestone)) => {
                return Ok(Ok(Stored::Milestone(milestone)));
            }
            Ok(_) => Outcome::ProtocolError {
                detail: format!("a {kind}'s read answered another kind"),
            },
            Err(outcome) => outcome,
        };
        let (removal, failed) = (at.removal(withdrawn), (outcome, forge));
        let settled = self.failed_withdrawal(destination, &removal, failed);
        Ok(Err(settled.await?))
    }

    /// Has the description of a kept copy say that its object was deleted at the source, unless
    /// it does already, or the destination refused it and nothing changed since.
    async fn describe(&mut self, at: At<'_>, withdrawn: &Withdrawn) -> Result<Withdrawal, Error> {
        let (destination, origin) = (at.destination, &withdrawn.origin);
        let copy = self.store.copy(origin, &destination.id)?;
        let Some(copy) = copy.filter(|copy| copy.written_fingerprint.is_none()) else {
            return Ok(Withdrawal::Stays);
        };
        if let Some(rejection) = self.store.rejection(origin, &destination.id)? {
            let (repository, replica) = (at.repository, at.replica);
            if !self.retried(destination, repository, replica, &rejection, KEPT)? {
                return Ok(Withdrawal::Stays);
            }
        }
        // Its name goes with the write, for the case where someone deletes it in between.
        let stored = match self.read_kept(at, withdrawn).await? {
            Ok(stored) => stored,
            Err(failed) => return Ok(failed),
        };
        let description = deleted_description(origin.kind);
        let wrote = match stored {
            Stored::Label(label) => {
                let label = ReplicaLabel {
                    description,
                    ..label
                };
                let write = kept_write(at, origin, &copy, &label, ReplicaObject::Label);
                self.write_copy(destination, write).await?
            }
            Stored::Milestone(milestone) => {
                let milestone = ReplicaMilestone {
                    description,
                    ..milestone
                };
                let write = kept_write(at, origin, &copy, &milestone, ReplicaObject::Milestone);
                self.write_copy(destination, write).await?
            }
        };
        Ok(match wrote {
            Wrote::Failed => Withdrawal::Waits,
            Wrote::Halted { .. } | Wrote::ReplicaLost => Withdrawal::ReplicaLost,
            _ => Withdrawal::Stays,
        })
    }
}

/// A label or a milestone kept, as the destination has it.
enum Stored {
    Label(ReplicaLabel),
    Milestone(ReplicaMilestone),
}

/// The write of a kept copy's description, and of nothing else.
fn kept_write<'a, T>(
    at: At<'a>,
    origin: &'a Origin,
    copy: &'a RecordedCopy,
    rendered: &'a T,
    object: fn(T) -> ReplicaObject,
) -> CopyWrite<'a, T> {
    static MASK: std::sync::LazyLock<Vec<String>> =
        std::sync::LazyLock::new(|| vec![DESCRIPTION.to_string()]);
    CopyWrite {
        origin,
        repository: at.repository,
        replica: at.replica,
        number: None,
        copy: Some(copy),
        parent: None,
        rendered,
        object,
        mask: &MASK,
        source_fingerprint: KEPT,
        degraded: Vec::new(),
        render_restore: None,
        uses: Uses::default(),
        stands_in: false,
        file: None,
        read: None,
        header_alone: false,
        to_close: false,
    }
}

/// What the sync log names a native object by: its kind and its number, which hold no one's text
/// (ST-5).
fn named(carrier: &Carrier) -> String {
    let kind = match carrier.kind {
        CarrierKind::Issue => "issue",
        CarrierKind::ChangeRequest => "merge or pull request",
    };
    match carrier.object.number {
        Some(number) => format!("{kind} {number}"),
        None => kind.to_string(),
    }
}
