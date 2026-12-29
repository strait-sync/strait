// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The connectors a run starts, one per credential, with the pacing of their requests, and
//! the destinations of a sync.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use jiff::{SignedDuration, Timestamp};
use strait_sdk::model::{ObjectFormat, ObjectKind, Visibility};
use strait_sdk::protocol::{
    Account, AttachmentLimits, Compose, ComposeText, Composed, DeclaredTechnique, Handshake,
    Namespace, ObjectPath, Outcome, Presentation, RepositoryPath, Side, TextLimit,
};
use strait_sdk::transport::{HttpService, TransportError};
use strait_sdk::{Connector, ConnectorContext};
use url::Url;

use super::namespaces::Declared;
use super::rejections::copy_on;
use super::repositories::{Standing, Takes};
use super::{Run, outcome_error};
use crate::config::{self, Config, Instance, Protections, Selection, origins_error};
use crate::git::GitAuth;
use crate::pacing::backoff::Failure;
use crate::pacing::budget::Ticket;
use crate::pacing::exchange::{self, ExchangeSpec, NoToken};
use crate::pacing::patience::Patience;
use crate::pacing::transport::{self, Credential, Token, Transport};
use crate::pacing::{Paced, Pacing};
use crate::registry::Registry;
use crate::store::DestinationId;
use crate::sync_log::CopyOf;
use crate::{ConfigError, ConfigRule, ConfiguredNamespace, ConnectorOperation, Error};

/// A connector started for one credential, with the credential the engine keeps.
pub(crate) struct Connected {
    pub(super) instance: String,
    /// The credential's key in the configuration.
    pub(super) credential_key: String,
    pub(super) connector: Arc<dyn Connector>,
    /// The connector's transport, which the engine moves the bytes of assets through itself
    /// (PROTO-24).
    pub(super) transport: Transport,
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
    pub(crate) fn connector(&self) -> Arc<dyn Connector> {
        self.connector.clone()
    }

    pub(crate) fn transport(&self) -> &Transport {
        &self.transport
    }

    /// Where the forge shows an object, and the forge's name, as its copies' headers give them
    /// (ENG-47).
    pub(crate) async fn page_of(&self, object: &ObjectPath) -> Result<(String, Url), Error> {
        let url = self
            .connector
            .url_of(object)
            .await
            .map_err(|outcome| outcome_error(ConnectorOperation::UrlOf, outcome))?;
        let manifest = self.connector.manifest();
        Ok((manifest.name.unwrap_or(manifest.id), url))
    }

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
            .await
            .map_err(|outcome| outcome_error(ConnectorOperation::GitRemote, outcome))?;
        let url = Url::parse(&remote.url).map_err(|_| {
            let detail = "the remote isn't a URL".to_string();
            outcome_error(
                ConnectorOperation::GitRemote,
                Outcome::ProtocolError { detail },
            )
        })?;
        let origin = url.origin().ascii_serialization();
        let ticket = if self.git_bucket {
            self.paced.ticket(&origin, GIT_BUCKET).await.map(Some)
        } else {
            self.paced.ready(&origin).await.map(|()| None)
        };
        let ticket = ticket.map_err(|held| {
            let held = Outcome::from(TransportError::from(held));
            outcome_error(ConnectorOperation::GitRemote, held)
        })?;
        // After the wait, which may be longer than an App's token lasts.
        let presented = self.transport.presented(&url, &remote.presentation).await;
        let auth = presented
            .map_err(|no| {
                self.no_token(no, |outcome| {
                    outcome_error(ConnectorOperation::GitRemote, outcome)
                })
            })?
            .filter(|(name, _)| name == http::header::AUTHORIZATION)
            .and_then(|(_, value)| Some(GitAuth::new(&url, value.to_str().ok()?)));
        Ok(GitRemote {
            url,
            auth,
            _ticket: ticket,
        })
    }

    /// Has the credential's requests wait no longer than `at`.
    pub(crate) fn wait_until(&self, at: Timestamp) {
        self.paced.lend(Some(Patience::until(at)));
    }

    /// Why the credential presents no token, a GitHub App's alone may not: `passing` says so of
    /// an outcome that passes by itself.
    pub(super) fn no_token(&self, no: NoToken, passing: impl FnOnce(Outcome) -> Error) -> Error {
        match no {
            NoToken::Transient(error) => passing(Outcome::from(error)),
            NoToken::Refused(error) => Error::App {
                credential: self.credential_key.clone(),
                error,
            },
        }
    }

    /// A response the connector couldn't read is `unavailable`: the instance's origins back
    /// off (ENG-88, ENG-13).
    pub(super) fn unreadable(&self) {
        for origin in self.transport.origins() {
            self.paced
                .fail(&origin.ascii_serialization(), Failure::Unavailable, None);
        }
    }
}

/// What part a destination takes in a cycle (ENG-23).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reach {
    /// It gets everything.
    Ready,
    /// Its account lacks the role or the push the sync takes: it gets its narrowings, and
    /// nothing else (FJ-6, ENG-61).
    Refused,
    /// Its probe didn't pass: it gets nothing, and what it misses stays in the state.
    Away,
    /// Its queue still writes what an earlier cycle left it: it gets its narrowings beside
    /// that, if its probe passed, and nothing else (ENG-61).
    Busy { probed: bool },
}

impl Reach {
    /// The part of a destination that failed since: nothing.
    pub(super) fn failed(self) -> Reach {
        match self {
            Reach::Busy { .. } => Reach::Busy { probed: false },
            _ => Reach::Away,
        }
    }

    pub(crate) fn is_busy(self) -> bool {
        matches!(self, Reach::Busy { .. })
    }
}

/// One destination of a sync.
pub(crate) struct Destination {
    pub(crate) id: DestinationId,
    pub(super) reach: Reach,
    /// Whether its probe passed, so that its techniques are proven once every account of the
    /// cycle is checked.
    pub(super) proves: bool,
    /// Whether the narrowing phase ran out of time before it was done with it: its drain
    /// starts with what is left of it.
    pub(super) unsettled: bool,
    /// The account and the version its probe read, which its container probes run on
    /// (ENG-36).
    pub(super) account: Option<Account>,
    pub(super) version: Option<String>,
    pub(super) namespace: Namespace,
    pub(super) protections: Protections,
    /// The settings its connector declares it takes, beyond those every one does (GL-15).
    pub(super) takes: Takes,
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
    /// The longest title it keeps whole, as its probe read it (FJ-21).
    pub(crate) title_limit: Option<TextLimit>,
    /// The fields of each kind it holds degraded whatever their value, as its probe
    /// declared them, each recorded once per capability scope (ADR 0014).
    pub(crate) degraded: BTreeSet<(ObjectKind, String)>,
    /// The fields of each kind it has no place for, which go on the copy's fields line
    /// instead, as its probe declared them (ENG-48).
    pub(crate) rendered: BTreeSet<(ObjectKind, String)>,
    /// The largest release asset it takes, in bytes, as its probe read it (FJ-29, GL-31).
    pub(crate) asset_limit: Option<u64>,
    /// What it takes as the attachments of issues and comments, as its probe read it (FJ-10,
    /// GL-10).
    pub(super) attachments: Option<AttachmentLimits>,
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
    /// The destination as an error names it.
    pub(super) fn named(&self) -> ConfiguredNamespace {
        let DestinationId { sync, destination } = &self.id;
        ConfiguredNamespace::destination(sync, destination, self.namespace.clone())
    }

    /// Takes what its namespace probe declared.
    pub(super) fn declared(&mut self, declared: Declared) {
        self.namespace_id = declared
            .probe
            .namespace
            .as_ref()
            .map(|namespace| namespace.id);
        self.account = Some(declared.probe.account);
        self.version = declared.probe.version;
        self.namespace_owner = declared.namespace_owner;
        self.size_limit = declared.size;
        self.push_limit = declared.push;
        self.object_formats = declared.object_formats;
        self.title_limit = declared.title;
        self.degraded = declared.degraded;
        self.rendered = declared.rendered;
        self.asset_limit = declared.asset;
        self.attachments = declared.attachments;
        self.visibilities = declared.visibilities;
        self.lfs_server = declared.lfs_server;
    }

    /// Whether its copies hold `field` of a kind natively, as far as its probe declared.
    pub(super) fn holds(&self, kind: ObjectKind, field: &str) -> bool {
        let field = (kind, field.to_string());
        !self.degraded.contains(&field) && !self.rendered.contains(&field)
    }

    /// Whether `field` of a kind goes on a copy's fields line there (ENG-48).
    pub(super) fn renders(&self, kind: ObjectKind, field: &str) -> bool {
        self.rendered.contains(&(kind, field.to_string()))
    }

    /// The path the configuration names for a source repository, which wins (ENG-66).
    pub(crate) fn path_for(&self, repository: &strait_sdk::model::Repository) -> Option<&str> {
        let full_name = format!("{}/{}", repository.owner, repository.name);
        crate::config::path_for(&self.paths, &repository.origin.key, &full_name)
    }

    /// Whether its replicas link an external tracker's `ABC-N` references: the source's issues
    /// are their tracker (GL-15, GL-45).
    pub(super) fn tracks_issues(&self) -> bool {
        self.protections.signposting && self.takes.issue_tracker
    }

    /// The texts of one object as its connector writes them with `techniques` (ENG-42).
    /// `command_ran` composes their restore, once the destination ran a command in them
    /// (ENG-57).
    pub(super) async fn compose<const TEXTS: usize>(
        &self,
        texts: [ComposeText; TEXTS],
        techniques: Vec<DeclaredTechnique>,
        command_ran: bool,
    ) -> Result<[Composed; TEXTS], Error> {
        let compose = Compose {
            texts: texts.into(),
            external_tracker: self.tracks_issues().then_some(true),
            command_ran: command_ran.then_some(true),
            techniques,
        };
        let composed = self.connected.connector.compose(compose).await;
        let composed = composed.and_then(|composed| {
            <[_; TEXTS]>::try_from(composed).map_err(|_| Outcome::ProtocolError {
                detail: "compose answered another number of texts".into(),
            })
        });
        composed.map_err(|outcome| outcome_error(ConnectorOperation::Compose, outcome))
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
        let connected = self.connect(&destination.credential)?;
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
            reach: Reach::Away,
            proves: false,
            unsettled: false,
            account: None,
            version: None,
            namespace: destination.namespace(),
            protections: destination.protections.clone(),
            takes: Takes::declared(&connected.connector.manifest()),
            keep_overwritten: destination.keep_overwritten_tips.0,
            keep_rewritten: destination.keep_rewritten_tips.0,
            namespace_owner: false,
            size_limit: None,
            push_limit: None,
            object_formats: Vec::new(),
            title_limit: None,
            degraded: BTreeSet::new(),
            rendered: BTreeSet::new(),
            asset_limit: None,
            attachments: None,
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
            connected,
        })
    }

    /// Starts a credential's connector, with the token the configuration names now.
    pub(super) fn connect(&self, credential_key: &str) -> Result<Connected, Error> {
        self.connecting().connect(credential_key, None)
    }

    /// Starts the connector of a credential again, to pace its requests apart, with the token
    /// it was probed with: one rotated since is the next probe's to check (CLI-14).
    pub(super) fn reconnect(&self, connected: &Connected) -> Result<Connected, Error> {
        let token = connected.transport.token().clone();
        self.connecting()
            .connect(&connected.credential_key, Some(token))
    }

    fn connecting(&self) -> Connecting<'_> {
        Connecting {
            config: self.config,
            registry: self.registry,
            pacing: self.pacing,
            http: &self.http,
        }
    }
}

/// What it takes to start a credential's connector.
#[derive(Clone, Copy)]
pub(crate) struct Connecting<'a> {
    pub(crate) config: &'a Config,
    pub(crate) registry: &'a Registry,
    pub(crate) pacing: &'a Pacing,
    pub(crate) http: &'a transport::Http,
}

impl Connecting<'_> {
    /// Starts a credential's connector, with the token `probed` or, without one, the token the
    /// configuration names now.
    pub(crate) fn connect(
        &self,
        credential_key: &str,
        probed: Option<Token>,
    ) -> Result<Connected, Error> {
        self.connect_through(credential_key, probed, |transport| transport)
    }

    /// The same, of a connector whose requests all go through what `around` makes of its
    /// transport.
    pub(crate) fn connect_through(
        &self,
        credential_key: &str,
        probed: Option<Token>,
        around: impl FnOnce(HttpService) -> HttpService,
    ) -> Result<Connected, Error> {
        let (instance_id, instance, credential) = self.config.instance_of(credential_key);
        let entry = self.registry.get(&instance.kind).ok_or_else(|| {
            Error::Config(ConfigError::key(
                format!("instances.{instance_id}"),
                ConfigRule::NoConnector(instance.kind.clone()),
            ))
        })?;
        let manifest = &entry.manifest;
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
        let token = match probed {
            Some(token) => token,
            None => self.token(credential_key, (instance, credential), &kind.presentation)?,
        };
        let credential = Credential {
            origins: instance
                .origins()
                .map_err(|error| origins_error(instance_id, error))?,
            token,
        };
        let paced = self.pacing.paced(
            instance_id,
            credential_key,
            instance.budgets(&manifest.buckets),
            instance.backoff(),
        );
        let transport = Transport::new(
            self.http.clone(),
            credential,
            kind.presentation.clone(),
            &manifest.buckets,
            paced.clone(),
        );
        let connector = (entry.start)(ConnectorContext {
            instance: instance_id.to_string(),
            url: instance.url.clone(),
            credential: credential_key.to_string(),
            credential_kind: kind.name.clone(),
            engine: Handshake::current().capabilities,
            transport: around(transport.clone().service()),
        });
        Ok(Connected {
            instance: instance_id.to_string(),
            credential_key: credential_key.to_string(),
            connector,
            transport,
            paced,
            git_bucket: manifest.buckets.iter().any(|bucket| bucket == GIT_BUCKET),
        })
    }

    /// Where a credential's token comes from, as its kind's `presentation` says: the one the
    /// configuration names, read now, or what a GitHub App's JWT is exchanged for.
    fn token(
        &self,
        credential_key: &str,
        (instance, credential): (&Instance, &config::Credential),
        presentation: &Presentation,
    ) -> Result<Token, Error> {
        let Presentation::TokenExchange {
            path,
            token_field,
            expires_field,
        } = presentation
        else {
            return Ok(Token::Fixed(credential.secret(credential_key)?));
        };
        let app = credential.app().ok_or_else(|| {
            Error::Config(ConfigError::key(
                format!("credentials.{credential_key}"),
                ConfigRule::AppKeys,
            ))
        })?;
        let declared = exchange::Declared {
            path,
            token_field,
            expires_field,
        };
        let from = ExchangeSpec::new(app, &instance.api_root(), declared);
        Ok(Token::Exchanged(self.pacing.exchange(credential_key, from)))
    }
}
