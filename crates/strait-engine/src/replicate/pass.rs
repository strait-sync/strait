// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! One sync's pass: probe its namespaces, detect what changed, read, then drain each
//! destination's write queue.

use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{Known, Outcome, Side, Swept};

use super::issues::IssuesRead;
use super::labels::LabelsRead;
use super::milestones::MilestonesRead;
use super::{COLLECTION_LISTING, Destination, Run, outcome_error};
use crate::store::{Authority, NamespaceOf, ObjectStore, RepositoryStore};
use crate::{ConfiguredNamespace, ConnectorOperation, Error, NamespaceError};

impl Run<'_> {
    pub(super) async fn sync(&mut self, key: &str) -> Result<(), Error> {
        let sync = &self.config.syncs[key];

        // Every namespace of the sync is probed before anything is read or written: one
        // that doesn't answer, or is refused, fails the sync and changes nothing.
        let source = self.connect(&sync.source.credential)?;
        let namespace = sync.source.namespace();
        let named = ConfiguredNamespace {
            side: Side::Source,
            key: format!("syncs.{key}.source"),
            namespace: namespace.clone(),
        };
        let (probed, declared) = self
            .probe(&source, &named, NamespaceOf::Source(key.to_string()))
            .await?;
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
            .cadence(&source.instance, scope, COLLECTION_LISTING)?
            .is_none_or(|last| {
                started.duration_since(last) >= self.config.collection_listing_interval()
            });
        let known = Known {
            counts: self.store.known(&source.instance)?,
            collections_due: Some(collections_due),
        };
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
        self.report.repositories += detection.repositories.len();
        tracing::info!(
            sync = %key,
            repositories = detection.repositories.len(),
            "sweep started"
        );

        // Read the source's refs. The cursor advances only once every repository it covers
        // has its refs recorded (ENG-19).
        let mut all_recorded = self
            .read_repositories(&source, &detection.repositories)
            .await?;
        // Read the objects detection reported changed, for exactly the pairs it reported
        // (ENG-16). The detection cursor advances only once every one is recorded (ENG-19).
        let mut issues = IssuesRead::new(
            declared.readable(ObjectKind::Issue),
            declared.readable(ObjectKind::Comment),
        );
        let mut labels = LabelsRead::new(declared.readable(ObjectKind::Label));
        let mut milestones = MilestonesRead::new(declared.readable(ObjectKind::Milestone));
        for changed in &detection.changed {
            let Some(swept) = detection
                .repositories
                .iter()
                .find(|swept| swept.repository.origin.key == changed.repository)
            else {
                tracing::warn!(
                    repository = %changed.repository,
                    "a change reported for a repository the sweep didn't report is ignored"
                );
                continue;
            };
            all_recorded &= match changed.kind {
                ObjectKind::Issue => {
                    self.read_issues(&source, swept, &mut issues, &mut labels)
                        .await
                }
                ObjectKind::Label => self.read_labels(&source, swept, &mut labels).await,
                ObjectKind::Milestone => {
                    self.read_milestones(&source, swept, &mut milestones).await
                }
                _ => true,
            };
        }
        if all_recorded {
            self.store.set_cursor(
                &source.instance,
                scope,
                ObjectKind::Repository,
                &detection.cursor,
            )?;
            if collections_due {
                self.store
                    .set_cadence(&source.instance, scope, COLLECTION_LISTING, started)?;
            }
        }

        // Drain each destination's write queue, derived from the state (ENG-22), in the
        // order a new replica is provisioned in (GIT-28): the repository, its settings and
        // its refs, then its labels and milestones, then its issues, then their comments;
        // it is `replicating` once they all landed.
        for destination in &destinations {
            for swept in &detection.repositories {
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
        tracing::info!(
            sync = %key,
            repositories = detection.repositories.len(),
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
