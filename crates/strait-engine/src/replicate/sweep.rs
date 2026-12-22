// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A sync's source side of a cycle: its namespaces probed and its source swept, then its
//! backlog worked, which leaves its destinations' drain what the source changed (ENG-6,
//! ENG-9, ENG-16, ENG-19).

use std::collections::{BTreeMap, BTreeSet};

use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{Detection, Known, Outcome, Pass, Side, Swept};

use super::backlog::{Listing, Pending, Reads, Until, Work, spent_since};
use super::issues::IssuesRead;
use super::labels::LabelsRead;
use super::milestones::MilestonesRead;
use super::{Connected, Destination, Run, outcome_error};
use crate::schedule::{Costs, PassKind, Slot};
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
    /// The collection listing the sweep carried, if it was due (ENG-10).
    pub(super) listing: Option<Listing>,
    /// What the sweep costs, as the ledger corrects its estimate: what each budget holds
    /// back for the sweeps to come (ENG-9).
    pub(super) keep: Costs,
    pub(super) reads: Reads,
    /// The repositories whose reads catch up this cycle (ENG-59).
    pub(super) catch_up: BTreeSet<String>,
    /// A destination whose account lacks the role or the push the sync takes: the sync
    /// fails once the narrowing phase wrote what narrows (FJ-6, ENG-61).
    pub(super) refused: Option<Error>,
}

impl Run<'_> {
    /// Probes a sync's namespaces, sweeps its source, and queues in its backlog what the
    /// sweep found and the scheduled work that fell due.
    pub(super) async fn sweep(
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
}
