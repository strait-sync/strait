// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A sync's destinations drained: each repository's replica on each brought up to date, in
//! the order a new replica is provisioned in (GIT-28, ENG-22).

use jiff::SignedDuration;

use strait_sdk::protocol::Swept;

use super::backlog::{Pending, Until};
use super::issues::IssuesRead;
use super::labels::LabelsRead;
use super::milestones::MilestonesRead;
use super::repositories::Standing;
use super::sweep::Sweep;
use super::{Connected, Destination, Run};
use crate::Error;
use crate::store::{Authority, RepositoryStore};

impl Run<'_> {
    /// Drains a sync's destinations, as far as `until` lets them go.
    pub(super) async fn drain(
        &mut self,
        sweep: Sweep,
        pending: &mut Pending,
        until: Until,
    ) -> Result<(), Error> {
        let Sweep {
            key,
            source,
            destinations,
            detection,
            reads,
            ..
        } = sweep;
        // Drain each destination's write queue, derived from the state (ENG-22), in the
        // order a new replica is provisioned in (GIT-28): the repository, its settings and
        // its refs, then its labels and milestones, then its issues, then their comments;
        // it is `replicating` once they all landed.
        // Until the cycle's end, the drain stops between repositories: what is left is in
        // the state, and the next cycle's drain starts where this one stopped.
        let (mut labels, mut milestones, issues) = (reads.labels, reads.milestones, reads.issues);
        let refs_waiting = pending.refs_waiting();
        // Only the repositories a destination selects are drained to it (ENG-58).
        let pairs: Vec<(&Destination, &Swept)> = destinations
            .iter()
            .flat_map(|destination| {
                let repositories = detection.repositories.iter().filter(|swept| {
                    destination.standings.get(&swept.repository.origin.key)
                        == Some(&Standing::Selected)
                });
                repositories.map(move |swept| (destination, swept))
            })
            .collect();
        let from = pending.drain_from.take().and_then(|(name, key)| {
            pairs.iter().position(|(destination, swept)| {
                destination.id.destination == name && swept.repository.origin.key == key
            })
        });
        let from = from.unwrap_or(0);
        for turn in 0..pairs.len() {
            let (destination, swept) = pairs[(from + turn) % pairs.len()];
            if until.passed(self.clock.now()) || self.stop.is_stopped() {
                let resume = destination.id.destination.clone();
                pending.drain_from = Some((resume, swept.repository.origin.key.clone()));
                break;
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
                    self.report.failures += 1;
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
            // Refs the sweep saw move are pushed once they are read again.
            let refs_current = !refs_waiting.contains(&swept.repository.origin.key);
            let collections = Collections {
                labels: &mut labels,
                milestones: &mut milestones,
                issues: &issues,
            };
            let swept_too = &detection.repositories;
            let drained = self
                .drain_replica(
                    &source,
                    destination,
                    (swept, swept_too),
                    refs_current,
                    pending,
                    collections,
                )
                .await;
            let finished = drained.as_ref().is_ok_and(|finished| *finished);
            let closed = self.close_batch(destination, swept, finished).await;
            self.drained("archive", destination, swept, closed.map(|()| true));
            drained?;
        }
        // How long the oldest waiting work has waited (ADR 0016).
        let age = pending
            .backlog
            .oldest()
            .map_or(SignedDuration::ZERO, |oldest| {
                self.clock.now().duration_since(oldest)
            });
        tracing::info!(
            sync = %key,
            repositories = detection.repositories.len(),
            backlog = pending.backlog.len(),
            backlog_age = %format!("{age:#}"),
            "sweep done"
        );
        Ok(())
    }

    /// Brings one repository's replica on one destination up to date, in the order a new
    /// replica is provisioned in (GIT-28): the repository, then its labels and milestones,
    /// its issues and their comments, then its widening. Refs waiting on LFS objects hold
    /// back only the widening and the end of provisioning (GIT-29).
    /// `swept` comes with every repository its sweep reported, whose names a derived path
    /// never takes (ENG-66). Whether nothing is left pending for it: everything written,
    /// and no read of its source waiting.
    async fn drain_replica(
        &mut self,
        source: &Connected,
        destination: &Destination,
        (swept, sweep): (&Swept, &[Swept]),
        refs_current: bool,
        pending: &Pending,
        collections: Collections<'_>,
    ) -> Result<bool, Error> {
        let drained = self
            .drain_repository(source, destination, (swept, sweep), refs_current)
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
            self.report.failures += 1;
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
        let drained = self
            .drain_labels(source, destination, swept, collections.labels)
            .await;
        done &= self.drained("labels", destination, swept, drained);
        let drained = self
            .drain_milestones(source, destination, swept, collections.milestones)
            .await;
        done &= self.drained("milestones", destination, swept, drained);
        let drained = self
            .drain_issues(source, destination, swept, collections.issues)
            .await;
        done &= self.drained("issues", destination, swept, drained);
        let drained = self
            .drain_comments(source, destination, swept, collections.issues)
            .await;
        done &= self.drained("comments", destination, swept, drained);
        // A replica is widened last, once everything else landed, its source's reads
        // included; its provisioning ends with that widening (GIT-28).
        if done {
            if pending.waits_for(&swept.repository.origin.key) {
                done &= self.widened(destination, swept)?;
            } else {
                let widened = self.widen(destination, swept).await;
                done &= self.drained("visibility", destination, swept, widened);
            }
        }
        if done {
            self.provisioned(destination, swept)?;
        }
        Ok(done && !pending.waits_for(&swept.repository.origin.key))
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
                self.report.failures += 1;
                false
            }
        }
    }
}

/// What a sync's reads gathered this cycle, which its drains write.
struct Collections<'a> {
    labels: &'a mut LabelsRead,
    milestones: &'a mut MilestonesRead,
    issues: &'a IssuesRead,
}
