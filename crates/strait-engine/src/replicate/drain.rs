// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A sync's write queue to one destination, drained: each repository's replica brought up to
//! date, in the order a new replica is provisioned in (GIT-28, ENG-22). Then the copies that
//! name an Actor as they were (ENG-56), and its gradual queue: those that only render otherwise
//! now, written again below every source change (ENG-7, ENG-53, ENG-54).

use std::collections::BTreeSet;

use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::Swept;

use super::closed_milestones::Awaited;
use super::repositories::{Drained, Standing};
use super::sweep::Sweep;
use super::{Connected, Destination, Run};
use crate::Error;
use crate::render::RENDERING_VERSION;
use crate::store::{Authority, DestinationId, ObjectStore, PendingStore, RepositoryStore, Work};

/// The repositories a destination selects, the only ones drained to it (ENG-58), starting
/// with the repository `from`.
pub(super) fn selected<'s>(
    sweep: &'s Sweep,
    destination: &Destination,
    from: Option<&str>,
) -> Vec<&'s Swept> {
    let mut selected: Vec<&Swept> = sweep
        .detection
        .repositories
        .iter()
        .filter(|swept| {
            destination.standings.get(&swept.repository.origin.key) == Some(&Standing::Selected)
        })
        .collect();
    let from = selected
        .iter()
        .position(|swept| Some(swept.repository.origin.key.as_str()) == from);
    selected.rotate_left(from.unwrap_or(0));
    selected
}

impl Run<'_> {
    /// Drains a sync's write queue to one destination, derived from the state (ENG-22), as
    /// far as this run's time goes, starting with the repository `from`: each repository in
    /// the order a new replica is provisioned in (GIT-28), its refs, then its labels and
    /// milestones, then its issues, then their comments, then its releases; it is
    /// `replicating` once they all landed. Returns the repository to start with next time, if
    /// some were left.
    ///
    /// The drain ends between two writes at the cycle's end, in the middle of a repository
    /// too: what is left is in the state, and the next one starts with the repository after
    /// it, so that a large import never starves the others. The repositories whose create is
    /// pending go after the others, the one tried longest ago first: those the destination fails
    /// on each time, whose namespace is then taken as full for the cycle, never keep another out
    /// for good (FJ-42).
    pub(super) async fn drain(
        &mut self,
        source: &Connected,
        sweep: &Sweep,
        destination: &Destination,
        from: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let mut selected = selected(sweep, destination, from);
        let pending = self.store.pending_repositories(&destination.id)?;
        // `None`, one that isn't pending, comes first, and the sort is stable.
        selected.sort_by_cached_key(|swept| {
            let key = &swept.repository.origin.key;
            pending.iter().position(|pending| pending == key)
        });
        for swept in selected {
            if self.stopping() {
                return Ok(Some(swept.repository.origin.key.clone()));
            }
            if !self.opened(destination, swept).await {
                continue;
            }
            let drained = self.drain_replica(source, sweep, destination, swept).await;
            let finished = drained.as_ref().is_ok_and(|finished| *finished);
            let closed = self.close_batch(destination, swept, finished).await;
            self.drained("archive", destination, swept, closed.map(|()| true));
            drained?;
        }
        Ok(None)
    }

    /// Drains one destination's gradual queue, as far as this run's time goes, in the
    /// repositories that have some of it: each as a batch of its own, once every source change
    /// is written. Nothing waits for it, neither a replica's provisioning nor its archiving.
    /// Returns the repository to start with next time, if some were left.
    pub(super) async fn drain_gradual(
        &mut self,
        source: &Connected,
        sweep: &Sweep,
        destination: &Destination,
        from: Option<&str>,
    ) -> Result<Option<String>, Error> {
        for swept in selected(sweep, destination, from) {
            if self.stopping() {
                return Ok(Some(swept.repository.origin.key.clone()));
            }
            let replica = (swept.repository.origin.key.clone(), destination.id.clone());
            if !self.taking_content.contains(&replica) {
                continue;
            }
            self.requeue_attachments(destination, &swept.repository.origin)?;
            if self.has_gradual(&swept.repository.origin, &destination.id)? {
                self.drain_again(source, sweep, destination, swept, Work::Gradual)
                    .await?;
            }
        }
        Ok(None)
    }

    /// Writes a repository's copies again that `work` says, as a batch of its own.
    pub(super) async fn drain_again(
        &mut self,
        source: &Connected,
        sweep: &Sweep,
        destination: &Destination,
        swept: &Swept,
        work: Work,
    ) -> Result<(), Error> {
        if !self.opened(destination, swept).await {
            return Ok(());
        }
        let drained = self
            .drain_kinds(source, sweep, destination, swept, work)
            .await;
        let closed = self.close_batch(destination, swept, false).await;
        self.drained("archive", destination, swept, closed.map(|()| true));
        drained.map(|_| ())
    }

    /// Whether a repository's replica takes writes and has copies that only render otherwise.
    fn has_gradual(&self, repository: &Origin, destination: &DestinationId) -> Result<bool, Error> {
        let replica = self.store.replica(repository, destination)?;
        Ok(replica.is_some_and(|replica| replica.authority.writes())
            && self
                .store
                .has_gradual(repository, destination, RENDERING_VERSION)?)
    }

    /// Opens a repository's batch on a destination, whose replica may be written to: whether
    /// it is. Why not is logged, and counted where it is a failure.
    async fn opened(&mut self, destination: &Destination, swept: &Swept) -> bool {
        // A replica Strait lost is written to only once it is readable again, and
        // a deleted one never by itself (ENG-32).
        match self.writable(destination, &swept.repository.origin).await {
            Ok(true) => {}
            Ok(false) => return false,
            Err(error) => {
                tracing::warn!(
                    repository = %swept.repository.origin.key,
                    destination = %destination.id.destination,
                    "the replica's access wasn't checked: {error}"
                );
                self.failure();
                return false;
            }
        }
        // A replica looser than its source gets nothing before its narrowing lands, which
        // the next cycle writes again (ENG-61).
        match self.narrowing_waits(destination, swept) {
            Ok(false) => {}
            Ok(true) => {
                tracing::warn!(
                    repository = %swept.repository.origin.key,
                    destination = %destination.id.destination,
                    "nothing is written to the replica before its narrowing lands"
                );
                return false;
            }
            Err(error) => {
                self.failed(&destination.id.sync, &error);
                return false;
            }
        }
        // What is written to the replica goes as one batch (ENG-25).
        match self.open_batch(destination, swept).await {
            Ok(open) => open,
            Err(error) => self.drained("archive", destination, swept, Err(error)),
        }
    }

    /// Brings one repository's replica on one destination up to date, in the order a new
    /// replica is provisioned in (GIT-28): the repository, then its labels and milestones,
    /// its issues and their comments, its releases, then its widening. Refs it is still owed
    /// hold back the releases on them (GIT-14) and, while it is provisioning, the widening and
    /// the end of that (GIT-28, GIT-29). Whether nothing that holds those back is left pending
    /// for it: everything written, and no read of its source waiting.
    async fn drain_replica(
        &mut self,
        source: &Connected,
        sweep: &Sweep,
        destination: &Destination,
        swept: &Swept,
    ) -> Result<bool, Error> {
        let repository = &swept.repository.origin.key;
        // Refs the sweep saw move are pushed once they are read again; and a derived path
        // never takes the name of a repository the sweep reported (ENG-66).
        let refs_current = !sweep.refs_waiting.contains(repository);
        let swept_too = &sweep.detection.repositories;
        let drained = self
            .drain_repository(source, destination, (swept, swept_too), refs_current)
            .await;
        let Drained { done, left } = *drained.as_ref().unwrap_or(&Drained::default());
        if let Err(error) = drained {
            tracing::warn!(
                repository = %swept.repository.origin.key,
                sync = %destination.id.sync,
                destination = %destination.id.destination,
                "the replica wasn't brought up to date: {error}"
            );
            self.failure();
        }
        let provisioning = self
            .store
            .replica(&swept.repository.origin, &destination.id)?
            .is_none_or(|replica| replica.authority == Authority::Provisioning);
        // A replica still provisioning gets no issue before its repository's own steps landed
        // (GIT-28). Refs it is owed wait, and everything else goes on (GIT-29).
        if !done && !left.lfs && provisioning {
            return Ok(false);
        }
        self.taking_content
            .insert((repository.clone(), destination.id.clone()));
        let mut done = done;
        done &= self
            .drain_kinds(source, sweep, destination, swept, Work::Changes)
            .await?;
        // A replica past the size limit that is replicating falls behind instead, and follows
        // its source's visibility all the same (GIT-26).
        if provisioning && left.any() {
            tracing::info!(
                repository = %swept.repository.origin.key,
                destination = %destination.id.destination,
                "the replica stays in provisioning, and isn't widened, until its refs land"
            );
            done = false;
        }
        // A replica is widened last, once everything else landed, its source's reads
        // included; its provisioning ends with that widening (GIT-28). Past the cycle's end
        // a later sweep may know the source as private: the next drain widens it (ENG-61).
        if done {
            if sweep.reads_waiting.contains(repository) || self.stopping() {
                done &= self.widened(destination, swept)?;
            } else {
                let widened = self.widen(destination, swept).await;
                done &= self.drained("visibility", destination, swept, widened);
            }
        }
        if done {
            self.provisioned(destination, swept)?;
        }
        Ok(done && !sweep.reads_waiting.contains(repository))
    }

    /// Drains one repository's labels and milestones, which its issues carry, then its issues,
    /// then closes the milestones the destination takes an issue in only while they are open
    /// (GL-37), then their comments, with the attachments no text embeds any more, then its releases.
    /// Whether nothing is left pending of what `work` says.
    async fn drain_kinds(
        &mut self,
        source: &Connected,
        sweep: &Sweep,
        destination: &Destination,
        swept: &Swept,
        work: Work,
    ) -> Result<bool, Error> {
        let reads = &sweep.reads;
        if work == Work::Changes {
            // Before anything else of them: what an unanswered create made may be a copy to
            // remove, or hold the name or the number of the next (ENG-83).
            for kind in [
                ObjectKind::Label,
                ObjectKind::Milestone,
                ObjectKind::Issue,
                ObjectKind::Comment,
                ObjectKind::Release,
            ] {
                if self.takes(destination, kind)? {
                    self.settle_creates(destination, &swept.repository.origin, kind)
                        .await?;
                }
            }
        }
        // Whether every text that may embed an attachment is written.
        let (mut done, mut texts) = (true, true);
        // A kind the destination doesn't take is no part of its replica.
        if self.takes(destination, ObjectKind::Label)? {
            let drained = self
                .drain_labels(source, destination, swept, &reads.labels, work)
                .await;
            done &= self.drained("labels", destination, swept, drained);
        }
        if self.takes(destination, ObjectKind::Milestone)? {
            let drained = self
                .drain_milestones(source, destination, swept, &reads.milestones, work)
                .await;
            done &= self.drained("milestones", destination, swept, drained);
        }
        let mut awaited = Awaited::These(BTreeSet::new());
        if self.takes(destination, ObjectKind::Issue)? {
            awaited = Awaited::Any;
            let drained = self
                .drain_issues(
                    source,
                    destination,
                    swept,
                    &reads.issues,
                    work,
                    &mut awaited,
                )
                .await;
            texts &= self.drained("issues", destination, swept, drained);
        }
        if work == Work::Changes && self.takes(destination, ObjectKind::Milestone)? {
            let drained = self
                .close_milestones(
                    source,
                    destination,
                    swept,
                    &reads.milestones,
                    &reads.issues,
                    &awaited,
                )
                .await;
            done &= self.drained("milestones", destination, swept, drained);
        }
        if self.takes(destination, ObjectKind::Comment)? {
            let drained = self
                .drain_comments(source, destination, swept, &reads.issues, work)
                .await;
            texts &= self.drained("comments", destination, swept, drained);
        }
        done &= texts;
        // One still to be written may take a link away, or put it back (ENG-73).
        if work == Work::Changes && texts && !self.stopping() {
            let drained = self
                .drain_attachments(destination, &swept.repository.origin)
                .await;
            done &= self.drained("attachments", destination, swept, drained);
        }
        if self.takes(destination, ObjectKind::Release)? {
            let refs_current = !sweep.refs_waiting.contains(&swept.repository.origin.key);
            let swept = (swept, refs_current);
            let drained = self
                .drain_releases(source, destination, swept, &reads.releases, work)
                .await;
            done &= self.drained("releases", destination, swept.0, drained);
        }
        Ok(done)
    }

    /// Whether one kind's drain brought a replica up to date; a failure is logged and
    /// counted, and the next kinds are drained all the same.
    fn drained(
        &mut self,
        kind: &str,
        destination: &Destination,
        swept: &Swept,
        result: Result<bool, Error>,
    ) -> bool {
        match result {
            Ok(done) => done,
            Err(error) => {
                tracing::warn!(
                    repository = %swept.repository.origin.key,
                    sync = %destination.id.sync,
                    destination = %destination.id.destination,
                    "the replica's {kind} weren't brought up to date: {error}"
                );
                self.failure();
                false
            }
        }
    }
}
