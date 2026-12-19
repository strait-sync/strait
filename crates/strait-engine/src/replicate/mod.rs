// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `strait run --once`: probe every sync's namespaces, sweep each source namespace once,
//! drain each destination's write queue, and return (CLI-15).
//!
//! No selection yet, so every repository a source namespace owns is provisioned.
//!
//! A sync runs in phases: probe its namespaces, detect what changed, read, then drain. Each
//! object kind has its own module with a read phase, which records what the source changed,
//! and a drain phase, which brings one repository's replica on one destination up to date:
//! `repositories` (the replica itself, its settings and its refs), `labels`, `milestones`,
//! `issues` and `comments`, whose read is their issues' and whose copies are written
//! through `copies`.

mod comments;
mod connect;
mod copies;
mod drift;
mod issues;
mod labels;
mod milestones;
mod namespaces;
pub(crate) mod repositories;

pub(crate) use connect::{Connected, Destination};
use issues::IssuesRead;
use labels::LabelsRead;
use milestones::MilestonesRead;

use std::path::PathBuf;

use jiff::Timestamp;
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{Known, Outcome, RepositoryPath, Side, Swept, WriteItem, Written};

use crate::config::Config;
use crate::git::Git;
use crate::pacing::Pacing;
use crate::pacing::clock::Clock;
use crate::pacing::transport;
use crate::registry::Registry;
use crate::store::{
    Authority, ConfigKeys, ConfigStore, DestinationId, NamespaceOf, ObjectStore, PacingStore,
    RepositoryStore, Sqlite, Store,
};
use crate::sync_log::{CopyOf, Entry, Kind, SyncLog};
use crate::{
    ConfiguredNamespace, ConnectorError, ConnectorOperation, DataDir, Error, NamespaceError,
};

/// What one run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub repositories: usize,
    pub provisioned: usize,
    /// Repositories a destination can't host, each logged: an action-needed condition for
    /// a person to resolve, such as a path a native repository holds (ADR 0016).
    pub not_provisioned: usize,
    pub refs_pushed: usize,
    pub refs_deleted: usize,
    pub refs_refused: usize,
    /// Refs and copies whose drift on a replica was corrected, a deleted copy created again
    /// included, each logged in the sync log (GIT-13, ENG-31, ENG-32).
    pub corrections: usize,
    /// Issue numbers found taken on a destination by an object Strait didn't write, each
    /// logged: the copy took the next free number (ENG-33).
    pub native_found: usize,
    /// Replicas that went `disconnected`, Strait unable to read them, or `missing`, deleted
    /// on their destination (ENG-32).
    pub disconnected: usize,
    pub missing: usize,
    /// Kept tips pruned so that a replica stays within its destination's size limit
    /// (GIT-18).
    pub tips_pruned: usize,
    /// Issues read from a source whose source fingerprint changed, new ones included
    /// (ENG-17).
    pub issues_read: usize,
    /// Issue copies created and updated on destinations.
    pub issues_created: usize,
    pub issues_updated: usize,
    /// Stubs created in place of issues the source reports not found before any copy of
    /// them was written, so that numbers keep the source's (ENG-92).
    pub stubs_created: usize,
    /// Comments read from a source whose source fingerprint changed, new ones included
    /// (ENG-17).
    pub comments_read: usize,
    /// Comment copies created and updated on destinations.
    pub comments_created: usize,
    pub comments_updated: usize,
    /// Labels and milestones read from a source whose source fingerprint changed, new ones
    /// included (ENG-17).
    pub labels_read: usize,
    pub milestones_read: usize,
    /// Label and milestone copies created and updated on destinations.
    pub labels_created: usize,
    pub labels_updated: usize,
    pub milestones_created: usize,
    pub milestones_updated: usize,
    /// Repositories or syncs that failed, each logged.
    pub failures: usize,
}

impl Report {
    /// Counts a copy of an object of `kind` written to a destination.
    fn count_written(&mut self, kind: ObjectKind, created: bool) {
        let (created_count, updated_count) = match kind {
            ObjectKind::Issue => (&mut self.issues_created, &mut self.issues_updated),
            ObjectKind::Comment => (&mut self.comments_created, &mut self.comments_updated),
            ObjectKind::Label => (&mut self.labels_created, &mut self.labels_updated),
            ObjectKind::Milestone => (&mut self.milestones_created, &mut self.milestones_updated),
            _ => return,
        };
        *if created {
            created_count
        } else {
            updated_count
        } += 1;
    }
}

/// Sweeps every sync once and drains its write queues, every request paced by `pacing`
/// and the time read from its clock.
pub async fn run_once(
    config: &Config,
    data: &DataDir,
    registry: &Registry,
    pacing: &Pacing,
) -> Result<Report, Error> {
    let mut run = Run::open(config, data, registry, pacing).await?;
    for key in config.syncs.keys() {
        if let Err(error) = run.sync(key).await {
            tracing::error!(sync = %key, "the sync failed: {error}");
            run.report.failures += 1;
        }
        run.record_pacing()?;
    }
    Ok(run.report)
}

fn config_keys(config: &Config) -> ConfigKeys {
    let mut keys = ConfigKeys {
        instances: config
            .instances
            .iter()
            .map(|(id, instance)| (id.clone(), instance.kind.clone()))
            .collect(),
        ..Default::default()
    };
    for (key, sync) in &config.syncs {
        let (instance, _, _) = config.instance_of(&sync.source.credential);
        keys.syncs
            .push((key.clone(), instance.to_string(), sync.source.namespace()));
        for (name, destination) in &sync.destinations {
            let (instance, _, _) = config.instance_of(&destination.credential);
            keys.destinations.push((
                DestinationId {
                    sync: key.clone(),
                    destination: name.clone(),
                },
                instance.to_string(),
                destination.namespace(),
            ));
        }
    }
    keys
}

/// What a command works with: the configuration, the state and the sync log of an open
/// data directory, Git, and the connectors.
pub(crate) struct Run<'a> {
    pub(crate) config: &'a Config,
    registry: &'a Registry,
    pacing: &'a Pacing,
    pub(crate) clock: &'a dyn Clock,
    pub(crate) git: Git,
    pub(crate) store: Sqlite,
    pub(crate) log: SyncLog,
    cache_root: PathBuf,
    http: reqwest::Client,
    pub(crate) report: Report,
}

impl<'a> Run<'a> {
    /// Checks Git, and opens the state, recording the configuration keys it knows, and the
    /// sync log. The runs of failures the state records are taken up.
    pub(crate) async fn open(
        config: &'a Config,
        data: &DataDir,
        registry: &'a Registry,
        pacing: &'a Pacing,
    ) -> Result<Run<'a>, Error> {
        let git = Git::new();
        git.check_version().await?;
        let mut store = Sqlite::open(&data.state_file())?;
        store.record_config_keys(&config_keys(config))?;
        pacing.backoff().restore(store.failure_starts()?);
        pacing.budgets().restore(store.budgets()?);
        // Opened, or created again if it was lost: losing it never stops sync (ST-30).
        let log = SyncLog::open(&data.log_file()).map_err(Error::Log)?;
        Ok(Run {
            config,
            registry,
            pacing,
            clock: pacing.clock(),
            git,
            store,
            log,
            cache_root: data.git_cache(config.git_cache_dir.as_deref()),
            http: transport::client(),
            report: Report::default(),
        })
    }
}

impl Run<'_> {
    /// Records when each origin's current run of failures started, so that a restart keeps
    /// it (ENG-13), and what each budget spent in its current windows, so that the next
    /// run shares them (ST-18).
    pub(crate) fn record_pacing(&mut self) -> Result<(), Error> {
        self.store
            .record_failure_starts(&self.pacing.backoff().starts())?;
        self.store.record_budgets(&self.pacing.budgets().save())?;
        Ok(())
    }

    /// An operation's result, settled: an unreadable response is `unavailable`, recorded in
    /// the instance's run of them, and backs the instance's origins off (ENG-88, ENG-13).
    fn settle<T>(
        &mut self,
        connected: &Connected,
        result: Result<T, Outcome>,
    ) -> Result<Result<T, Outcome>, Error> {
        if matches!(result, Err(Outcome::UnreadableResponse { .. })) {
            connected.unreadable();
        }
        settle(
            &mut self.store,
            &connected.instance,
            result,
            self.clock.now(),
        )
    }

    async fn sync(&mut self, key: &str) -> Result<(), Error> {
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

    pub(crate) fn cache(&self, repository: &Origin) -> PathBuf {
        self.cache_root
            .join(&repository.instance)
            .join(format!("{}.git", repository.key))
    }

    /// One `degraded` entry for an object whose own values the destination couldn't hold
    /// exactly, naming those fields (ENG-39).
    fn log_degraded(
        &mut self,
        origin: &Origin,
        destination: &Destination,
        copy: CopyOf,
        degraded: &[String],
    ) -> Result<(), Error> {
        if degraded.is_empty() {
            return Ok(());
        }
        // One entry per object, naming each of its fields the destination lost (ENG-39).
        let fields = degraded.join(", ");
        let entry = Entry {
            origin: Some(origin.clone()),
            copy: Some(copy),
            field: Some(fields.clone()),
            ..Entry::new(Kind::Degraded, self.clock.now())
        };
        self.log.append(&entry).map_err(Error::Log)?;
        tracing::warn!(
            object = %origin.key,
            kind = %origin.kind,
            destination = %destination.id.destination,
            fields,
            "degraded: the destination couldn't hold these values exactly"
        );
        Ok(())
    }
}

/// A copy's field mask (ENG-26): each field the engine writes whose source field the source
/// connector declares readable, so that a field it can't read is never cleared on a
/// destination.
fn mask(fields: &[(&str, &str)], readable: &std::collections::BTreeSet<String>) -> Vec<String> {
    fields
        .iter()
        .filter(|(_, source)| readable.contains(*source))
        .map(|(field, _)| field.to_string())
        .collect()
}

/// The cadence of collection listings past their first 100 items (ENG-10).
const COLLECTION_LISTING: &str = "collection_listing";

/// A time truncated to seconds, as fingerprints take it: a different precision is never a
/// change (ADR 0004).
fn second(at: Timestamp) -> Timestamp {
    Timestamp::from_second(at.as_second()).unwrap_or(at)
}

fn path_of(repository: &strait_sdk::model::Repository) -> RepositoryPath {
    RepositoryPath {
        owner: repository.owner.clone(),
        name: repository.name.clone(),
    }
}

async fn write_one(connected: &Connected, item: WriteItem) -> Result<Written, Outcome> {
    connected
        .connector
        .write(vec![item])
        .await
        .into_iter()
        .next()
        .unwrap_or(Err(Outcome::ProtocolError {
            detail: "a write answered no result".into(),
        }))
}

/// What the engine makes of a connector's result (ENG-88). A response the connector can't
/// read is logged by what it couldn't read, recorded in the instance's run of unreadable
/// responses, and becomes `unavailable`; a success ends that run.
fn settle<T>(
    store: &mut impl Store,
    instance: &str,
    result: Result<T, Outcome>,
    now: Timestamp,
) -> Result<Result<T, Outcome>, Error> {
    match result {
        Ok(value) => {
            store.clear_unreadable(instance)?;
            Ok(Ok(value))
        }
        Err(Outcome::UnreadableResponse { unreadable: what }) => {
            store.record_unreadable(instance, now)?;
            let since = store.unreadable_since(instance)?.unwrap_or(now);
            tracing::warn!(
                instance,
                %since,
                "a response the connector can't read, treated as unavailable: {what}"
            );
            Ok(Err(Outcome::Unavailable))
        }
        Err(outcome) => Ok(Err(outcome)),
    }
}

fn outcome_error(operation: ConnectorOperation, outcome: Outcome) -> Error {
    Error::Connector(ConnectorError { operation, outcome })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unreadable_response_is_unavailable_and_its_run_kept_until_a_success() {
        use strait_sdk::protocol::Unreadable;
        let dir = tempfile::tempdir().unwrap();
        let mut store = Sqlite::open(&dir.path().join("state.sqlite")).unwrap();
        let first = Timestamp::from_second(1_000).unwrap();
        let later = Timestamp::from_second(2_000).unwrap();
        let unreadable =
            || -> Result<(), Outcome> { Err(Outcome::from(Unreadable::Status { status: 418 })) };

        let settled = settle(&mut store, "home", unreadable(), first).unwrap();
        assert_eq!(settled, Err(Outcome::Unavailable));
        let settled = settle(&mut store, "home", unreadable(), later).unwrap();
        assert_eq!(settled, Err(Outcome::Unavailable));
        assert_eq!(store.unreadable_since("home").unwrap(), Some(first));

        // Another outcome passes through, and neither starts nor ends the run.
        let settled = settle::<()>(&mut store, "home", Err(Outcome::NotFound), later).unwrap();
        assert_eq!(settled, Err(Outcome::NotFound));
        assert_eq!(store.unreadable_since("home").unwrap(), Some(first));

        assert_eq!(settle(&mut store, "home", Ok(7), later).unwrap(), Ok(7));
        assert_eq!(store.unreadable_since("home").unwrap(), None);
    }
}
