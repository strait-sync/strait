// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A cycle of the syncs, in three phases: each sync's namespaces probed and its source
//! swept, then each one's source backlog worked, then each one's destinations drained.
//! Every sync's reads come before any write, so that one sync's writes never hold another
//! sync's reads (ENG-7).

use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};

use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{Detection, Known, Outcome, Pass, Side, Swept};

use super::backlog::{Pending, Reads, Until, Work, spent_since};
use super::issues::IssuesRead;
use super::labels::LabelsRead;
use super::milestones::MilestonesRead;
use super::{Connected, Destination, Run, outcome_error};
use crate::schedule::{Costs, PassKind, Slot};
use crate::store::{Authority, NamespaceOf, ObjectStore, RepositoryStore, ScheduleStore};
use crate::{ConfiguredNamespace, ConnectorOperation, Error, NamespaceError};

/// What a sync's sweep leaves for its reads and its drain.
pub(crate) struct Sweep {
    key: String,
    source: Connected,
    /// The source namespace's login.
    scope: String,
    destinations: Vec<Destination>,
    detection: Detection,
    /// When the sweep started, which the collection-listing cadence counts from.
    started: Timestamp,
    collections_due: bool,
    /// What the sweep costs, as the ledger corrects its estimate: what each budget holds
    /// back for the sweeps to come (ENG-9).
    keep: Costs,
    reads: Reads,
}

impl Run<'_> {
    /// Runs one cycle of the syncs, in `order`, as far as `until` lets each go: every one
    /// swept, then every one's backlog worked in priority order, then every one's
    /// destinations drained (ENG-7, ENG-9). A sync that fails fails this cycle only.
    pub(crate) async fn cycle(
        &mut self,
        order: &[&str],
        pending: &mut BTreeMap<String, Pending>,
        until: Until,
    ) -> Result<(), Error> {
        let mut sweeps = Vec::new();
        for &key in order {
            let pending = pending.entry(key.to_string()).or_default();
            match self.sweep(key, pending).await {
                Ok(sweep) => sweeps.push(sweep),
                Err(error) => self.failed(key, &error),
            }
            self.record_pacing()?;
        }

        // A budget holds back what every sweep drawing on it costs, and an instance's pace
        // is what all its syncs' work spent (ENG-8, ENG-9).
        let mut keep: BTreeMap<(String, String), Costs> = BTreeMap::new();
        for sweep in &sweeps {
            let budget = (
                sweep.source.instance.clone(),
                sweep.source.credential_key.clone(),
            );
            add(keep.entry(budget).or_default(), &sweep.keep);
        }
        let mut spent: BTreeMap<String, Costs> = BTreeMap::new();
        let mut read = Vec::new();
        for mut sweep in sweeps {
            let pending = pending.entry(sweep.key.clone()).or_default();
            let budget = (
                sweep.source.instance.clone(),
                sweep.source.credential_key.clone(),
            );
            match self.read(&mut sweep, pending, &keep[&budget], until).await {
                Ok(costs) => {
                    add(spent.entry(budget.0).or_default(), &costs);
                    read.push(sweep);
                }
                Err(error) => self.failed(&sweep.key, &error),
            }
            self.record_pacing()?;
        }
        for (instance, costs) in &spent {
            self.ledger.record_cycle(instance, costs);
        }

        for sweep in read {
            let key = sweep.key.clone();
            let pending = pending.entry(key.clone()).or_default();
            if let Err(error) = self.drain(sweep, pending, until).await {
                self.failed(&key, &error);
            }
            self.record_pacing()?;
        }
        Ok(())
    }

    fn failed(&mut self, key: &str, error: &Error) {
        tracing::error!(sync = %key, "the sync failed: {error}");
        self.report.failures += 1;
    }

    /// Probes a sync's namespaces, sweeps its source, and queues in its backlog what the
    /// sweep found and the scheduled work that fell due.
    async fn sweep(&mut self, key: &str, pending: &mut Pending) -> Result<Sweep, Error> {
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
        let scope = namespace.login.clone();
        let scope = &scope;
        let cursor = match pending.cursor() {
            Some(cursor) => Some(cursor.clone()),
            None => self
                .store
                .cursor(&source.instance, scope, ObjectKind::Repository)?,
        };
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
        let swept_at = self.clock.now();
        self.store.record_sweep(key, swept_at)?;

        // Queue what the sweep found and what fell due, then work the backlog: the
        // source's refs, the objects detection reported changed, for exactly the pairs it
        // reported (ENG-16), and the cadences' work.
        self.queue(&source, scope, pending, &detection, swept_at)?;
        pending.detected(swept_at, detection.cursor.clone());
        let reads = Reads {
            issues: IssuesRead::new(
                declared.readable(ObjectKind::Issue),
                declared.readable(ObjectKind::Comment),
            ),
            labels: LabelsRead::new(declared.readable(ObjectKind::Label)),
            milestones: MilestonesRead::new(declared.readable(ObjectKind::Milestone)),
            failed: false,
        };
        Ok(Sweep {
            key: key.to_string(),
            source,
            scope: scope.clone(),
            destinations,
            detection,
            started,
            collections_due,
            keep,
            reads,
        })
    }

    /// Works a sync's backlog as far as `until` lets it go, past what `keep` holds back on
    /// each budget, and returns what the work spent.
    async fn read(
        &mut self,
        sweep: &mut Sweep,
        pending: &mut Pending,
        keep: &Costs,
        until: Until,
    ) -> Result<Costs, Error> {
        let Sweep {
            source,
            scope,
            detection,
            reads,
            ..
        } = sweep;
        let repositories: BTreeMap<&str, &Swept> = detection
            .repositories
            .iter()
            .map(|swept| (swept.repository.origin.key.as_str(), swept))
            .collect();
        let spent = self
            .work(source, &repositories, pending, reads, keep, until)
            .await?;

        // The state's detection cursor advances to the newest one whose changes were all
        // read (ENG-19). The collection listing the sweep carried falls due an interval on
        // unless a read failed: a listing whose changes wait in the backlog isn't run
        // again (ENG-10).
        if let Some(cursor) = pending.settled() {
            self.store
                .set_cursor(&source.instance, scope, ObjectKind::Repository, &cursor)?;
        }
        if sweep.collections_due && !reads.failed {
            self.ran(source, Slot::CollectionListing, scope, sweep.started)?;
        }
        // A repository whose issues still wait to be read gets no new copies before
        // them, so that copies keep the source's order (FJ-20).
        for work in pending.backlog.keys() {
            if let Work::Read(repository, ObjectKind::Issue) = work {
                reads.issues.held.insert(repository.clone());
            }
        }
        self.report.backlog += pending.backlog.len();
        Ok(spent)
    }

    /// Drains a sync's destinations, as far as `until` lets them go.
    async fn drain(&mut self, sweep: Sweep, pending: &Pending, until: Until) -> Result<(), Error> {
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

/// Adds what `costs` spends to `into`.
fn add(into: &mut Costs, costs: &Costs) {
    for (bucket, cost) in costs {
        *into.entry(bucket.clone()).or_default() += cost;
    }
}
