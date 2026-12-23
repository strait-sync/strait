// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Replication: what a sync does each cycle, for the daemon and `strait run --once` alike
//! (CLI-15).
//!
//! A sync's cycle runs in phases, in `pass`: probe its namespaces and sweep the source, then
//! work the source backlog of `backlog` in priority order, both in `sweep`, then drain, in
//! `drain`, each destination by a queue of its own, `queues`. Each object kind has its own
//! module with a read phase, which records what the source changed, and a drain phase,
//! which brings one repository's replica on one destination up to date: `repositories`
//! (the replica itself, its path, its fields, its settings and its refs), `labels`,
//! `milestones`, `issues` and `comments`, whose read is their issues' and whose copies are
//! written through `copies`, which sets a refused one aside through `rejections`. What a
//! drain writes to one replica goes as a batch, `batch`.

mod backlog;
mod batch;
pub(crate) mod capabilities;
mod comments;
mod connect;
mod copies;
mod drain;
mod drift;
mod issues;
mod labels;
mod milestones;
mod namespaces;
mod pass;
mod queues;
mod rejections;
mod report;
pub(crate) mod repositories;
mod rereads;
mod sweep;

pub(crate) use backlog::{Pending, Until};
pub(crate) use connect::{Connected, Destination};
pub(crate) use queues::Queues;
pub use report::Report;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;

use jiff::Timestamp;
use strait_sdk::model::Origin;
use strait_sdk::protocol::{Outcome, RepositoryPath, WriteItem, Written};

use crate::config::Config;
use crate::git::Git;
use crate::pacing::Pacing;
use crate::pacing::clock::Clock;
use crate::pacing::patience::Patience;
use crate::pacing::transport;
use crate::registry::Registry;
use crate::schedule::Ledger;
use crate::stop::Stop;
use crate::store::{
    ConfigKeys, ConfigStore, DestinationId, PacingStore, RepositoryStore, Sqlite, Store,
};
use crate::sync_log::{CopyOf, Entry, Kind, SyncLog};
use crate::{ConnectorError, ConnectorOperation, DataDir, Error};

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
    /// What passes cost against their estimates, for as long as the process runs.
    pub(crate) ledger: Ledger,
    /// Asked to stop: the work ends at the next point between two writes.
    pub(crate) stop: Stop,
    /// The time this run has, when it is one destination's queue beside others: past it, or
    /// once a request would wait past it, its work ends between two writes too (ENG-23).
    patience: Option<Patience>,
    /// Whose turn it is to download LFS objects, one queue at a time: each download is
    /// planned against what is left of the month's allowance (GIT-22).
    lfs_turn: Rc<tokio::sync::Mutex<()>>,
    /// The batch of the replica a drain is writing to (ENG-25).
    batch: Option<batch::Batch>,
    /// The id each sync's source namespace had at this cycle's probe, which its LFS
    /// allowance is counted by (ADR 0017, GIT-22).
    pub(crate) source_ids: BTreeMap<String, u64>,
    /// What each destination's container probes last ran on, in this process: they run
    /// again when it changes, daily, and at start, when there is none (ENG-36).
    pub(crate) container_probes: BTreeMap<DestinationId, capabilities::Round>,
    state_file: PathBuf,
    log_file: PathBuf,
}

impl<'a> Run<'a> {
    /// Checks Git, and `git-lfs` when a destination takes LFS objects, and opens the state,
    /// recording the configuration keys it knows and stopping the replicas of a removed
    /// destination, and the sync log. The runs of failures the state records are taken up.
    pub(crate) async fn open(
        config: &'a Config,
        data: &DataDir,
        registry: &'a Registry,
        pacing: &'a Pacing,
    ) -> Result<Run<'a>, Error> {
        let git = Git::new();
        git.check_version().await?;
        let mut store = Sqlite::open(&data.state_file())?;
        let keys = config_keys(config);
        let configured: Vec<DestinationId> = keys
            .destinations
            .iter()
            .map(|(id, ..)| id.clone())
            .collect();
        // `git-lfs` is needed where a destination takes LFS objects, and where a replica
        // created when its destination did still takes them (GIT-24).
        let mut lfs = config.syncs.values().any(|sync| {
            sync.destinations
                .values()
                .any(|destination| destination.lfs)
        });
        for destination in &configured {
            lfs = lfs || store.takes_lfs(destination)?;
        }
        if lfs {
            git.check_lfs().await?;
        }
        store.record_config_keys(&keys)?;
        // A destination or a sync removed from the file stops its replicas (ENG-59).
        let stopped = store.stop_removed(&configured, pacing.clock().now())?;
        if stopped > 0 {
            tracing::info!(
                replicas = stopped,
                "stopped: their destination or sync was removed from the configuration"
            );
        }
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
            ledger: Ledger::default(),
            stop: Stop::default(),
            patience: None,
            lfs_turn: Rc::default(),
            batch: None,
            source_ids: BTreeMap::new(),
            container_probes: BTreeMap::new(),
            state_file: data.state_file(),
            log_file: data.log_file(),
        })
    }
}

impl Run<'_> {
    /// Whether the work ends now, between two writes: the daemon was asked to stop, or this
    /// run's time is up. What is left stays queued in the state.
    fn stopping(&self) -> bool {
        let over = |patience: &Patience| patience.is_over(self.clock.now());
        self.stop.is_stopped() || self.patience.as_ref().is_some_and(over)
    }

    /// Counts a failure; not once this run's time ran out, when what fails is what wasn't
    /// sent, which waits for a later cycle (ENG-23).
    fn failure(&mut self) {
        if !self.waits() {
            self.report.failures += 1;
        }
    }

    /// Whether a request of this run wasn't sent, having longer to wait than the run has.
    fn waits(&self) -> bool {
        self.patience.as_ref().is_some_and(Patience::is_spent)
    }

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

    /// Logs the text fields of a copy the destination ran a command in, once for the object
    /// (NEU-21): what escapes them failed, which a person must know of. The run failed.
    fn log_failed_escapes(
        &mut self,
        origin: &Origin,
        destination: &Destination,
        copy: CopyOf,
        fields: &[String],
    ) -> Result<(), Error> {
        if fields.is_empty() {
            return Ok(());
        }
        let fields = fields.join(", ");
        let entry = Entry {
            origin: Some(origin.clone()),
            copy: Some(copy),
            field: Some(fields.clone()),
            ..Entry::new(Kind::FailedEscape, self.clock.now())
        };
        self.log.append(&entry).map_err(Error::Log)?;
        tracing::error!(
            object = %origin.key,
            kind = %origin.kind,
            destination = %destination.id.destination,
            fields,
            "failed escape: the destination ran a line of the copy's text as a command, and \
             stripped it"
        );
        // Of a write that was sent, whatever time this run has left.
        self.report.failures += 1;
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
