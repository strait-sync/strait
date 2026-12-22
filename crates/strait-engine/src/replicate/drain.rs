// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A sync's write queue to one destination, drained: each repository's replica brought up to
//! date, in the order a new replica is provisioned in (GIT-28, ENG-22).

use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::Swept;

use super::repositories::Standing;
use super::sweep::Sweep;
use super::{Connected, Destination, Run};
use crate::Error;
use crate::store::{Authority, RepositoryStore};

impl Run<'_> {
    /// Drains a sync's write queue to one destination, derived from the state (ENG-22), as
    /// far as this run's time goes, starting with the repository `from`: each repository in
    /// the order a new replica is provisioned in (GIT-28), its refs, then its labels and
    /// milestones, then its issues, then their comments; it is `replicating` once they all
    /// landed. Returns the repository to start with next time, if some were left.
    ///
    /// The drain ends between two writes at the cycle's end, in the middle of a repository
    /// too: what is left is in the state, and the next one starts with the repository after
    /// it, so that a large import never starves the others.
    pub(super) async fn drain(
        &mut self,
        source: &Connected,
        sweep: &Sweep,
        destination: &Destination,
        from: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let swept_too = &sweep.detection.repositories;
        // Only the repositories a destination selects are drained to it (ENG-58).
        let repositories: Vec<&Swept> = swept_too
            .iter()
            .filter(|swept| {
                destination.standings.get(&swept.repository.origin.key) == Some(&Standing::Selected)
            })
            .collect();
        let from = repositories
            .iter()
            .position(|swept| Some(swept.repository.origin.key.as_str()) == from)
            .unwrap_or(0);
        for turn in 0..repositories.len() {
            let swept = repositories[(from + turn) % repositories.len()];
            if self.stopping() {
                return Ok(Some(swept.repository.origin.key.clone()));
            }
            // A replica Strait lost is written to only once it is readable again, and
            // a deleted one never by itself (ENG-32).
            match self.writable(destination, &swept.repository.origin).await {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) => {
                    tracing::warn!(
                        repository = %swept.repository.origin.key,
                        destination = %destination.id.destination,
                        "the replica's access wasn't checked: {error}"
                    );
                    self.failure();
                    continue;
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
                    continue;
                }
                Err(error) => {
                    self.failed(&destination.id.sync, &error);
                    continue;
                }
            }
            // What is written to the replica goes as one batch (ENG-25).
            match self.open_batch(destination, swept).await {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) => {
                    self.drained("archive", destination, swept, Err(error));
                    continue;
                }
            }
            let drained = self.drain_replica(source, sweep, destination, swept).await;
            let finished = drained.as_ref().is_ok_and(|finished| *finished);
            let closed = self.close_batch(destination, swept, finished).await;
            self.drained("archive", destination, swept, closed.map(|()| true));
            drained?;
        }
        Ok(None)
    }

    /// Brings one repository's replica on one destination up to date, in the order a new
    /// replica is provisioned in (GIT-28): the repository, then its labels and milestones,
    /// its issues and their comments, then its widening. Refs waiting on LFS objects hold
    /// back only the widening and the end of provisioning (GIT-29). Whether nothing is left
    /// pending for it: everything written, and no read of its source waiting.
    async fn drain_replica(
        &mut self,
        source: &Connected,
        sweep: &Sweep,
        destination: &Destination,
        swept: &Swept,
    ) -> Result<bool, Error> {
        let reads = &sweep.reads;
        let repository = &swept.repository.origin.key;
        // Refs the sweep saw move are pushed once they are read again; and a derived path
        // never takes the name of a repository the sweep reported (ENG-66).
        let refs_current = !sweep.refs_waiting.contains(repository);
        let swept_too = &sweep.detection.repositories;
        let drained = self
            .drain_repository(source, destination, (swept, swept_too), refs_current)
            .await;
        let (done, lfs_waits) = match &drained {
            Ok(drained) => (drained.done, drained.lfs.any()),
            Err(_) => (false, false),
        };
        if let Err(error) = drained {
            tracing::warn!(
                repository = %swept.repository.origin.key,
                sync = %destination.id.sync,
                destination = %destination.id.destination,
                "the replica wasn't brought up to date: {error}"
            );
            self.failure();
        }
        if !done && !lfs_waits {
            // A replica still provisioning gets no issue before its repository's
            // own steps landed (GIT-28), unless only refs waiting on LFS objects are left:
            // those wait, everything else goes on (GIT-29).
            if self
                .store
                .replica(&swept.repository.origin, &destination.id)?
                .is_none_or(|replica| replica.authority == Authority::Provisioning)
            {
                return Ok(false);
            }
        }
        let mut done = done;
        // A kind the destination doesn't take is no part of its replica.
        if self.takes(destination, ObjectKind::Label)? {
            let drained = self
                .drain_labels(source, destination, swept, &reads.labels)
                .await;
            done &= self.drained("labels", destination, swept, drained);
        }
        if self.takes(destination, ObjectKind::Milestone)? {
            let drained = self
                .drain_milestones(source, destination, swept, &reads.milestones)
                .await;
            done &= self.drained("milestones", destination, swept, drained);
        }
        if self.takes(destination, ObjectKind::Issue)? {
            let drained = self
                .drain_issues(source, destination, swept, &reads.issues)
                .await;
            done &= self.drained("issues", destination, swept, drained);
        }
        if self.takes(destination, ObjectKind::Comment)? {
            let drained = self
                .drain_comments(source, destination, swept, &reads.issues)
                .await;
            done &= self.drained("comments", destination, swept, drained);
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
