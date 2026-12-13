// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `strait run --once`: probe every sync's namespaces, sweep each source namespace once,
//! drain each destination's write queue, and return (CLI-15).
//!
//! The first tracer's scope: no selection yet, so every repository a source namespace owns
//! is provisioned; repositories and their branches and tags only.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{
    Action, Known, Namespace, NamespaceKind, Outcome, Probe, ProbedNamespace, ReplicaObject,
    ReplicaRepository, ReplicaSettings, RepositoryPath, Side, Swept, WriteItem, Written,
};
use strait_sdk::{Connector, ConnectorContext};
use url::Url;

use crate::backoff::Failure;
use crate::budget::{Account, Ticket};
use crate::clock::Clock;
use crate::config::{Config, Protections};
use crate::git::{Git, GitAuth, MARKER_REF, Pushed, RefUpdate};
use crate::pacing::{Paced, Pacing};
use crate::registry::Registry;
use crate::store::{
    Authority, ConfigKeys, DestinationId, NamespaceOf, Refs, Replica, Sqlite, Store,
};
use crate::sync_log::{CopyOf, Entry, Kind, SyncLog};
use crate::transport::{self, Credential, Transport};
use crate::{DataDir, Error, marker};

/// Every repository's refs are listed at least this often, as a safety net for a ref change
/// the `pushedAt` trigger misses (GIT-6).
pub(crate) const LS_REMOTE_INTERVAL: SignedDuration = SignedDuration::from_hours(24);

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
    /// Refs whose drift on a replica was corrected, each logged in the sync log (GIT-13).
    pub corrections: usize,
    /// Kept tips pruned so that a replica stays within its destination's size limit
    /// (GIT-18).
    pub tips_pruned: usize,
    /// Repositories or syncs that failed, each logged.
    pub failures: usize,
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

/// A connector started for one credential, with the credential the engine keeps.
pub(crate) struct Connected {
    instance: String,
    /// The credential's key in the configuration.
    credential_key: String,
    connector: Arc<dyn Connector>,
    credential: Credential,
    /// The pacing of the credential's requests, Git's included.
    paced: Paced,
    /// Whether the connector's manifest names a `git` bucket, which Git over HTTPS draws on
    /// (GIT-7).
    git_bucket: bool,
}

/// The bucket Git over HTTPS draws on, where a connector's manifest names it (GIT-7, GH-7,
/// FJ-4).
const GIT_BUCKET: &str = "git";

/// A Git remote, ready for one Git command: its origin out of its backoff, and the command
/// counted on the `git` bucket, which it holds until dropped.
pub(crate) struct GitRemote {
    pub(crate) url: Url,
    pub(crate) auth: Option<GitAuth>,
    _ticket: Option<Ticket>,
}

impl Connected {
    /// A repository's Git remote on the connector's forge, and the `Authorization` git
    /// sends to it, if the remote is one of the instance's origins, once the command may
    /// go: Git draws on its own bucket, never on the API's (GIT-7).
    pub(crate) async fn git_remote(
        &self,
        repository: &RepositoryPath,
        side: Side,
    ) -> Result<GitRemote, Error> {
        let remote = self
            .connector
            .git_remote(repository, side)
            .map_err(|outcome| outcome_error("git_remote", &outcome))?;
        let url = Url::parse(&remote.url).map_err(|_| {
            let detail = "the remote isn't a URL".to_string();
            outcome_error("git_remote", &Outcome::ProtocolError { detail })
        })?;
        let auth = self
            .credential
            .authorization(&url, &remote.presentation)
            .and_then(|value| Some(GitAuth::new(&url, value.to_str().ok()?)));
        let origin = url.origin().ascii_serialization();
        let ticket = if self.git_bucket {
            Some(self.paced.ticket(&origin, GIT_BUCKET).await)
        } else {
            self.paced.ready(&origin).await;
            None
        };
        Ok(GitRemote {
            url,
            auth,
            _ticket: ticket,
        })
    }

    /// A response the connector couldn't read is `unavailable`: the instance's origins back
    /// off (ENG-88, ENG-13).
    fn unreadable(&self) {
        for origin in self.credential.origins.iter() {
            self.paced
                .fail(&origin.ascii_serialization(), Failure::Unavailable, None);
        }
    }
}

/// One destination of a sync.
pub(crate) struct Destination {
    pub(crate) id: DestinationId,
    namespace: Namespace,
    protections: Protections,
    /// How long overwritten and rewritten tips stay on its replicas, `None` for not at all
    /// (GIT-16, GIT-17).
    pub(crate) keep_overwritten: Option<SignedDuration>,
    pub(crate) keep_rewritten: Option<SignedDuration>,
    /// The largest repository it takes, as its probe read it (GIT-18).
    pub(crate) size_limit: Option<u64>,
    pub(crate) connected: Connected,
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

    /// The destination `name` of the sync `key`, connected and not probed.
    pub(crate) fn destination(&self, key: &str, name: &str) -> Result<Destination, Error> {
        let destination = &self.config.syncs[key].destinations[name];
        Ok(Destination {
            id: DestinationId {
                sync: key.to_string(),
                destination: name.to_string(),
            },
            namespace: destination.namespace(),
            protections: destination.protections.clone(),
            keep_overwritten: destination.keep_overwritten_tips.0,
            keep_rewritten: destination.keep_rewritten_tips.0,
            size_limit: None,
            connected: self.connect(&destination.credential)?,
        })
    }
}

impl Run<'_> {
    fn connect(&self, credential_key: &str) -> Result<Connected, Error> {
        let (instance_id, instance, credential) = self.config.instance_of(credential_key);
        let entry = self.registry.get(&instance.kind).ok_or_else(|| {
            Error::Config(format!(
                "instances.{instance_id}: no connector for the kind {:?}",
                instance.kind
            ))
        })?;
        let manifest = (entry.manifest)();
        let kind = manifest.credential_kind(&credential.kind).ok_or_else(|| {
            Error::Config(format!(
                "credentials.{credential_key}: a {} instance takes no {:?} credential",
                manifest.id, credential.kind
            ))
        })?;
        if let Some(bucket) = instance
            .budgets
            .keys()
            .find(|bucket| !manifest.buckets.contains(bucket))
        {
            return Err(Error::Config(format!(
                "instances.{instance_id}.budgets.{bucket}: a {} instance has no bucket {bucket:?}",
                manifest.id
            )));
        }
        let credential = Credential {
            origins: instance.origins().map_err(Error::Config)?,
            secret: credential.secret(credential_key)?,
        };
        let paced = self.pacing.paced(
            instance_id,
            credential_key,
            instance.budgets(&manifest.buckets),
            instance.backoff(),
        );
        let transport = Transport::new(
            self.http.clone(),
            credential.clone(),
            kind.presentation.clone(),
            &manifest.buckets,
            paced.clone(),
        );
        let connector = (entry.start)(ConnectorContext {
            instance: instance_id.to_string(),
            url: instance.url.clone(),
            transport: transport.service(),
        });
        Ok(Connected {
            instance: instance_id.to_string(),
            credential_key: credential_key.to_string(),
            connector,
            credential,
            paced,
            git_bucket: manifest.buckets.iter().any(|bucket| bucket == GIT_BUCKET),
        })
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

    /// Probes a namespace with its credential and applies the rules (GH-9, FJ-6): it must
    /// answer, be of the configured kind, and a personal namespace must be the credential's
    /// own account. Its kind, login and id are recorded at the first probe (ST-20).
    async fn probe(
        &mut self,
        connected: &Connected,
        named: &Named<'_>,
        of: NamespaceOf,
    ) -> Result<(ProbedNamespace, Option<u64>), Error> {
        let probed = connected.connector.probe(named.namespace).await;
        let probe = self
            .settle(connected, probed)?
            .map_err(|outcome| Error::Namespace(format!("{named} wasn't probed: {outcome}")))?;
        // Credentials of one account share its budgets (ENG-1). Every credential kind so
        // far is a user's token; an App installation will bind as an installation.
        self.pacing.budgets().bind(
            &connected.instance,
            &connected.credential_key,
            Account::User(probe.account.id),
        );
        let size_limit = probe.repository_size_limit;
        let probed = check_probe(named, &connected.credential_key, probe)?;
        self.store.record_namespace(&of, named.namespace, &probed)?;
        Ok((probed, size_limit))
    }

    async fn sync(&mut self, key: &str) -> Result<(), Error> {
        let sync = &self.config.syncs[key];

        // Every namespace of the sync is probed before anything is read or written: one
        // that doesn't answer, or is refused, fails the sync and changes nothing.
        let source = self.connect(&sync.source.credential)?;
        let namespace = sync.source.namespace();
        let source_path = format!("syncs.{key}.source");
        let named = Named {
            side: Side::Source,
            path: &source_path,
            namespace: &namespace,
        };
        let (probed, _) = self
            .probe(&source, &named, NamespaceOf::Source(key.to_string()))
            .await?;
        let mut destinations = Vec::new();
        for name in sync.destinations.keys() {
            let mut destination = self.destination(key, name)?;
            let path = format!("syncs.{key}.destinations.{name}");
            let destination_named = Named {
                side: Side::Destination,
                path: &path,
                namespace: &destination.namespace,
            };
            let (_, size_limit) = self
                .probe(
                    &destination.connected,
                    &destination_named,
                    NamespaceOf::Destination(destination.id.clone()),
                )
                .await?;
            destination.size_limit = size_limit;
            destinations.push(destination);
        }

        // Detect: the engine passes what it knows and keeps the cursor (ENG-16, ST-14).
        let scope = &namespace.login;
        let cursor = self
            .store
            .cursor(&source.instance, scope, ObjectKind::Repository)?;
        let detected = source
            .connector
            .detect(&namespace, cursor.as_ref(), &Known::default())
            .await;
        let detection = self
            .settle(&source, detected)?
            .map_err(|outcome| match outcome {
                // Never read as every repository vanished (ENG-91).
                Outcome::NotFound => {
                    Error::Namespace(format!("{named} no longer resolves; nothing was changed"))
                }
                outcome => outcome_error("detect", &outcome),
            })?;
        if detection.namespace_id != probed.id {
            return Err(Error::Namespace(format!(
                "{named} answered the sweep as another namespace than the probe's; nothing was \
                 changed"
            )));
        }
        self.report.repositories += detection.repositories.len();

        // Read the source's refs. The cursor advances only once every repository it covers
        // has its refs recorded (ENG-19).
        let now = self.clock.now();
        let mut all_recorded = true;
        for swept in &detection.repositories {
            let repository = &swept.repository;
            let name = format!("{}/{}", repository.owner, repository.name);
            self.store
                .record_repository(&repository.origin, &name, now)?;
            if let Err(error) = self.refresh_source(&source, swept, now).await {
                tracing::warn!(
                    repository = %swept.repository.origin.key,
                    "the source's refs weren't read: {error}"
                );
                self.report.failures += 1;
                all_recorded = false;
            }
        }
        if all_recorded {
            self.store.set_cursor(
                &source.instance,
                scope,
                ObjectKind::Repository,
                &detection.cursor,
            )?;
        }

        // Drain each destination's write queue, derived from the state (ENG-22).
        for destination in &destinations {
            for swept in &detection.repositories {
                if let Err(error) = self.drain(&source, destination, swept).await {
                    tracing::warn!(
                        repository = %swept.repository.origin.key,
                        sync = %destination.id.sync,
                        destination = %destination.id.destination,
                        "the replica wasn't brought up to date: {error}"
                    );
                    self.report.failures += 1;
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

    pub(crate) fn cache(&self, repository: &Origin) -> PathBuf {
        self.cache_root
            .join(&repository.instance)
            .join(format!("{}.git", repository.key))
    }

    /// Lists a repository's source refs when its `pushedAt` moved, when they were never
    /// read, when the cache is gone, or once a day, and fetches only when they differ from
    /// what the state holds (GIT-6).
    async fn refresh_source(
        &mut self,
        source: &Connected,
        swept: &Swept,
        now: Timestamp,
    ) -> Result<(), Error> {
        let repository = &swept.repository;
        let cache = self.cache(&repository.origin);
        let recorded = self.store.source_refs(&repository.origin)?;
        let cache_exists = cache.join("HEAD").exists();
        let due = match &recorded {
            None => true,
            Some(recorded) => {
                swept.refs_moved
                    || !cache_exists
                    || now.duration_since(recorded.checked_at) >= LS_REMOTE_INTERVAL
            }
        };
        if !due {
            return Ok(());
        }
        let remote = source
            .git_remote(&path_of(repository), Side::Source)
            .await?;
        let listed = self
            .git
            .ls_remote(&remote.url, remote.auth.as_ref())
            .await?;
        drop(remote);
        if cache_exists
            && recorded
                .as_ref()
                .is_some_and(|recorded| recorded.refs == listed)
        {
            self.store.mark_source_checked(&repository.origin, now)?;
            return Ok(());
        }
        if !cache_exists {
            if let Some(parent) = cache.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(Error::io(format!("creating {}", parent.display())))?;
            }
            self.git.init_bare(&cache, repository.object_format).await?;
        }
        let remote = source
            .git_remote(&path_of(repository), Side::Source)
            .await?;
        self.git
            .fetch(&cache, &remote.url, remote.auth.as_ref())
            .await?;
        drop(remote);
        let fetched = self.git.local_refs(&cache).await?;
        self.store
            .set_source_refs(&repository.origin, &fetched, now)?;
        Ok(())
    }

    /// Brings one repository's replica on one destination up to date: provisions it if it
    /// has none, finishes provisioning, then pushes the refs that differ.
    async fn drain(
        &mut self,
        source: &Connected,
        destination: &Destination,
        swept: &Swept,
    ) -> Result<(), Error> {
        let origin = &swept.repository.origin;
        if self.store.source_refs(origin)?.is_none() {
            // Nothing to replicate until the source's refs are read.
            return Ok(());
        }
        let replica = match self.store.replica(origin, &destination.id)? {
            Some(replica) => replica,
            None => match self.create(destination, swept).await? {
                Some(replica) => replica,
                None => return Ok(()),
            },
        };
        let interrupted = self.settle_intents(destination, origin, &replica).await?;
        if replica.authority == Authority::Provisioning {
            self.push_marker(destination, swept, &replica).await?;
            self.write_settings(source, destination, swept, &replica)
                .await?;
        }
        self.push_refs(destination, origin, &replica, &interrupted)
            .await?;
        self.expire_tips(destination, origin, &replica).await?;
        if replica.authority == Authority::Provisioning {
            self.store.set_authority(
                origin,
                &destination.id,
                Authority::Replicating,
                self.clock.now(),
            )?;
        }
        Ok(())
    }

    /// Creates the replica, private and empty, in the source's object format (FJ-14). With
    /// the default `private` ceiling, private is also its final visibility (ENG-60).
    async fn create(
        &mut self,
        destination: &Destination,
        swept: &Swept,
    ) -> Result<Option<Replica>, Error> {
        let repository = &swept.repository;
        let item = WriteItem {
            action: Action::Create,
            replica: None,
            object: ReplicaObject::Repository(ReplicaRepository {
                namespace: destination.namespace.clone(),
                name: repository.name.clone(),
                private: true,
                object_format: repository.object_format,
                default_branch: repository.default_branch.clone(),
            }),
        };
        let written = write_one(&destination.connected, item).await;
        let written = match self.settle(&destination.connected, written)? {
            Ok(written) => written,
            Err(Outcome::PathTaken) => {
                tracing::warn!(
                    repository = %repository.origin.key,
                    destination = %destination.id.destination,
                    "not provisioned: its path is taken on the destination"
                );
                self.report.not_provisioned += 1;
                return Ok(None);
            }
            Err(outcome) => return Err(outcome_error("write", &outcome)),
        };
        self.store.record_replica(
            &repository.origin,
            &destination.id,
            &destination.connected.instance,
            &written.key,
            self.clock.now(),
        )?;
        self.report.provisioned += 1;
        tracing::info!(
            repository = %repository.origin.key,
            replica = %written.key.key,
            destination = %destination.id.destination,
            "replica created"
        );
        Ok(Some(Replica {
            key: written.key,
            authority: Authority::Provisioning,
        }))
    }

    /// Pushes `refs/strait/replica` before the settings and any other ref (GIT-20).
    async fn push_marker(
        &mut self,
        destination: &Destination,
        swept: &Swept,
        replica: &Replica,
    ) -> Result<(), Error> {
        let origin = &swept.repository.origin;
        let cache = self.cache(origin);
        let commit = self
            .git
            .marker_commit(&cache, &marker::encode(origin), swept.repository.created_at)
            .await?;
        let pushed = self.store.pushed_refs(origin, &destination.id)?;
        if pushed.get(MARKER_REF) == Some(&commit) {
            return Ok(());
        }
        let update = RefUpdate {
            name: MARKER_REF.to_string(),
            new: Some(commit.clone()),
            lease: pushed.get(MARKER_REF).cloned(),
        };
        self.store
            .record_intents(origin, &destination.id, &[(MARKER_REF, Some(&commit))])?;
        let results = self.push(destination, &cache, replica, &[update]).await?;
        match &results[MARKER_REF] {
            Pushed::Done => {
                self.store
                    .record_push(origin, &destination.id, MARKER_REF, Some(&commit))?;
                Ok(())
            }
            Pushed::Stale => Err(Error::Git(
                "the replica holds another repository marker than this repository's".into(),
            )),
            Pushed::Refused(why) => {
                self.store
                    .clear_intent(origin, &destination.id, MARKER_REF)?;
                Err(Error::Git(format!(
                    "the repository marker was refused: {}",
                    summary(why)
                )))
            }
        }
    }

    /// Replica settings, computed from policy (ENG-67): every feature off, and the source's
    /// URL as signposting.
    async fn write_settings(
        &mut self,
        source: &Connected,
        destination: &Destination,
        swept: &Swept,
        replica: &Replica,
    ) -> Result<(), Error> {
        let Some(settings) = replica_settings(&destination.protections, || {
            source
                .connector
                .url_of(&swept.repository)
                .map_err(|outcome| outcome_error("url_of", &outcome))
        })?
        else {
            return Ok(());
        };
        let item = WriteItem {
            action: Action::Update,
            replica: Some(replica.key.clone()),
            object: ReplicaObject::ReplicaSettings(settings),
        };
        let written = write_one(&destination.connected, item).await;
        let written = self
            .settle(&destination.connected, written)?
            .map_err(|outcome| outcome_error("write", &outcome))?;
        self.log_degraded(&swept.repository.origin, destination, replica, &written)
    }

    /// One `degraded` entry for an object whose own values the destination couldn't hold
    /// exactly, naming those fields (ENG-39).
    fn log_degraded(
        &mut self,
        origin: &Origin,
        destination: &Destination,
        replica: &Replica,
        written: &Written,
    ) -> Result<(), Error> {
        if written.degraded.is_empty() {
            return Ok(());
        }
        // One entry per object, naming each of its fields the destination lost (ENG-39).
        let fields = written.degraded.join(", ");
        let entry = Entry {
            origin: Some(origin.clone()),
            copy: Some(copy_of(destination, replica)),
            field: Some(fields.clone()),
            ..Entry::new(Kind::Degraded, self.clock.now())
        };
        self.log.append(&entry).map_err(Error::Log)?;
        tracing::warn!(
            repository = %origin.key,
            destination = %destination.id.destination,
            fields,
            "degraded: the destination couldn't hold these values exactly"
        );
        Ok(())
    }

    /// Settles the pushes a crash interrupted, before anything else is pushed to the
    /// replica (GIT-12): a ref that holds its intended value is Strait's own write, recorded
    /// with no drift and no log entry; one that still holds the value last pushed never
    /// got the push. Any other value is drift a lease will find, after a crash: those refs
    /// are returned.
    async fn settle_intents(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        replica: &Replica,
    ) -> Result<BTreeSet<String>, Error> {
        let intents = self.store.intents(origin, &destination.id)?;
        let mut interrupted = BTreeSet::new();
        if intents.is_empty() {
            return Ok(interrupted);
        }
        let found = self.list_replica(destination, replica).await?;
        for (name, intent) in intents {
            let holds = found.get(&name);
            if holds == intent.intended.as_ref() {
                self.store.record_push(
                    origin,
                    &destination.id,
                    &name,
                    intent.intended.as_deref(),
                )?;
            } else if holds == intent.pushed.as_ref() {
                self.store.clear_intent(origin, &destination.id, &name)?;
            } else {
                interrupted.insert(name);
            }
        }
        Ok(interrupted)
    }

    /// Pushes every branch and tag whose source tip differs from what Strait last pushed,
    /// and deletes those the source deleted, each under its lease (GIT-9, GIT-11), after
    /// recording what each is about to hold (GIT-12). Only refs Strait tracks are touched
    /// (GIT-10). A ref whose lease fails is drift, corrected (GIT-13); so is one a crash
    /// left `interrupted` holding a value of someone else's.
    async fn push_refs(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        replica: &Replica,
        interrupted: &BTreeSet<String>,
    ) -> Result<(), Error> {
        let source = self
            .store
            .source_refs(origin)?
            .map(|recorded| recorded.refs)
            .unwrap_or_default();
        let pushed = self.store.pushed_refs(origin, &destination.id)?;
        let mut updates = queue(&source, &pushed);
        for name in interrupted {
            if !updates.iter().any(|update| update.name == *name) {
                updates.push(RefUpdate {
                    name: name.clone(),
                    new: source.get(name).cloned(),
                    lease: pushed.get(name).cloned(),
                });
            }
        }
        if updates.is_empty() {
            return Ok(());
        }
        let cache = self.cache(origin);
        self.prune_for_size(destination, replica, &cache, &source)
            .await?;
        let backups = self
            .rewritten_backups(destination, replica, &cache, &updates)
            .await?;
        let intents: Vec<(&str, Option<&str>)> = updates
            .iter()
            .map(|update| (update.name.as_str(), update.new.as_deref()))
            .collect();
        self.store
            .record_intents(origin, &destination.id, &intents)?;
        let all: Vec<RefUpdate> = backups.iter().chain(&updates).cloned().collect();
        let results = self.push(destination, &cache, replica, &all).await?;
        for backup in &backups {
            if results.get(&backup.name) != Some(&Pushed::Done) {
                tracing::warn!(
                    repository = %origin.key,
                    destination = %destination.id.destination,
                    r#ref = %backup.name,
                    "a rewritten tip wasn't kept on the replica"
                );
            }
        }
        let mut stale = Vec::new();
        for update in updates {
            match &results[&update.name] {
                Pushed::Done => {
                    self.store.record_push(
                        origin,
                        &destination.id,
                        &update.name,
                        update.new.as_deref(),
                    )?;
                    if update.new.is_some() {
                        self.report.refs_pushed += 1;
                    } else {
                        self.report.refs_deleted += 1;
                    }
                }
                Pushed::Stale => stale.push(update),
                Pushed::Refused(why) => {
                    self.store
                        .clear_intent(origin, &destination.id, &update.name)?;
                    // A ref name is the organization's, never a person's text (ADR 0016).
                    tracing::warn!(
                        repository = %origin.key,
                        destination = %destination.id.destination,
                        r#ref = %update.name,
                        "a ref push was refused by the destination: {}",
                        summary(why)
                    );
                    self.report.refs_refused += 1;
                }
            }
        }
        if !stale.is_empty() {
            self.correct(destination, origin, replica, &stale, interrupted)
                .await?;
        }
        Ok(())
    }

    /// Corrects drift on the refs whose lease failed (GIT-13). For each, the correction is
    /// logged first (ENG-86), marked "after a crash" when it follows an interrupted push;
    /// the destination's tip is kept under `refs/strait/overwritten/<ref>/<timestamp>`
    /// unless a kept tip of that ref already points at it; then the ref is force-updated to
    /// the source's tip under a lease naming the tip it overwrites.
    async fn correct(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        replica: &Replica,
        stale: &[RefUpdate],
        interrupted: &BTreeSet<String>,
    ) -> Result<(), Error> {
        let found = self.list_replica(destination, replica).await?;
        let cache = self.cache(origin);
        for update in stale {
            let holds = found.get(&update.name).cloned();
            if holds == update.new {
                // It got there by Strait's own push, which a crash kept from being recorded.
                self.store.record_push(
                    origin,
                    &destination.id,
                    &update.name,
                    update.new.as_deref(),
                )?;
                continue;
            }
            let entry = Entry {
                origin: Some(origin.clone()),
                copy: Some(copy_of(destination, replica)),
                r#ref: Some(update.name.clone()),
                before: holds.clone(),
                after: update.new.clone(),
                after_crash: interrupted.contains(&update.name),
                ..Entry::new(Kind::Correction, self.clock.now())
            };
            self.log.append(&entry).map_err(Error::Log)?;
            if let Some(tip) = &holds {
                self.keep_overwritten(destination, replica, &cache, &found, &update.name, tip)
                    .await?;
            }
            let restore = RefUpdate {
                name: update.name.clone(),
                new: update.new.clone(),
                lease: holds,
            };
            let results = self
                .push(destination, &cache, replica, std::slice::from_ref(&restore))
                .await?;
            match &results[&restore.name] {
                Pushed::Done => {
                    self.store.record_push(
                        origin,
                        &destination.id,
                        &restore.name,
                        restore.new.as_deref(),
                    )?;
                    self.report.corrections += 1;
                    tracing::warn!(
                        repository = %origin.key,
                        destination = %destination.id.destination,
                        r#ref = %restore.name,
                        "drift on the replica: the ref was moved by someone else, and restored"
                    );
                }
                Pushed::Stale => {
                    // Moved again meanwhile: a lease that fails is never sent, so nothing
                    // was written, and no crash. The next run finds the drift by its lease.
                    self.store
                        .clear_intent(origin, &destination.id, &restore.name)?;
                    tracing::warn!(
                        repository = %origin.key,
                        destination = %destination.id.destination,
                        r#ref = %restore.name,
                        "drift on the replica: the ref moved again while being restored"
                    );
                    self.report.failures += 1;
                }
                Pushed::Refused(why) => {
                    self.store
                        .clear_intent(origin, &destination.id, &restore.name)?;
                    tracing::warn!(
                        repository = %origin.key,
                        destination = %destination.id.destination,
                        r#ref = %restore.name,
                        "drift on the replica wasn't corrected: the destination refused the \
                         restore: {}",
                        summary(why)
                    );
                    self.report.refs_refused += 1;
                }
            }
        }
        Ok(())
    }

    /// Every ref the replica holds, Strait's own included.
    pub(crate) async fn list_replica(
        &self,
        destination: &Destination,
        replica: &Replica,
    ) -> Result<Refs, Error> {
        let remote = destination
            .connected
            .git_remote(&replica.key.path, Side::Destination)
            .await?;
        self.git
            .ls_remote_all(&remote.url, remote.auth.as_ref())
            .await
    }

    pub(crate) async fn push(
        &self,
        destination: &Destination,
        cache: &Path,
        replica: &Replica,
        updates: &[RefUpdate],
    ) -> Result<std::collections::BTreeMap<String, Pushed>, Error> {
        let remote = destination
            .connected
            .git_remote(&replica.key.path, Side::Destination)
            .await?;
        self.git
            .push(cache, &remote.url, remote.auth.as_ref(), updates)
            .await
    }
}

/// A branch or a tag: a ref Strait replicates from the source (GIT-10).
pub(crate) fn tracked(name: &str) -> bool {
    name.starts_with("refs/heads/") || name.starts_with("refs/tags/")
}

/// A replica, as a sync-log entry names its copy.
pub(crate) fn copy_of(destination: &Destination, replica: &Replica) -> CopyOf {
    CopyOf {
        sync: destination.id.sync.clone(),
        destination: destination.id.destination.clone(),
        key: replica.key.key.clone(),
    }
}

/// A namespace of a sync, by the configuration key that names it.
struct Named<'a> {
    side: Side,
    /// `syncs.<key>.source` or `syncs.<key>.destinations.<key>`.
    path: &'a str,
    namespace: &'a Namespace,
}

/// The namespace as a process log may name it: by its configuration key, and by its login
/// only for an organization. A user's login identifies a person, and a log line never
/// carries one (ADR 0016).
impl std::fmt::Display for Named<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.namespace.kind {
            NamespaceKind::Organization => {
                write!(f, "{} (org {:?})", self.path, self.namespace.login)
            }
            NamespaceKind::User => write!(f, "{} (user)", self.path),
        }
    }
}

/// What a probe's answer allows (GH-9, FJ-6, CLI-11): a namespace that answers to the
/// configured login, of the configured kind; and for a personal namespace, a credential
/// whose account is that namespace, since a personal source is read only with its own
/// user's credential and a personal destination written only with its owner's, a site
/// administrator's refused too (ADR 0017). An account is named by its id, never its login.
fn check_probe(
    named: &Named<'_>,
    credential: &str,
    probe: Probe,
) -> Result<ProbedNamespace, Error> {
    let kind = named.namespace.kind;
    let Some(namespace) = probe.namespace else {
        return Err(Error::Namespace(format!(
            "{named} doesn't resolve; nothing was changed"
        )));
    };
    if namespace.kind != kind {
        return Err(Error::Namespace(format!(
            "{}: {} names {}, not {}: name it with {}",
            named.path,
            kind.config_key(),
            with_article(namespace.kind),
            with_article(kind),
            namespace.kind.config_key(),
        )));
    }
    if kind == NamespaceKind::User && probe.account.id != namespace.id {
        let rule = match named.side {
            Side::Source => "is read only with that user's own credential",
            Side::Destination => "is written only with its owner's own credential",
        };
        return Err(Error::Namespace(format!(
            "{named} {rule}, and credentials.{credential} is another account (id {})",
            probe.account.id
        )));
    }
    Ok(namespace)
}

fn with_article(kind: NamespaceKind) -> &'static str {
    match kind {
        NamespaceKind::Organization => "an organization",
        NamespaceKind::User => "a user",
    }
}

/// The replica settings a destination's protections call for, or none when every one is
/// switched off (ENG-67).
fn replica_settings(
    protections: &Protections,
    signpost: impl FnOnce() -> Result<url::Url, Error>,
) -> Result<Option<ReplicaSettings>, Error> {
    if !protections.features_off && !protections.signposting {
        return Ok(None);
    }
    Ok(Some(ReplicaSettings {
        features_off: protections.features_off,
        signpost: if protections.signposting {
            Some(signpost()?.to_string())
        } else {
            None
        },
    }))
}

/// The refs to push to bring a replica from `pushed` to `source`, derived and never stored
/// (ENG-22): changed or new branches and tags, and those the source deleted. Strait's own
/// refs, such as the marker, are never in it.
fn queue(source: &Refs, pushed: &Refs) -> Vec<RefUpdate> {
    let changed = source
        .iter()
        .filter(|(name, tip)| tracked(name) && pushed.get(*name) != Some(*tip))
        .map(|(name, tip)| RefUpdate {
            name: name.clone(),
            new: Some(tip.clone()),
            lease: pushed.get(name).cloned(),
        });
    let deleted = pushed
        .iter()
        .filter(|(name, _)| tracked(name) && !source.contains_key(*name))
        .map(|(name, value)| RefUpdate {
            name: name.clone(),
            new: None,
            lease: Some(value.clone()),
        });
    changed.chain(deleted).collect()
}

/// Git's bracketed summary of a refusal, without the destination's own words.
fn summary(why: &str) -> &str {
    why.split(" (").next().unwrap_or(why)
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

fn outcome_error(operation: &str, outcome: &Outcome) -> Error {
    Error::Connector(format!("{operation}: {outcome}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refs(pairs: &[(&str, &str)]) -> Refs {
        pairs
            .iter()
            .map(|(name, id)| (name.to_string(), id.to_string()))
            .collect()
    }

    #[test]
    fn the_queue_holds_what_differs_under_the_last_pushed_value() {
        let source = refs(&[
            ("refs/heads/main", "b"),
            ("refs/heads/same", "s"),
            ("refs/heads/new", "n"),
            ("refs/tags/v1", "t"),
        ]);
        let pushed = refs(&[
            ("refs/heads/main", "a"),
            ("refs/heads/same", "s"),
            ("refs/heads/gone", "g"),
            ("refs/tags/v1", "t"),
            ("refs/strait/replica", "m"),
        ]);
        let queue = queue(&source, &pushed);
        assert_eq!(
            queue,
            [
                RefUpdate {
                    name: "refs/heads/main".into(),
                    new: Some("b".into()),
                    lease: Some("a".into()),
                },
                RefUpdate {
                    name: "refs/heads/new".into(),
                    new: Some("n".into()),
                    lease: None,
                },
                RefUpdate {
                    name: "refs/heads/gone".into(),
                    new: None,
                    lease: Some("g".into()),
                },
            ]
        );
    }

    #[test]
    fn replica_settings_follow_the_destinations_protections() {
        let source = || Ok(url::Url::parse("https://github.com/acme/widgets").unwrap());
        let on = Protections::default();
        assert_eq!(
            replica_settings(&on, source).unwrap(),
            Some(ReplicaSettings {
                features_off: true,
                signpost: Some(source().unwrap().to_string()),
            })
        );
        let no_signpost = Protections {
            signposting: false,
            ..Protections::default()
        };
        assert_eq!(
            replica_settings(&no_signpost, || panic!("no signpost asked for")).unwrap(),
            Some(ReplicaSettings {
                features_off: true,
                signpost: None,
            })
        );
        let off = Protections {
            signposting: false,
            features_off: false,
        };
        assert_eq!(replica_settings(&off, source).unwrap(), None);
    }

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

    fn probe(account: u64, namespace: Option<(NamespaceKind, u64)>) -> Probe {
        Probe {
            account: strait_sdk::protocol::Account {
                id: account,
                login: format!("account-{account}"),
            },
            namespace: namespace.map(|(kind, id)| ProbedNamespace {
                kind,
                login: "ada".into(),
                id,
                node_id: None,
            }),
            repository_size_limit: None,
        }
    }

    fn configured(kind: NamespaceKind) -> Namespace {
        Namespace {
            kind,
            login: "ada".into(),
        }
    }

    fn named<'a>(side: Side, namespace: &'a Namespace) -> Named<'a> {
        let path = match side {
            Side::Source => "syncs.main.source",
            Side::Destination => "syncs.main.destinations.home",
        };
        Named {
            side,
            path,
            namespace,
        }
    }

    #[test]
    fn a_personal_namespace_is_reached_only_with_its_own_account() {
        use NamespaceKind::User;
        let ada = configured(User);
        for side in [Side::Source, Side::Destination] {
            let own = check_probe(&named(side, &ada), "c", probe(7, Some((User, 7))));
            assert_eq!(own.unwrap().id, 7);

            // Another account, a site administrator's included, is refused.
            let error = check_probe(&named(side, &ada), "c", probe(1, Some((User, 7))))
                .unwrap_err()
                .to_string();
            let expected = match side {
                Side::Source => {
                    "syncs.main.source (user) is read only with that user's own credential, \
                     and credentials.c is another account (id 1)"
                }
                Side::Destination => {
                    "syncs.main.destinations.home (user) is written only with its owner's own \
                     credential, and credentials.c is another account (id 1)"
                }
            };
            assert_eq!(error, expected);
            assert!(
                !error.contains("ada") && !error.contains("account-1"),
                "no login"
            );
        }
    }

    #[test]
    fn an_organization_is_reached_with_any_account_that_can() {
        use NamespaceKind::Organization;
        let acme = configured(Organization);
        let probed = check_probe(
            &named(Side::Source, &acme),
            "c",
            probe(1, Some((Organization, 7))),
        );
        assert_eq!(probed.unwrap().kind, Organization);
    }

    #[test]
    fn a_namespace_of_the_other_kind_is_refused() {
        use NamespaceKind::{Organization, User};
        let error = check_probe(
            &named(Side::Source, &configured(Organization)),
            "c",
            probe(7, Some((User, 7))),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            "syncs.main.source: org names a user, not an organization: name it with user"
        );
        let error = check_probe(
            &named(Side::Destination, &configured(User)),
            "c",
            probe(7, Some((Organization, 7))),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            "syncs.main.destinations.home: user names an organization, not a user: name it \
             with org"
        );
    }

    #[test]
    fn a_namespace_that_doesnt_resolve_is_named_by_its_key_and_an_organization_by_its_name() {
        let error = check_probe(
            &named(Side::Destination, &configured(NamespaceKind::User)),
            "c",
            probe(7, None),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            "syncs.main.destinations.home (user) doesn't resolve; nothing was changed"
        );
        let error = check_probe(
            &named(Side::Source, &configured(NamespaceKind::Organization)),
            "c",
            probe(7, None),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            "syncs.main.source (org \"ada\") doesn't resolve; nothing was changed"
        );
    }

    #[test]
    fn nothing_differs_nothing_is_queued() {
        let both = refs(&[("refs/heads/main", "a"), ("refs/tags/v1", "t")]);
        assert!(queue(&both, &both).is_empty());
    }

    #[test]
    fn a_refusal_summary_drops_the_destinations_words() {
        assert_eq!(
            summary("[remote rejected] (hook declined: secret text)"),
            "[remote rejected]"
        );
        assert_eq!(summary("[rejected] (stale info)"), "[rejected]");
    }
}
