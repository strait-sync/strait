// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! One sync's cycle: probe its namespaces, sweep the source, work the source backlog, then
//! drain each destination's write queue.

use std::collections::BTreeMap;

use jiff::SignedDuration;

use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{Known, Outcome, Pass, Side, Swept};

use super::backlog::{Pending, Reads, Until, Work};
use super::issues::IssuesRead;
use super::labels::LabelsRead;
use super::milestones::MilestonesRead;
use super::{Destination, Run, outcome_error};
use crate::schedule::{Costs, PassKind, Slot};
use crate::store::{Authority, NamespaceOf, ObjectStore, RepositoryStore, ScheduleStore};
use crate::{ConfiguredNamespace, ConnectorOperation, Error, NamespaceError};

impl Run<'_> {
    /// Runs one cycle of a sync: its namespaces probed, its source swept, the work the
    /// sweep found and the work that fell due queued in its backlog and worked in priority
    /// order, then its destinations drained, as far as `until` lets each go (ENG-7, ENG-9).
    pub(crate) async fn sync(
        &mut self,
        key: &str,
        pending: &mut Pending,
        until: Until,
    ) -> Result<(), Error> {
        let sync = &self.config.syncs[key];

        // Every namespace of the sync is probed before anything is read or written: one
        // that doesn't answer, or is refused, fails the sync and changes nothing. The
        // source's probe counts with the sweep's cost.
        let source = self.connect(&sync.source.credential)?;
        let namespace = sync.source.namespace();
        let named = ConfiguredNamespace {
            side: Side::Source,
            key: format!("syncs.{key}.source"),
            namespace: namespace.clone(),
        };
        let before_probe = self.spent(&source);
        let (probed, declared) = self
            .probe(&source, &named, NamespaceOf::Source(key.to_string()))
            .await?;
        let probe_cost = spent_since(&before_probe, &self.spent(&source));
        let mut destinations = Vec::new();
        for name in sync.destinations.keys() {
            let mut destination = self.destination(key, name)?;
            let destination_named = ConfiguredNamespace {
                side: Side::Destination,
                key: format!("syncs.{key}.destinations.{name}"),
                namespace: destination.namespace.clone(),
            };
            let (_, declared) = self
                .probe(
                    &destination.connected,
                    &destination_named,
                    NamespaceOf::Destination(destination.id.clone()),
                )
                .await?;
            destination.namespace_owner = declared.namespace_owner;
            destination.size_limit = declared.size;
            destination.title_limit = declared.title;
            destination.degraded = declared.degraded.clone();
            destinations.push(destination);
        }

        // Detect: the engine passes what it knows and keeps the cursor (ENG-16, ST-14).
        let scope = &namespace.login;
        let cursor = self
            .store
            .cursor(&source.instance, scope, ObjectKind::Repository)?;
        // Collections past their first 100 items are listed at their own cadence (ENG-10).
        let started = self.clock.now();
        let collections_due = self
            .store
            .due(&source.instance, scope, &Slot::CollectionListing.name())?
            .is_none_or(|due| due <= started);
        let known = Known {
            counts: self.store.known(&source.instance)?,
            collections_due: Some(collections_due),
        };
        // Each pass is estimated before it runs, and its actual cost recorded (ENG-6).
        let sweep = Pass::Sweep {
            namespace: namespace.clone(),
            repositories: pending.repositories,
            collections_due: Some(collections_due),
        };
        let estimated = self.estimate(&source, sweep).await;
        let before = self.spent(&source);
        let detected = source
            .connector
            .detect(&namespace, cursor.as_ref(), &known)
            .await;
        let detection = self
            .settle(&source, detected)?
            .map_err(|outcome| match outcome {
                // Never read as every repository vanished (ENG-91).
                Outcome::NotFound => Error::Namespace(NamespaceError::Vanished(named.clone())),
                outcome => outcome_error(ConnectorOperation::Detect, outcome),
            })?;
        if detection.namespace_id != probed.id {
            return Err(Error::Namespace(NamespaceError::SweptAnother(named)));
        }
        let mut actual = spent_since(&before, &self.spent(&source));
        for (bucket, cost) in probe_cost {
            *actual.entry(bucket).or_default() += cost;
        }
        let keep = self
            .ledger
            .corrected(&source.instance, PassKind::Sweep, &estimated);
        self.record_pass(&source, PassKind::Sweep, scope, estimated, actual);
        self.report.repositories += detection.repositories.len();
        pending.repositories = detection.repositories.len() as u64;
        tracing::info!(
            sync = %key,
            repositories = detection.repositories.len(),
            "sweep started"
        );
        self.record_repositories(&detection.repositories)?;
        self.store.record_sweep(key, self.clock.now())?;

        // Queue what the sweep found and what fell due, then work the backlog: the
        // source's refs, the objects detection reported changed, for exactly the pairs it
        // reported (ENG-16), and the cadences' work.
        self.queue(&source, scope, pending, &detection)?;
        let mut reads = Reads {
            issues: IssuesRead::new(
                declared.readable(ObjectKind::Issue),
                declared.readable(ObjectKind::Comment),
            ),
            labels: LabelsRead::new(declared.readable(ObjectKind::Label)),
            milestones: MilestonesRead::new(declared.readable(ObjectKind::Milestone)),
            failed: false,
        };
        let repositories: BTreeMap<&str, &Swept> = detection
            .repositories
            .iter()
            .map(|swept| (swept.repository.origin.key.as_str(), swept))
            .collect();
        self.work(&source, &repositories, pending, &mut reads, &keep, until)
            .await?;

        // The detection cursor advances once every change it reported is recorded, none
        // failed and none waits (ENG-19). The collection listing it carried falls due an
        // interval on unless a read failed: a listing whose changes wait in the backlog
        // isn't run again (ENG-10).
        if !reads.failed && !pending.changes_wait() {
            self.store.set_cursor(
                &source.instance,
                scope,
                ObjectKind::Repository,
                &detection.cursor,
            )?;
        }
        if collections_due && !reads.failed {
            let slot = Slot::CollectionListing;
            let due = self.store.due(&source.instance, scope, &slot.name())?;
            let next = crate::schedule::cadence::next_due(
                due.unwrap_or(started),
                started,
                slot.interval(self.config),
            );
            self.store
                .set_due(&source.instance, scope, &slot.name(), next)?;
            *self.report.slots.entry(slot.name()).or_default() += 1;
        }
        // A repository whose issues still wait to be read gets no new copies before
        // them, so that copies keep the source's order (FJ-20).
        for work in pending.backlog.keys() {
            if let Work::Read(repository, ObjectKind::Issue) = work {
                reads.issues.held.insert(repository.clone());
            }
        }
        self.report.backlog += pending.backlog.len();

        // Drain each destination's write queue, derived from the state (ENG-22), in the
        // order a new replica is provisioned in (GIT-28): the repository, its settings and
        // its refs, then its labels and milestones, then its issues, then their comments;
        // it is `replicating` once they all landed.
        // Until the cycle's end, the drain stops between repositories: what is left is in
        // the state, and drained next cycle.
        let (mut labels, mut milestones, issues) = (reads.labels, reads.milestones, reads.issues);
        'drain: for destination in &destinations {
            for swept in &detection.repositories {
                if until.passed(self.clock.now()) {
                    break 'drain;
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
                let mut done = true;
                if let Err(error) = self.drain_repository(&source, destination, swept).await {
                    tracing::warn!(
                        repository = %swept.repository.origin.key,
                        sync = %destination.id.sync,
                        destination = %destination.id.destination,
                        "the replica wasn't brought up to date: {error}"
                    );
                    self.report.failures += 1;
                    done = false;
                    // A replica still provisioning gets no issue before its repository's
                    // own steps landed (GIT-28).
                    if self
                        .store
                        .replica(&swept.repository.origin, &destination.id)?
                        .is_none_or(|replica| replica.authority == Authority::Provisioning)
                    {
                        continue;
                    }
                }
                let drained = self
                    .drain_labels(&source, destination, swept, &mut labels)
                    .await;
                done &= self.drained("labels", destination, swept, drained);
                let drained = self
                    .drain_milestones(&source, destination, swept, &mut milestones)
                    .await;
                done &= self.drained("milestones", destination, swept, drained);
                let drained = self
                    .drain_issues(&source, destination, swept, &issues)
                    .await;
                done &= self.drained("issues", destination, swept, drained);
                let drained = self
                    .drain_comments(&source, destination, swept, &issues)
                    .await;
                done &= self.drained("comments", destination, swept, drained);
                if done {
                    self.provisioned(destination, swept)?;
                }
            }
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

/// What was spent on each bucket between two readings.
fn spent_since(before: &Costs, after: &Costs) -> Costs {
    after
        .iter()
        .map(|(bucket, cost)| {
            let before = before.get(bucket).copied().unwrap_or(0);
            (bucket.clone(), cost.saturating_sub(before))
        })
        .filter(|(_, cost)| *cost > 0)
        .collect()
}
