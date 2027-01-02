// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Strait's example connector, and the fake forge it targets (PROTO-34).
//!
//! The connector serves both roles over a fake forge, never a real one (ADR 0001): it reads
//! a namespace's repositories as a source and creates replicas as a destination, and the
//! engine replicates their refs over Git. It is what a third party copies to write a
//! connector, and the fixture the engine's tests run on with no network.
//!
//! Like every connector it builds requests and reads responses, and the engine's transport
//! sends them and presents the credential (PROTO-22, PROTO-23): it never holds a token.
//!
//! The fake forge, behind the `forge` feature, keeps its namespaces and repositories in
//! memory, its Git repositories as local bare repositories, and serves both on the loopback
//! interface (see [`api`]).

mod actors;
pub mod api;
mod assets;
mod attachments;
mod carriers;
mod comments;
mod cursor;
mod find;
#[cfg(feature = "forge")]
mod forge;
mod issues;
mod keys;
mod labels;
mod manifest;
mod milestones;
mod outcome;
pub mod pins;
mod relations;
mod releases;
mod repositories;
mod techniques;
mod text;

use async_trait::async_trait;
use bytes::Bytes;
use http::{Method, Request};
use jiff::Timestamp;
use serde::Serialize;
use serde::de::DeserializeOwned;
use strait_sdk::batch::Moves;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{ObjectFormat, ObjectKind, Snapshot, Visibility};
use strait_sdk::protocol::{
    Account, AccountRole, Action, Actors, ActorsFound, AttachmentLimits, BlobRequest, BlobSource,
    BlobUpload, BucketCost, CandidatesFound, CapabilityLevel, CapabilityReason, Carriers,
    CarriersFound, Compose, Composed, Cursor, CursorNow, DerivePath, DerivedPath, Detection,
    Estimate, Find, GitRemote, Keys, KeysFound, KeysIn, KindFields, Known, List, Listed,
    LowerCapability, Manifest, Namespace, NamespaceKind, ObjectPath, Outcome, Parse, Parsed, Pass,
    Presentation, Probe, ProbeContainer, ProbeTechniques, ProbedContainer, ProbedNamespace,
    ProbedTechniques, Read, ReadCopy, ReadObject, Readable, ReplicaObject, RepositoryPath, Side,
    Unreadable, WriteItem, Written,
};
use strait_sdk::request::url_with_segments;
use strait_sdk::transport::{Bucket, Check, HttpService, RefusedBody, send};
use strait_sdk::{Connector, ConnectorContext};
use url::Url;

#[cfg(feature = "forge")]
pub use forge::{Answer, Disagreement, Forge, PushFault, Recorded, Runs, WORKFLOWS};
pub use manifest::{manifest, numbering_manifest};

use manifest::{
    ARCHIVING, ASSET_BYTES, ATTACHMENTS, CLOSED_MILESTONE, DELETE, FROM_OWNERS, SETTINGS,
    VISIBILITY,
};
use outcome::{answered, decode, outcome_of};

/// The `kind` of a fake-forge instance.
pub const KIND: &str = "fake-forge";

/// The fake forge's API bucket.
pub const API: Bucket = Bucket("api");
/// The fake forge's Git over HTTP bucket. The engine runs Git and counts it there, never on
/// the API's (GIT-7).
pub const GIT: Bucket = Bucket("git");

/// The example connector for one fake-forge instance and credential.
pub struct FakeForge {
    instance: String,
    url: Url,
    transport: HttpService,
    /// Whether it writes an issue's number and an object's date, as an owner alone may.
    numbering: bool,
}

impl FakeForge {
    pub fn new(context: ConnectorContext) -> Self {
        FakeForge {
            instance: context.instance,
            url: context.url,
            transport: context.transport,
            numbering: false,
        }
    }

    /// The connector of a forge whose copies keep their source's numbers and dates where the
    /// account owns the organization, as GitLab's do, and whose releases keep their dates, and
    /// say on their fields line that they are prereleases. The fake forge serves both.
    pub fn numbering(context: ConnectorContext) -> Self {
        FakeForge {
            numbering: true,
            ..FakeForge::new(context)
        }
    }

    fn api<'a>(&self, segments: impl IntoIterator<Item = &'a str>) -> Url {
        url_with_segments(&self.url, std::iter::once("api").chain(segments))
    }

    /// Sends a request to the API and decodes its JSON answer; any 2xx is success.
    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        url: Url,
        body: Option<&impl Serialize>,
    ) -> Result<T, Outcome> {
        answered(&self.exchange(method, url, body).await?)
    }

    /// Sends a request to the API and returns its answer whole, for a caller that needs its
    /// headers or expects no body; any 2xx is success.
    async fn send(
        &self,
        method: Method,
        url: Url,
        body: Option<&impl Serialize>,
    ) -> Result<http::Response<Bytes>, Outcome> {
        let response = self.exchange(method, url, body).await?;
        let status = response.status();
        if !status.is_success() {
            return Err(outcome_of(status, response.headers(), response.body()));
        }
        Ok(response)
    }

    /// Sends a request to the API and returns its answer whatever its status, for a caller
    /// that reads a redirect itself: the engine's transport follows one, a test's
    /// in-process one doesn't.
    async fn exchange(
        &self,
        method: Method,
        url: Url,
        body: Option<&impl Serialize>,
    ) -> Result<http::Response<Bytes>, Outcome> {
        self.exchange_pinned(method, url, body, &[]).await
    }

    /// The same, on a route that answers one of `refused`, each a `5xx`, for a body it refuses:
    /// the engine hands that answer over, where any other `5xx` is `unavailable` (PROTO-25).
    async fn exchange_pinned(
        &self,
        method: Method,
        url: Url,
        body: Option<&impl Serialize>,
        refused: &'static [http::StatusCode],
    ) -> Result<http::Response<Bytes>, Outcome> {
        let body = body
            .map(|body| serde_json::to_vec(body).expect("the API's types always serialize"))
            .unwrap_or_default();
        let mut request = Request::builder()
            .method(method)
            .uri(url.as_str())
            .header(http::header::ACCEPT, "application/json");
        if !body.is_empty() {
            request = request.header(http::header::CONTENT_TYPE, "application/json");
        }
        let mut request = request
            .body(Bytes::from(body))
            .expect("a request built from a parsed URL is valid");
        request.extensions_mut().insert(API);
        if request.method() != Method::GET {
            request.extensions_mut().insert(self.check());
        }
        if !refused.is_empty() {
            request.extensions_mut().insert(RefusedBody(refused.into()));
        }
        Ok(send(&self.transport, request).await?)
    }

    /// The read that tells the cause of a `500` to a write, which every write carries: the
    /// token's account (PROTO-25).
    fn check(&self) -> Check {
        let account = self.api(["account"]);
        let mut read = Request::get(account.as_str())
            .body(Bytes::new())
            .expect("a request built from a parsed URL is valid");
        read.extensions_mut().insert(API);
        Check(read)
    }

    async fn get<T: DeserializeOwned>(&self, url: Url) -> Result<T, Outcome> {
        self.call(Method::GET, url, None::<&()>).await
    }

    /// A GET's answer with the forge's time when it answered, which a cursor keeps in place
    /// of the local clock; an answer without it is unreadable.
    async fn get_dated<T: DeserializeOwned>(&self, url: Url) -> Result<(T, Timestamp), Outcome> {
        let response = self.send(Method::GET, url, None::<&()>).await?;
        let date = strait_sdk::date::server_date(response.headers()).ok_or_else(|| {
            Outcome::from(Unreadable::MissingField {
                field: "Date".into(),
            })
        })?;
        Ok((decode(response.body())?, date))
    }

    async fn write_item(&self, item: WriteItem) -> Result<Written, Outcome> {
        match (item.action, item.object, item.replica) {
            (Action::Create, ReplicaObject::Repository(repository), None) => {
                self.create_repository(repository).await
            }
            (Action::Update, ReplicaObject::Repository(repository), Some(replica)) => {
                self.update_repository(replica, repository, FieldMask::new(&item.mask))
                    .await
            }
            (Action::Delete, ReplicaObject::Repository(_), Some(replica)) => {
                self.delete_repository(replica).await
            }
            (Action::Update, ReplicaObject::ReplicaSettings(settings), Some(replica)) => {
                self.write_settings(replica, settings).await
            }
            (Action::Create, ReplicaObject::Issue(issue), Some(replica)) => {
                self.create_issue(replica, issue, FieldMask::new(&item.mask))
                    .await
            }
            (Action::Update, ReplicaObject::Issue(issue), Some(replica)) => {
                self.update_issue(replica, item.copy, issue, FieldMask::new(&item.mask))
                    .await
            }
            (Action::Create, ReplicaObject::Comment(comment), Some(replica)) => {
                self.create_comment(replica, item.parent, comment, FieldMask::new(&item.mask))
                    .await
            }
            (Action::Update, ReplicaObject::Comment(comment), Some(replica)) => {
                self.update_comment(replica, item.copy, comment, FieldMask::new(&item.mask))
                    .await
            }
            (Action::Delete, ReplicaObject::Comment(_), Some(replica)) => {
                self.delete_comment(replica, item.copy).await
            }
            (Action::Create, ReplicaObject::Label(label), Some(replica)) => {
                self.create_label(replica, label, FieldMask::new(&item.mask))
                    .await
            }
            (Action::Update, ReplicaObject::Label(label), Some(replica)) => {
                self.update_label(replica, item.copy, label, FieldMask::new(&item.mask))
                    .await
            }
            (Action::Delete, ReplicaObject::Label(_), Some(replica)) => {
                self.delete_label(replica, item.copy).await
            }
            (Action::Create, ReplicaObject::Milestone(milestone), Some(replica)) => {
                self.create_milestone(replica, milestone, FieldMask::new(&item.mask))
                    .await
            }
            (Action::Update, ReplicaObject::Milestone(milestone), Some(replica)) => {
                self.update_milestone(replica, item.copy, milestone, FieldMask::new(&item.mask))
                    .await
            }
            (Action::Delete, ReplicaObject::Milestone(_), Some(replica)) => {
                self.delete_milestone(replica, item.copy).await
            }
            (Action::Create, ReplicaObject::Release(release), Some(replica)) => {
                self.create_release(replica, release, FieldMask::new(&item.mask))
                    .await
            }
            (Action::Update, ReplicaObject::Release(release), Some(replica)) => {
                self.update_release(replica, item.copy, release, FieldMask::new(&item.mask))
                    .await
            }
            (Action::Delete, ReplicaObject::Release(_), Some(replica)) => {
                self.delete_release(replica, item.copy).await
            }
            (Action::Create, ReplicaObject::Asset(asset), Some(replica)) => {
                self.create_asset(replica, item.parent, asset, FieldMask::new(&item.mask))
                    .await
            }
            (Action::Update, ReplicaObject::Asset(asset), Some(replica)) => {
                let mask = FieldMask::new(&item.mask);
                self.update_asset(replica, item.parent, item.copy, asset, mask)
                    .await
            }
            (Action::Delete, ReplicaObject::Asset(_), Some(replica)) => {
                self.delete_asset(replica, item.parent, item.copy).await
            }
            (Action::Delete, ReplicaObject::Attachment(attachment), Some(replica)) => {
                self.delete_attachment(replica, item.parent, item.copy, attachment)
                    .await
            }
            _ => Err(Outcome::ProtocolError {
                detail: "a write item the example connector doesn't take".into(),
            }),
        }
    }
}

#[async_trait]
impl Connector for FakeForge {
    fn manifest(&self) -> Manifest {
        if self.numbering {
            numbering_manifest()
        } else {
            manifest()
        }
    }

    /// The token's account, the namespace answering to the login, of whichever kind, the
    /// forge's limits, and the issue fields it serves, which the connector declares it reads.
    async fn probe(&self, namespace: &Namespace) -> Result<Probe, Outcome> {
        let account: api::Account = self.get(self.api(["account"])).await?;
        let limits: api::Limits = self.get(self.api(["limits"])).await?;
        let fields: api::Fields = self.get(self.api(["fields"])).await?;
        let found = match self
            .get::<api::Namespace>(self.api(["namespaces", &namespace.login]))
            .await
        {
            Ok(found) => Some(ProbedNamespace {
                kind: found.kind,
                login: found.login,
                id: found.id,
                node_id: None,
            }),
            Err(Outcome::NotFound) => None,
            Err(outcome) => return Err(outcome),
        };
        let role = match &found {
            Some(found) => Some(
                self.get::<api::Role>(self.api(["namespaces", &found.login, "role"]))
                    .await?,
            ),
            None => None,
        };
        // Only an owner of an organization deletes its repositories, as on Forgejo, and, where
        // the forge says so, changes their visibility, as on GitLab.
        let mut lower = match (&found, &role) {
            (Some(found), Some(role))
                if found.kind == NamespaceKind::Organization && !role.owner =>
            {
                let mut lower = vec![LowerCapability {
                    capability: DELETE.to_string(),
                    level: CapabilityLevel::Degraded,
                    reason: CapabilityReason::Role,
                }];
                if role.cannot_change_visibility {
                    lower.push(LowerCapability {
                        capability: VISIBILITY.to_string(),
                        level: CapabilityLevel::NotHeld,
                        reason: CapabilityReason::Role,
                    });
                }
                if self.numbering {
                    lower.extend(FROM_OWNERS.map(|capability| LowerCapability {
                        capability: capability.to_string(),
                        level: CapabilityLevel::NotHeld,
                        reason: CapabilityReason::Role,
                    }));
                }
                lower
            }
            _ => Vec::new(),
        };
        if self.numbering && limits.asset_links_only {
            lower.push(LowerCapability {
                capability: ASSET_BYTES.to_string(),
                level: CapabilityLevel::NotHeld,
                reason: CapabilityReason::Version,
            });
        }
        if limits.attachments_unwritable && self.numbering {
            lower.push(LowerCapability {
                capability: ATTACHMENTS.to_string(),
                level: CapabilityLevel::NotHeld,
                reason: CapabilityReason::Version,
            });
        }
        if limits.closed_milestones_ignored && self.numbering {
            lower.push(LowerCapability {
                capability: CLOSED_MILESTONE.to_string(),
                level: CapabilityLevel::NotHeld,
                reason: CapabilityReason::Forge,
            });
        }
        // The forge stamps its own close time on a milestone, as Forgejo does, and its own
        // date on a release where it takes none.
        let mut degraded = vec![(ObjectKind::Milestone, "closed_at")];
        if !self.numbering {
            degraded.push((ObjectKind::Release, "published_at"));
        }
        let rendered = if self.numbering {
            (ObjectKind::Release, "prerelease")
        } else {
            (ObjectKind::Asset, "label")
        };
        let kind_fields = |(kind, field): (ObjectKind, &str)| KindFields {
            kind,
            fields: vec![field.to_string()],
        };
        Ok(Probe {
            account: Account {
                id: account.id,
                login: account.login,
            },
            namespace: found,
            namespace_owner: role.as_ref().map(|role| role.owner),
            can_create: role.as_ref().map(|role| role.can_create),
            role: role.as_ref().map(|role| {
                let held = match role {
                    api::Role { owner: true, .. } => "Owner",
                    api::Role {
                        can_create: true, ..
                    } => "Creator",
                    _ => "Member",
                };
                AccountRole {
                    held: Some(held.to_string()),
                    needed: "Creator".to_string(),
                }
            }),
            expires_at: account.expires_at,
            tier: role.and_then(|role| role.tier),
            bucket_limits: Vec::new(),
            version: limits.version.clone(),
            keys_only: Some(limits.keys_only),
            drift_check: Some(true),
            lower,
            repository_size_limit: limits.repository_size,
            push_size_limit: limits
                .push_size
                .filter(|_| !limits.push_size_hidden)
                .and_then(std::num::NonZeroU64::new),
            object_formats: if limits.sha1_only {
                vec![ObjectFormat::Sha1]
            } else {
                vec![ObjectFormat::Sha1, ObjectFormat::Sha256]
            },
            lfs: Some(!limits.lfs_disabled),
            attachments: Some(AttachmentLimits {
                enabled: !limits.attachments_disabled && !limits.attachments_unwritable,
                max_size: limits.attachment_size.and_then(std::num::NonZeroU64::new),
                allowed_types: Vec::new(),
            }),
            asset_size_limit: limits
                .asset_size
                .filter(|_| !limits.asset_size_hidden)
                .and_then(std::num::NonZeroU64::new),
            // A replica is private or public, as on Forgejo (FJ-9).
            visibilities: vec![Visibility::Private, Visibility::Public],
            title_limit: limits.title,
            readable: [
                (ObjectKind::Issue, fields.issue),
                (ObjectKind::Comment, fields.comment),
                (ObjectKind::Label, fields.label),
                (ObjectKind::Milestone, fields.milestone),
                (ObjectKind::Release, fields.release),
                (ObjectKind::Asset, fields.asset),
            ]
            .map(|(kind, fields)| Readable { kind, fields })
            .to_vec(),
            degraded: degraded.into_iter().map(kind_fields).collect(),
            rendered: vec![kind_fields(rendered)],
        })
    }

    /// The token's account's permissions on one replica: without `admin`, its settings and
    /// archiving are not held there. A repository at the replica's path under another id
    /// isn't the replica, which moved: it is found by its id, and probed where it is now.
    async fn probe_container(&self, arguments: ProbeContainer) -> Result<ProbedContainer, Outcome> {
        let replica = &arguments.replica;
        let permissions_at = |path: &RepositoryPath| {
            self.api(["repositories", &path.owner, &path.name, "permissions"])
        };
        let at_path = match self.get::<api::Access>(permissions_at(&replica.path)).await {
            Ok(access) => Some(access),
            Err(Outcome::NotFound) => None,
            Err(outcome) => return Err(outcome),
        };
        let access = match at_path {
            Some(access) if access.id.to_string() == replica.key => access,
            _ => {
                let moved: api::Repository =
                    self.get(self.api(["repository-ids", &replica.key])).await?;
                let path = RepositoryPath {
                    owner: moved.owner,
                    name: moved.name,
                };
                self.get(permissions_at(&path)).await?
            }
        };
        let permissions = access.permissions;
        let lower = if permissions.admin {
            Vec::new()
        } else {
            [SETTINGS, ARCHIVING]
                .into_iter()
                .map(|capability| LowerCapability {
                    capability: capability.to_string(),
                    level: CapabilityLevel::NotHeld,
                    reason: CapabilityReason::Role,
                })
                .collect()
        };
        Ok(ProbedContainer {
            push: Some(permissions.push),
            admin: Some(permissions.admin),
            role: Some(AccountRole {
                held: Some(permissions.role().to_string()),
                needed: "Write".to_string(),
            }),
            features: Vec::new(),
            issues: Some(access.issues),
            issue_dependencies: Some(permissions.issue_dependencies),
            lower,
        })
    }

    /// The technique for what its tracker links, where it has one (see [`techniques`]).
    async fn probe_techniques(
        &self,
        arguments: ProbeTechniques,
    ) -> Result<ProbedTechniques, Outcome> {
        strait_sdk::techniques::probe(self, &techniques::PROVEN, arguments).await
    }

    /// Lists the repositories the namespace owns, and what changed in them since the
    /// cursor (see [`FakeForge::sweep`]).
    async fn detect(
        &self,
        namespace: &Namespace,
        cursor: Option<&Cursor>,
        known: &Known,
    ) -> Result<Detection, Outcome> {
        self.sweep(namespace, cursor, known).await
    }

    /// A hundred Actors' accounts by their ids, in one request (see [`FakeForge::check_actors`]).
    async fn actors(&self, arguments: Actors) -> Result<ActorsFound, Outcome> {
        self.check_actors(arguments).await
    }

    /// A sweep is one request, and one more for each repository a relation changed in, corrected
    /// from actuals; a listing of labels, milestones or releases is one; issues read since a
    /// cursor take a page and a changed issue's comments, and read in full the request that
    /// dates the cursor, a page and a request per issue for its comments (ENG-6).
    async fn estimate(&self, pass: Pass) -> Result<Estimate, Outcome> {
        let requests = match pass {
            Pass::Sweep { .. } => 1,
            // The listing, then each issue missing from it, read at its old place.
            Pass::Keys { missing, .. } => 1 + missing,
            Pass::List {
                object_kind: ObjectKind::Issue,
                known,
                full: Some(true),
                ..
            } => 2 + known,
            Pass::List {
                object_kind: ObjectKind::Issue,
                ..
            } => 2,
            Pass::List { .. } => 1,
            // And an issue's comments, where it is read with them.
            Pass::Read { comments, .. } => 1 + u64::from(comments.unwrap_or(false)),
            Pass::Actors { known, cursor } => actors::requests(known, cursor.as_ref())?,
        };
        Ok(Estimate {
            costs: vec![BucketCost {
                bucket: API.0.to_string(),
                cost: requests,
            }],
        })
    }

    /// A repository's issues updated since the cursor's window, oldest update first, every
    /// page. A page that fails after the first leaves the listing cut off: `incomplete`,
    /// never a shorter list; a transient failure stays what it is.
    async fn list(&self, arguments: List) -> Result<Listed, Outcome> {
        match arguments.kind {
            ObjectKind::Label => self.list_labels(arguments).await,
            ObjectKind::Milestone => self.list_milestones(arguments).await,
            ObjectKind::Relation => self.list_relations(arguments).await,
            ObjectKind::Release => self.list_releases(arguments).await,
            _ => self.list_issues(arguments).await,
        }
    }

    /// One issue with its relations, and its comments where they are asked for, by its number;
    /// or one comment, by its id on its issue. Another issue at that number, or a comment on
    /// another issue, is `not_found`, and an issue transferred to another repository is `moved`,
    /// naming its successor. A repository the sweep no longer finds, wherever it is now.
    async fn read(&self, arguments: Read) -> Result<ReadObject, Outcome> {
        match arguments.origin.kind {
            ObjectKind::Repository => self
                .read_repository(&arguments.origin.key, &arguments.path)
                .await
                .map(|repository| Snapshot::Repository(repository).into()),
            ObjectKind::Comment => self.read_comment(arguments).await.map(ReadObject::from),
            _ => self.read_issue(arguments).await,
        }
    }

    /// The keys of a repository's issues, in one request, with their stamps and relations for
    /// the reconciliation pass.
    async fn keys(&self, arguments: Keys) -> Result<KeysFound, Outcome> {
        self.issue_keys(arguments).await
    }

    /// A window starting at the forge's time, for a read about to start.
    async fn cursor_now(&self, arguments: CursorNow) -> Result<Cursor, Outcome> {
        self.issues_cursor_now(arguments).await
    }

    /// One copy as the forge stores it, an issue by its number and a comment by its id; with
    /// no copy, the replica itself, found by its key wherever it is now. The forge answers `401`
    /// for a repository the token lost and `404` for a missing one, so a `404` is `not_found` as
    /// it stands: whether the replica is still at the path a copy was asked at, the engine asks.
    async fn read_copy(&self, arguments: ReadCopy) -> Result<ReplicaObject, Outcome> {
        let replica = &arguments.replica;
        match (arguments.kind, &arguments.copy) {
            (_, None) => self
                .read_replica(replica)
                .await
                .map(ReplicaObject::Repository),
            (ObjectKind::Issue, Some(copy)) => self
                .read_issue_copy(replica, copy)
                .await
                .map(ReplicaObject::Issue),
            (ObjectKind::Comment, Some(copy)) => self
                .read_comment_copy(replica, &copy.key)
                .await
                .map(ReplicaObject::Comment),
            (ObjectKind::Label, Some(copy)) => self
                .read_label_copy(replica, copy)
                .await
                .map(ReplicaObject::Label),
            (ObjectKind::Milestone, Some(copy)) => self
                .read_milestone_copy(replica, copy)
                .await
                .map(ReplicaObject::Milestone),
            (ObjectKind::Release, Some(copy)) => self
                .read_release_copy(replica, copy)
                .await
                .map(ReplicaObject::Release),
            (ObjectKind::Asset, Some(copy)) => self
                .read_asset_copy(replica, arguments.parent.as_ref(), copy)
                .await
                .map(ReplicaObject::Asset),
            (kind, Some(_)) => Err(Outcome::refused(format!("a read of a {kind} copy"))),
        }
    }

    async fn keys_in(&self, arguments: KeysIn) -> Result<KeysFound, Outcome> {
        self.replica_keys(arguments).await
    }

    async fn carriers(&self, arguments: Carriers) -> Result<CarriersFound, Outcome> {
        self.list_carriers(arguments).await
    }

    async fn find(&self, arguments: Find) -> Result<CandidatesFound, Outcome> {
        self.find_written(arguments).await
    }

    async fn blob_source(&self, arguments: BlobSource) -> Result<BlobRequest, Outcome> {
        match arguments.origin.kind {
            ObjectKind::Attachment => self.attachment_source(arguments).await,
            _ => self.download(arguments),
        }
    }

    async fn blob_upload(&self, arguments: BlobUpload) -> Result<Written, Outcome> {
        match arguments.object.clone() {
            ReplicaObject::Attachment(attachment) => {
                self.upload_attachment(arguments, attachment).await
            }
            _ => self.upload_asset(arguments).await,
        }
    }

    async fn write(&self, batch: Vec<WriteItem>) -> Vec<Result<Written, Outcome>> {
        let mut results = Vec::with_capacity(batch.len());
        let mut moves = Moves::default();
        for item in batch {
            let result = self.write_item(moves.follow(item)).await;
            moves.record(&result);
            results.push(result);
        }
        results
    }

    /// The same remote on either side: the fake forge takes the token as the password of
    /// basic auth.
    async fn git_remote(
        &self,
        repository: &RepositoryPath,
        _side: Side,
    ) -> Result<GitRemote, Outcome> {
        let name = format!("{}.git", repository.name);
        Ok(GitRemote {
            url: url_with_segments(&self.url, ["git", &repository.owner, &name]).to_string(),
            presentation: Presentation::Basic {
                username: "strait".into(),
            },
        })
    }

    /// A name ending in `.git`, which the forge refuses, takes a `-` for that `.`; any
    /// other name the forge takes is kept as it is.
    async fn derive_path(&self, arguments: DerivePath) -> Result<DerivedPath, Outcome> {
        let name = self.derive(&arguments.name)?;
        Ok(DerivedPath { name })
    }

    async fn parse(&self, arguments: Parse) -> Result<Vec<Parsed>, Outcome> {
        Ok(text::parse(&arguments, &self.url))
    }

    async fn compose(&self, arguments: Compose) -> Result<Vec<Composed>, Outcome> {
        text::compose(arguments)
    }

    async fn url_of(&self, object: &ObjectPath) -> Result<Url, Outcome> {
        Ok(match object {
            ObjectPath::Repository { owner, name } => {
                url_with_segments(&self.url, [owner.as_str(), name.as_str()])
            }
            ObjectPath::Issue { repository, number } => url_with_segments(
                &self.url,
                [
                    repository.owner.as_str(),
                    repository.name.as_str(),
                    "issues",
                    &number.to_string(),
                ],
            ),
            ObjectPath::Comment {
                repository,
                number,
                key,
            } => {
                let mut page = url_with_segments(
                    &self.url,
                    [
                        repository.owner.as_str(),
                        repository.name.as_str(),
                        "issues",
                        &number.to_string(),
                    ],
                );
                page.set_fragment(Some(&format!("comment-{key}")));
                page
            }
            ObjectPath::Account { login } => {
                url_with_segments(&self.url, ["users", login.as_str()])
            }
            ObjectPath::Release { repository, tag } => url_with_segments(
                &self.url,
                [&repository.owner, &repository.name, "releases", tag],
            ),
            ObjectPath::Asset {
                repository,
                tag,
                name,
            } => url_with_segments(
                &self.url,
                [
                    &repository.owner,
                    &repository.name,
                    "releases",
                    "download",
                    tag,
                    name,
                ],
            ),
            // The fake forge has no page for what Git holds, and no team.
            ObjectPath::Commit { .. }
            | ObjectPath::Blob { .. }
            | ObjectPath::Tree { .. }
            | ObjectPath::Team { .. } => return Err(Outcome::refused("a page of its own")),
        })
    }
}
