// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A sync's source side of a cycle: its namespaces probed and its source swept, then its
//! backlog worked, which leaves its destinations' drain what the source changed (ENG-6,
//! ENG-9, ENG-16, ENG-19).

use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{Detection, Known, Outcome, Pass, Side, Swept};

use super::backlog::{CadenceRun, Pending, Reads, Until, Work, spent_since};
use super::connect::Reach;
use super::issues::IssuesRead;
use super::labels::LabelsRead;
use super::milestones::MilestonesRead;
use super::queues::QueueKey;
use super::releases::ReleasesRead;
use super::{Connected, Destination, Run, outcome_error};
use crate::schedule::{Costs, DeletionBound, PassKind, Slot};
use crate::store::{NamespaceOf, ObjectStore, ScheduleStore, SelectionStore};
use crate::{ConfiguredNamespace, ConnectorOperation, Error, NamespaceError};

/// What a sync's sweep leaves for its reads and its drain.
pub(super) struct Sweep {
    pub(super) key: String,
    pub(super) source: Connected,
    /// The source namespace's login.
    pub(super) scope: String,
    pub(super) destinations: Vec<Destination>,
    pub(super) detection: Detection,
    /// The collection listing and the relation probe the sweep carried, where due (ENG-10).
    pub(super) listing: Option<CadenceRun>,
    pub(super) probing: Option<CadenceRun>,
    /// What the sweep costs, as the ledger corrects its estimate: what each budget holds
    /// back for the sweeps to come (ENG-9).
    pub(super) keep: Costs,
    pub(super) reads: Reads,
    /// How soon the source's deletions are found (ENG-11).
    pub(super) deletion_bound: DeletionBound,
    /// The repositories whose reads catch up this cycle (ENG-59).
    pub(super) catch_up: BTreeSet<String>,
    /// Why each refused destination is: they fail once the narrowing phase wrote what
    /// narrows (FJ-6, ENG-61).
    pub(super) refused: Vec<Error>,
    /// The repositories whose source refs, and those any of whose reads, wait in the backlog
    /// once this cycle's reads are done, for the drains.
    pub(super) refs_waiting: BTreeSet<String>,
    pub(super) reads_waiting: BTreeSet<String>,
    /// Whether one of those reads waits for the source's budget, or one of another sync that
    /// draws on it.
    pub(super) budget_waits: bool,
}

impl Sweep {
    /// Whether every destination is refused: the sync gets nothing past its narrowings.
    pub(super) fn is_refused(&self) -> bool {
        let mut destinations = self.destinations.iter();
        !self.destinations.is_empty()
            && destinations.all(|destination| destination.reach == Reach::Refused)
    }
}

impl Run<'_> {
    /// Probes a sync's namespaces, sweeps its source, and queues in its backlog what the
    /// sweep found and the scheduled work that fell due. The probe of a destination waits
    /// for nothing past `front`, and none goes to a destination whose queue is `busy`.
    pub(super) async fn sweep(
        &mut self,
        key: &str,
        pending: &mut Pending,
        carried: &mut BTreeSet<(String, String)>,
        (busy, front): (&BTreeSet<QueueKey>, Option<Timestamp>),
    ) -> Result<Sweep, Error> {
        let sync = &self.config.syncs[key];

        // Every namespace of the sync is probed before anything is read or written: a source
        // that doesn't answer, or is refused, fails the sync and changes nothing, and a
        // destination gets nothing this cycle, which holds back no other (ENG-23). One
        // whose account lacks the role or the push the sync takes gets its narrowings
        // alone: what narrows is written whatever else waits (FJ-6, ENG-61). The source's
        // probe counts with the sweep's cost.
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
        let (mut destinations, refused) = self.probe_destinations(key, busy, front).await?;

        // Detect: the engine passes what it knows and keeps the cursor (ENG-16, ST-14).
        let scope = namespace.login.clone();
        let scope = &scope;
        let cursor = match pending.cursor() {
            Some(cursor) => Some(cursor.clone()),
            None => self
                .store
                .cursor(&source.instance, scope, ObjectKind::Repository)?,
        };
        // Collections past their first 100 items are listed, and relation changes probed for,
        // each at its own cadence, and not again while what the last one found waits (ENG-10).
        // One sweep of the namespace lists the collections. Every sync probes: what one finds
        // in a repository only another selects would be lost, its cursor past it.
        let listing = match pending.listing {
            Some(_) => None,
            None => self
                .due_run(&source, Slot::CollectionListing, scope)?
                .filter(|_| carried.insert((source.instance.clone(), scope.clone()))),
        };
        let probing = match pending.probing {
            Some(_) => None,
            None => self.due_run(&source, Slot::RelationProbe, scope)?,
        };
        let known = Known {
            counts: self.store.known(&source.instance)?,
            collections_due: Some(listing.is_some()),
            relations_due: Some(probing.is_some()),
        };
        // Each pass is estimated before it runs, and its actual cost recorded (ENG-6).
        let sweep = Pass::Sweep {
            namespace: namespace.clone(),
            repositories: pending.repositories,
            collections_due: Some(listing.is_some()),
            relations_due: Some(probing.is_some()),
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
        let bound = self.deletion_bound(&source, &declared.probe);
        self.report.deletion_bounds.insert(key.to_string(), bound);
        let queued = (key, &source);
        self.queue(queued, pending, &detection, &selected, swept_at, bound)?;
        pending.detected(swept_at, detection.cursor.clone());
        let reads = Reads {
            issues: IssuesRead::new(
                declared.readable(ObjectKind::Issue),
                declared.readable(ObjectKind::Comment),
            ),
            labels: LabelsRead::new(declared.readable(ObjectKind::Label)),
            milestones: MilestonesRead::new(declared.readable(ObjectKind::Milestone)),
            releases: ReleasesRead::new(
                declared.readable(ObjectKind::Release),
                declared.readable(ObjectKind::Asset),
            ),
        };
        Ok(Sweep {
            key: key.to_string(),
            source,
            scope: scope.clone(),
            destinations,
            detection,
            listing,
            probing,
            keep,
            reads,
            deletion_bound: bound,
            catch_up: selected.catch_up,
            refused,
            refs_waiting: BTreeSet::new(),
            reads_waiting: BTreeSet::new(),
            budget_waits: false,
        })
    }

    /// The run of a cadence the sweep of `scope` would carry, if it is due.
    fn due_run(
        &self,
        source: &Connected,
        slot: Slot,
        scope: &str,
    ) -> Result<Option<CadenceRun>, Error> {
        let started = self.clock.now();
        let due = self.store.due(&source.instance, scope, &slot.name())?;
        let is_due = due.is_none_or(|due| due <= started);
        Ok(is_due.then_some(CadenceRun { due, started }))
    }

    /// Records that a cadence a sweep carried ran, once what it found is read; once only, when
    /// another sync of the namespace moved it on meanwhile.
    fn landed(
        &mut self,
        source: &Connected,
        slot: Slot,
        scope: &str,
        run: CadenceRun,
    ) -> Result<(), Error> {
        if self.store.due(&source.instance, scope, &slot.name())? == run.due {
            self.ran(source, slot, scope, run.started)?;
        }
        Ok(())
    }

    /// Works a sync's backlog as far as `until` lets it go, past what `keep` holds back on
    /// each budget, and returns what the work spent.
    pub(super) async fn read(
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
            refs_waiting,
            reads_waiting,
            budget_waits,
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
        // read (ENG-19). A collection listing or a relation probe falls due an interval on
        // once the reads it found landed: until then the state keeps it due, so that a restart
        // finds again what the backlog lost (ENG-10).
        if let Some(cursor) = pending.settled() {
            self.store
                .set_cursor(&source.instance, scope, ObjectKind::Repository, &cursor)?;
        }
        pending.listing = sweep.listing.take().or(pending.listing);
        pending.probing = sweep.probing.take().or(pending.probing);
        if !pending.collections_wait()
            && let Some(listing) = pending.listing.take()
        {
            self.landed(source, Slot::CollectionListing, scope, listing)?;
        }
        if !pending.relations_wait()
            && let Some(probing) = pending.probing.take()
        {
            self.landed(source, Slot::RelationProbe, scope, probing)?;
        }
        // A repository whose issues still wait to be read gets no new copies before
        // them, so that copies keep the source's order (FJ-20).
        for work in pending.backlog.keys() {
            if let Work::Read(repository, ObjectKind::Issue) = work {
                reads.issues.held.insert(repository.clone());
            }
        }
        *refs_waiting = pending.refs_waiting();
        *reads_waiting = pending.reads_waiting();
        *budget_waits = pending.budget_waits();
        Ok(spent)
    }
}
