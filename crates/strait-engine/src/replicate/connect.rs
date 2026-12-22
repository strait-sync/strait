// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The connectors a run starts, one per credential, with the pacing of their requests, and
//! the destinations of a sync.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use jiff::SignedDuration;
use strait_sdk::model::{ObjectFormat, ObjectKind, Visibility};
use strait_sdk::protocol::{Namespace, Outcome, RepositoryPath, Side};
use strait_sdk::{Connector, ConnectorContext};
use url::Url;

use super::rejections::copy_on;
use super::repositories::Standing;
use super::{Run, outcome_error};
use crate::config::{Protections, Selection, origins_error};
use crate::git::GitAuth;
use crate::pacing::Paced;
use crate::pacing::backoff::Failure;
use crate::pacing::budget::Ticket;
use crate::pacing::transport::{Credential, Transport};
use crate::store::DestinationId;
use crate::sync_log::CopyOf;
use crate::{ConfigError, ConfigRule, ConnectorOperation, Error};

/// A connector started for one credential, with the credential the engine keeps.
pub(crate) struct Connected {
    pub(super) instance: String,
    /// The credential's key in the configuration.
    pub(super) credential_key: String,
    pub(super) connector: Arc<dyn Connector>,
    pub(super) credential: Credential,
    /// The pacing of the credential's requests, Git's included.
    pub(super) paced: Paced,
    /// Whether the connector's manifest names a `git` bucket, which Git over HTTPS draws on
    /// (GIT-7).
    pub(super) git_bucket: bool,
}

/// The bucket Git over HTTPS draws on, where a connector's manifest names it (GIT-7, GH-7,
/// FJ-4).
pub(super) const GIT_BUCKET: &str = "git";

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
            .map_err(|outcome| outcome_error(ConnectorOperation::GitRemote, outcome))?;
        let url = Url::parse(&remote.url).map_err(|_| {
            let detail = "the remote isn't a URL".to_string();
            outcome_error(
                ConnectorOperation::GitRemote,
                Outcome::ProtocolError { detail },
            )
        })?;
        let auth = self
            .credential
            .presented(&url, &remote.presentation)
            .filter(|(name, _)| name == http::header::AUTHORIZATION)
            .and_then(|(_, value)| Some(GitAuth::new(&url, value.to_str().ok()?)));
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
    pub(super) fn unreadable(&self) {
        for origin in self.credential.origins.iter() {
            self.paced
                .fail(&origin.ascii_serialization(), Failure::Unavailable, None);
        }
    }
}

/// One destination of a sync.
pub(crate) struct Destination {
    pub(crate) id: DestinationId,
    pub(super) namespace: Namespace,
    pub(super) protections: Protections,
    /// Whether Strait's account owns the namespace, as its probe read it: its personal
    /// namespace, or an organization it is an Owner of. It can't lose access to a
    /// repository there, so a replica that answers `not_found` is deleted (ENG-32).
    pub(crate) namespace_owner: bool,
    /// How long overwritten and rewritten tips stay on its replicas, `None` for not at all
    /// (GIT-16, GIT-17).
    pub(crate) keep_overwritten: Option<SignedDuration>,
    pub(crate) keep_rewritten: Option<SignedDuration>,
    /// The largest repository it takes, as its probe read it (GIT-18, GIT-26).
    pub(crate) size_limit: Option<u64>,
    /// The largest push it takes, as its probe read it (GIT-27).
    pub(crate) push_limit: Option<u64>,
    /// The object formats it creates repositories in, as its probe read them: SHA-1 only
    /// when it names none (GIT-25).
    pub(crate) object_formats: Vec<ObjectFormat>,
    /// The longest title it takes, in characters, as its probe read it (FJ-21).
    pub(crate) title_limit: Option<u64>,
    /// The fields of each kind it holds degraded whatever their value, as its probe
    /// declared them, each recorded once per capability scope (ADR 0014).
    pub(crate) degraded: BTreeSet<(ObjectKind, String)>,
    /// The repositories it selects (ENG-58), and whether a new one joins unasked.
    pub(crate) selection: Selection,
    pub(crate) auto_join: bool,
    /// The loosest visibility its replicas take (ENG-60).
    pub(crate) ceiling: Visibility,
    /// Whether a replica is created private and widened last (GIT-30).
    pub(crate) create_private: bool,
    /// The visibilities a replica can take there, narrowest first, as its probe read them
    /// (ENG-60).
    pub(crate) visibilities: Vec<Visibility>,
    /// Where each repository of this cycle's sweep stands with it, by its key.
    pub(crate) standings: BTreeMap<String, Standing>,
    /// The paths its configuration names, by repository (ENG-66).
    pub(crate) paths: BTreeMap<String, String>,
    /// Whether a replica is archived as it goes `orphaned` (ENG-63).
    pub(crate) archive_orphaned: bool,
    /// Whether a replica created now takes LFS objects (GIT-24).
    pub(crate) lfs: bool,
    /// Whether its instance runs an LFS server, as its probe read it: unknown, it is taken
    /// to (GIT-24).
    pub(crate) lfs_server: Option<bool>,
    /// Whether a create was refused this sweep because its namespace is full: no other is
    /// tried before the next sweep, which checks again (FJ-42).
    pub(crate) full: AtomicBool,
    /// Its namespace's id, as its probe read it: the scope of the capabilities that vary
    /// per namespace (ADR 0014).
    pub(crate) namespace_id: Option<u64>,
    /// The hash of its section of the configuration, a change of which retries what it
    /// refused (ENG-78).
    pub(crate) section_hash: String,
    pub(crate) connected: Connected,
}

impl Destination {
    /// The path the configuration names for a source repository, which wins (ENG-66).
    pub(crate) fn path_for(&self, repository: &strait_sdk::model::Repository) -> Option<&str> {
        let full_name = format!("{}/{}", repository.owner, repository.name);
        crate::config::path_for(&self.paths, &repository.origin.key, &full_name)
    }

    /// The copy with destination key `key` on this destination, as a sync-log entry names it.
    pub(crate) fn copy_of(&self, key: &str) -> CopyOf {
        copy_on(&self.id, Some(key.to_string()))
    }
}

impl Run<'_> {
    /// The destination `name` of the sync `key`, connected and not probed.
    pub(crate) fn destination(&self, key: &str, name: &str) -> Result<Destination, Error> {
        let destination = &self.config.syncs[key].destinations[name];
        let codeberg = self
            .config
            .instance_of(&destination.credential)
            .1
            .is_codeberg();
        Ok(Destination {
            id: DestinationId {
                sync: key.to_string(),
                destination: name.to_string(),
            },
            namespace: destination.namespace(),
            protections: destination.protections.clone(),
            keep_overwritten: destination.keep_overwritten_tips.0,
            keep_rewritten: destination.keep_rewritten_tips.0,
            namespace_owner: false,
            size_limit: None,
            push_limit: None,
            object_formats: Vec::new(),
            title_limit: None,
            degraded: BTreeSet::new(),
            selection: destination.selection(codeberg),
            auto_join: destination.auto_join,
            ceiling: destination.ceiling(),
            create_private: destination.create_private(codeberg),
            visibilities: Vec::new(),
            standings: BTreeMap::new(),
            paths: destination.paths.clone(),
            archive_orphaned: destination.archive_orphaned,
            lfs: destination.lfs,
            lfs_server: None,
            full: AtomicBool::new(false),
            namespace_id: None,
            section_hash: strait_sdk::fingerprint::of(destination),
            connected: self.connect(&destination.credential)?,
        })
    }

    pub(super) fn connect(&self, credential_key: &str) -> Result<Connected, Error> {
        let (instance_id, instance, credential) = self.config.instance_of(credential_key);
        let entry = self.registry.get(&instance.kind).ok_or_else(|| {
            Error::Config(ConfigError::key(
                format!("instances.{instance_id}"),
                ConfigRule::NoConnector(instance.kind.clone()),
            ))
        })?;
        let manifest = (entry.manifest)();
        let kind = manifest.credential_kind(&credential.kind).ok_or_else(|| {
            Error::Config(ConfigError::key(
                format!("credentials.{credential_key}"),
                ConfigRule::CredentialKind {
                    connector: manifest.id.clone(),
                    kind: credential.kind.clone(),
                },
            ))
        })?;
        if let Some(bucket) = instance
            .budgets
            .keys()
            .find(|bucket| !manifest.buckets.contains(bucket))
        {
            return Err(Error::Config(ConfigError::key(
                format!("instances.{instance_id}.budgets.{bucket}"),
                ConfigRule::NoBucket {
                    connector: manifest.id.clone(),
                    bucket: bucket.clone(),
                },
            )));
        }
        let credential = Credential {
            origins: instance
                .origins()
                .map_err(|error| origins_error(instance_id, error))?,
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
}
