// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A cycle of the syncs, in four phases: each sync's namespaces probed, its source swept and
//! its selections evaluated, then each one's narrowings written, then each one's source
//! backlog worked, then each one's destinations drained. Narrowing comes before everything
//! else, and every sync's reads before any other write, so that one sync's writes never
//! hold another sync's reads (ENG-7).

use std::collections::{BTreeMap, BTreeSet};

use jiff::{SignedDuration, Timestamp};

use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{Detection, Known, Outcome, Pass, Side, Swept};

use super::backlog::{Listing, Pending, Reads, Until, Work, spent_since};
use super::issues::IssuesRead;
use super::labels::LabelsRead;
use super::milestones::MilestonesRead;
use super::repositories::Standing;
use super::{Connected, Destination, Run, outcome_error};
use crate::schedule::{Costs, PassKind, Slot};
use crate::store::{
    Authority, NamespaceOf, ObjectStore, RepositoryStore, ScheduleStore, SelectionStore,
};
use crate::{ConfiguredNamespace, ConnectorOperation, Error, NamespaceError};

/// What a sync's sweep leaves for its reads and its drain.
pub(crate) struct Sweep {
    key: String,
    source: Connected,
    /// The source namespace's login.
    scope: String,
    destinations: Vec<Destination>,
    detection: Detection,
    /// The collection listing the sweep carried, if it was due (ENG-10).
    listing: Option<Listing>,
    /// What the sweep costs, as the ledger corrects its estimate: what each budget holds
    /// back for the sweeps to come (ENG-9).
    keep: Costs,
    reads: Reads,
    /// The repositories whose reads catch up this cycle (ENG-59).
    catch_up: BTreeSet<String>,
    /// A destination whose account lacks the role or the push the sync takes: the sync
    /// fails once the narrowing phase wrote what narrows (FJ-6, ENG-61).
    refused: Option<Error>,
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
        // The namespaces whose collections a sweep lists this cycle: one sweep does.
        let mut listed = BTreeSet::new();
        for &key in order {
            if self.stop.is_stopped() {
                break;
            }
            // In the daemon, a sync whose requests would wait past the cycle's end, for a
            // backoff or a `Retry-After`, waits for a later cycle: it holds no other sync.
            if let Until::Deadline(end) = until
                && let Some((instance, held)) = self.held_past(key, end)
            {
                tracing::warn!(sync = %key, %instance, until = %held, "the sync waits for its instance");
                continue;
            }
            let pending = pending.entry(key.to_string()).or_default();
            match self.sweep(key, pending, &mut listed).await {
                Ok(sweep) => sweeps.push(sweep),
                Err(error) => self.failed(key, &error),
            }
            self.record_pacing()?;
        }

        // Narrowing comes first of all the work: within the cycle that detected it, before
        // any read and any other write (ENG-7, ENG-61).
        for sweep in &sweeps {
            if self.stop.is_stopped() {
                break;
            }
            let narrowed = self
                .narrow(&sweep.destinations, &sweep.detection.repositories)
                .await;
            if let Err(error) = narrowed {
                self.failed(&sweep.key, &error);
            }
            if let Some(error) = &sweep.refused {
                self.failed(&sweep.key, error);
                continue;
            }
            // An orphaned replica's writes come after every narrowing (ENG-61).
            let tended = self.tend_orphans(&sweep.source, &sweep.destinations).await;
            if let Err(error) = tended {
                self.failed(&sweep.key, &error);
            }
            self.record_pacing()?;
        }
        // A refused sync gets nothing past its narrowings.
        sweeps.retain(|sweep| sweep.refused.is_none());

        // A budget holds back what every sweep drawing on it costs, whichever credential of
        // its account they use, and an instance's pace is what all its syncs' work spent
        // (ENG-8, ENG-9).
        let mut keep: BTreeMap<(String, String), Costs> = BTreeMap::new();
        for sweep in &sweeps {
            add(
                keep.entry(self.budget_of(&sweep.source)).or_default(),
                &sweep.keep,
            );
        }
        let mut spent: BTreeMap<String, Costs> = BTreeMap::new();
        let mut read = Vec::new();
        for mut sweep in sweeps {
            if self.stop.is_stopped() {
                break;
            }
            let pending = pending.entry(sweep.key.clone()).or_default();
            let budget = self.budget_of(&sweep.source);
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
            if self.stop.is_stopped() {
                break;
            }
            let key = sweep.key.clone();
            let pending = pending.entry(key.clone()).or_default();
            if let Err(error) = self.drain(sweep, pending, until).await {
                self.failed(&key, &error);
            }
            self.record_pacing()?;
        }
        // What every sync keeps waiting, swept this cycle or not.
        self.report.backlog = pending.values().map(Pending::len).sum();
        Ok(())
    }

    /// The instance a sync's requests would wait on past `end`, and until when.
    fn held_past(&self, key: &str, end: Timestamp) -> Option<(String, Timestamp)> {
        let sync = &self.config.syncs[key];
        let destinations = sync
            .destinations
            .values()
            .map(|destination| &destination.credential);
        std::iter::once(&sync.source.credential)
            .chain(destinations)
            .filter_map(|credential| {
                let instance = &self.config.credentials[credential].instance;
                let held = self.pacing.held_until(instance, credential)?;
                (held >= end).then(|| (instance.clone(), held))
            })
            .max_by_key(|(_, held)| *held)
    }

    /// The budgets a source's requests draw on: its instance's, its account's.
    fn budget_of(&self, source: &Connected) -> (String, String) {
        let holder = self
            .pacing
            .budgets()
            .holder(&source.instance, &source.credential_key);
        (source.instance.clone(), holder)
    }

    fn failed(&mut self, key: &str, error: &Error) {
        tracing::error!(sync = %key, "the sync failed: {error}");
        self.report.failures += 1;
    }

    /// Probes a sync's namespaces, sweeps its source, and queues in its backlog what the
    /// sweep found and the scheduled work that fell due.
    async fn sweep(
        &mut self,
        key: &str,
        pending: &mut Pending,
        listed: &mut BTreeSet<(String, String)>,
    ) -> Result<Sweep, Error> {
        let sync = &self.config.syncs[key];

        // Every namespace of the sync is probed before anything is read or written: one
        // that doesn't answer, or is refused, fails the sync and changes nothing. An account
        // without the role or the push the sync takes fails it too, but only after the
        // narrowing phase: what narrows is written whatever else waits (FJ-6, ENG-61). The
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
        self.source_ids.insert(key.to_string(), probed.id);
        let probe_cost = spent_since(&before_probe, &self.spent(&source));
        let mut destinations = Vec::new();
        let mut refused = None;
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
            // Its capabilities, for each scope the probe and the container probes read
            // (ENG-35, ENG-36).
            match self
                .probed(&mut destination, &destination_named, &declared)
                .await
            {
                Ok(()) => {}
                Err(
                    error @ Error::Namespace(
                        NamespaceError::NoRole(_) | NamespaceError::NoPush { .. },
                    ),
                ) => {
                    refused.get_or_insert(error);
                }
                Err(error) => return Err(error),
            }
            destination.namespace_owner = declared.namespace_owner;
            destination.size_limit = declared.size;
            destination.push_limit = declared.push;
            destination.object_formats = declared.object_formats.clone();
            destination.title_limit = declared.title;
            destination.degraded = declared.degraded.clone();
            destination.visibilities = declared.visibilities.clone();
            destination.lfs_server = declared.lfs_server;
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
        // Collections past their first 100 items are listed at their own cadence, by one
        // sweep of the namespace, and not again while what a listing found waits (ENG-10).
        let started = self.clock.now();
        let due = self
            .store
            .due(&source.instance, scope, &Slot::CollectionListing.name())?;
        let collections_due = due.is_none_or(|due| due <= started)
            && pending.listing.is_none()
            && listed.insert((source.instance.clone(), scope.clone()));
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
        let detection = match self.settle(&source, detected) {
            Ok(Ok(detection)) if detection.namespace_id != probed.id => Err(Error::Namespace(
                NamespaceError::SweptAnother(named.clone()),
            )),
            Ok(Ok(detection)) => Ok(detection),
            // Never read as every repository vanished (ENG-91).
            Ok(Err(Outcome::NotFound)) => {
                Err(Error::Namespace(NamespaceError::Vanished(named.clone())))
            }
            Ok(Err(outcome)) => Err(outcome_error(ConnectorOperation::Detect, outcome)),
            Err(error) => Err(error),
        };
        let mut actual = spent_since(&before, &self.spent(&source));
        for (bucket, cost) in probe_cost {
            *actual.entry(bucket).or_default() += cost;
        }
        let keep = self
            .ledger
            .corrected(&source.instance, PassKind::Sweep, &estimated);
        // A sweep that failed is recorded with what it spent (ENG-6).
        let failed = detection.is_err();
        self.record_pass(&source, PassKind::Sweep, scope, (estimated, actual), failed);
        let detection = detection?;
        self.report.repositories += detection.repositories.len();
        pending.repositories = detection.repositories.len() as u64;
        tracing::info!(
            sync = %key,
            repositories = detection.repositories.len(),
            "sweep started"
        );
        // The events the source reported: what reaches each replica follows from the state
        // the sweep records, so that a cycle that fails redoes it (ENG-62).
        for event in &detection.events {
            tracing::info!(
                sync = %key,
                repository = %event.repository,
                event = %event.kind,
                "repository event"
            );
        }
        self.record_repositories(&detection.repositories)?;
        // A replica whose repository the sweep no longer reports goes `orphaned` once a
        // read confirms it gone, before the selection reads the sweep (ENG-63).
        self.confirm_vanished(
            key,
            &source,
            &namespace,
            &destinations,
            &detection.repositories,
        )
        .await?;
        let swept_at = self.clock.now();
        self.store.record_sweep(key, swept_at)?;
        // Each destination's rules, evaluated on every sweep (ENG-58).
        let selected = self.select(key, &mut destinations, &detection.repositories, swept_at)?;

        // Queue what the sweep found and what fell due, then work the backlog: the
        // source's refs, the objects detection reported changed, for exactly the pairs it
        // reported (ENG-16), and the cadences' work.
        self.queue(&source, scope, pending, &detection, &selected, swept_at)?;
        pending.detected(swept_at, detection.cursor.clone());
        let reads = Reads {
            issues: IssuesRead::new(
                declared.readable(ObjectKind::Issue),
                declared.readable(ObjectKind::Comment),
            ),
            labels: LabelsRead::new(declared.readable(ObjectKind::Label)),
            milestones: MilestonesRead::new(declared.readable(ObjectKind::Milestone)),
        };
        Ok(Sweep {
            key: key.to_string(),
            source,
            scope: scope.clone(),
            destinations,
            detection,
            listing: collections_due.then_some(Listing { due, started }),
            keep,
            reads,
            catch_up: selected.catch_up,
            refused,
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
            .work(
                (&sweep.key, source),
                &repositories,
                pending,
                reads,
                keep,
                until,
            )
            .await?;
        // A catch-up whose reads all landed is done; one with reads left keeps them in the
        // backlog, and a restart queues it again (ENG-59).
        for key in &sweep.catch_up {
            if !pending.waits_for(key)
                && let Some(swept) = repositories.get(key.as_str())
            {
                self.store
                    .clear_unread(&sweep.key, &swept.repository.origin)?;
                pending.catching_up.remove(key);
            }
        }

        // The state's detection cursor advances to the newest one whose changes were all
        // read (ENG-19). A collection listing falls due an interval on once the reads it
        // found landed: until then the state keeps it due, so that a restart lists again
        // what the backlog lost; and once only, when another sync of the namespace moved it
        // on meanwhile (ENG-10).
        if let Some(cursor) = pending.settled() {
            self.store
                .set_cursor(&source.instance, scope, ObjectKind::Repository, &cursor)?;
        }
        if let Some(listing) = sweep.listing.take() {
            pending.listing = Some(listing);
        }
        if let Some(listing) = pending.listing
            && !pending.collections_wait()
        {
            pending.listing = None;
            let name = Slot::CollectionListing.name();
            if self.store.due(&source.instance, scope, &name)? == listing.due {
                self.ran(source, Slot::CollectionListing, scope, listing.started)?;
            }
        }
        // A repository whose issues still wait to be read gets no new copies before
        // them, so that copies keep the source's order (FJ-20).
        for work in pending.backlog.keys() {
            if let Work::Read(repository, ObjectKind::Issue) = work {
                reads.issues.held.insert(repository.clone());
            }
        }
        Ok(spent)
    }

    /// Drains a sync's destinations, as far as `until` lets them go.
    async fn drain(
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

/// Adds what `costs` spends to `into`.
fn add(into: &mut Costs, costs: &Costs) {
    for (bucket, cost) in costs {
        *into.entry(bucket.clone()).or_default() += cost;
    }
}
