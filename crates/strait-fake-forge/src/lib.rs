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

pub mod api;
mod comments;
mod cursor;
#[cfg(feature = "forge")]
mod forge;
mod issues;
mod labels;
mod milestones;
mod repositories;

use async_trait::async_trait;
use bytes::Bytes;
use http::{Method, Request, StatusCode};
use jiff::Timestamp;
use serde::Serialize;
use serde::de::DeserializeOwned;
use strait_sdk::batch::Moves;
use strait_sdk::dialect::inline_code;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{ObjectFormat, ObjectKind, Snapshot, Visibility};
use strait_sdk::protocol::{
    Account, AccountRole, Action, BucketCost, CapabilityDeclaration, CapabilityLevel,
    CapabilityReason, CapabilityScopeKind, Compose, Composed, CredentialKind, Cursor, CursorNow,
    DerivePath, DerivedPath, Detection, Estimate, Fallback, GitRemote, KindFields, Known, List,
    Listed, LowerCapability, Manifest, Namespace, NamespaceKind, ObjectPath, Outcome, Parse,
    Parsed, Pass, Presentation, Probe, ProbeContainer, ProbedContainer, ProbedNamespace, Read,
    ReadCopy, Readable, Rendering, ReplicaObject, RepositoryPath, Role, Side, Span, Syntax, Target,
    Technique, TextKind, Unreadable, WriteItem, Written,
};
use strait_sdk::request::url_with_segments;
use strait_sdk::transport::{Bucket, HttpService, send};
use strait_sdk::{Connector, ConnectorContext};
use url::Url;

#[cfg(feature = "forge")]
pub use forge::{Answer, Forge, PushFault, Recorded};

/// The `kind` of a fake-forge instance.
pub const KIND: &str = "fake-forge";

/// The fake forge's API bucket.
pub const API: Bucket = Bucket("api");
/// The fake forge's Git over HTTP bucket. The engine runs Git and counts it there, never on
/// the API's (GIT-7).
pub const GIT: Bucket = Bucket("git");

/// What the example connector declares it can ever do: both roles, one credential kind, a
/// token in the `Authorization` header, and two buckets, its API's and Git's.
pub fn manifest() -> Manifest {
    Manifest {
        id: KIND.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        name: Some("Fake Forge".to_string()),
        roles: vec![Role::Source, Role::Destination],
        credential_kinds: vec![CredentialKind {
            name: "token".to_string(),
            presentation: Presentation::Bearer,
        }],
        buckets: vec![API.0.to_string(), GIT.0.to_string()],
        capabilities: [
            (VISIBILITY, CapabilityScopeKind::Instance),
            (DELETE, CapabilityScopeKind::Organization),
            (SETTINGS, CapabilityScopeKind::Repository),
            (ARCHIVING, CapabilityScopeKind::Repository),
            (MILESTONE, CapabilityScopeKind::Repository),
        ]
        .into_iter()
        .map(|(name, scope)| CapabilityDeclaration {
            name: name.to_string(),
            scope,
        })
        .collect(),
    }
}

/// What the connector declares for a forge that takes an issue's number and an object's date
/// from an owner of the organization alone, and links the source's issues as a replica's
/// tracker, as GitLab does (see [`FakeForge::numbering`]).
pub fn numbering_manifest() -> Manifest {
    let mut manifest = manifest();
    let named = FROM_OWNERS.map(|name| CapabilityDeclaration {
        name: name.to_string(),
        scope: CapabilityScopeKind::Organization,
    });
    manifest.capabilities.extend(named);
    manifest.capabilities.push(CapabilityDeclaration {
        name: ISSUE_TRACKER.to_string(),
        scope: CapabilityScopeKind::Repository,
    });
    manifest
}

/// The capabilities the connector names, each with the scope it varies at (PROTO-30):
/// widening for the instance, deletion by the account's role in an organization, a
/// replica's settings and archiving by `admin` on it, and an issue's milestone, which a
/// repository may drop.
const VISIBILITY: &str = "repository.visibility";
const DELETE: &str = "repository.delete";
const SETTINGS: &str = "replica_settings";
const ARCHIVING: &str = "repository.archived";
const MILESTONE: &str = "issue.milestone";
/// What [`numbering_manifest`] adds: what a copy takes at its create from an owner alone.
const FROM_OWNERS: [&str; 3] = ["issue.number", "issue.created_at", "comment.created_at"];
/// And a replica's external tracker, which it declares so that `compose` is told of one: the
/// forge holds none.
const ISSUE_TRACKER: &str = "replica_settings.issue_tracker";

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
    /// account owns the organization, as GitLab's do. The fake forge serves both.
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
        Ok(send(&self.transport, request).await?)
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
                let degraded = self.write_settings(&replica.path, settings).await?;
                Ok(Written {
                    dropped: Vec::new(),
                    unfinished: None,
                    key: replica,
                    degraded,
                    copy: None,
                    fingerprint: None,
                    failed_escapes: Vec::new(),
                })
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
            (Action::Create, ReplicaObject::Label(label), Some(replica)) => {
                self.create_label(replica, label, FieldMask::new(&item.mask))
                    .await
            }
            (Action::Update, ReplicaObject::Label(label), Some(replica)) => {
                self.update_label(replica, item.copy, label, FieldMask::new(&item.mask))
                    .await
            }
            (Action::Create, ReplicaObject::Milestone(milestone), Some(replica)) => {
                self.create_milestone(replica, milestone, FieldMask::new(&item.mask))
                    .await
            }
            (Action::Update, ReplicaObject::Milestone(milestone), Some(replica)) => {
                self.update_milestone(replica, item.copy, milestone, FieldMask::new(&item.mask))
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
        let lower = match (&found, &role) {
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
            expires_at: None,
            tier: role.and_then(|role| role.tier),
            bucket_limits: Vec::new(),
            version: limits.version.clone(),
            keys_only: Some(false),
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
            attachments: None,
            asset_size_limit: None,
            // A replica is private or public, as on Forgejo (FJ-9).
            visibilities: vec![Visibility::Private, Visibility::Public],
            title_limit: limits.title.and_then(std::num::NonZeroU64::new),
            readable: vec![
                Readable {
                    kind: ObjectKind::Issue,
                    fields: fields.issue,
                },
                Readable {
                    kind: ObjectKind::Comment,
                    fields: fields.comment,
                },
                Readable {
                    kind: ObjectKind::Label,
                    fields: fields.label,
                },
                Readable {
                    kind: ObjectKind::Milestone,
                    fields: fields.milestone,
                },
            ],
            // The forge stamps its own close time on a milestone, as Forgejo does.
            degraded: vec![KindFields {
                kind: ObjectKind::Milestone,
                fields: vec!["closed_at".to_string()],
            }],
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

    /// A sweep is one request; a listing of labels or milestones is one; issues read since a
    /// cursor take a page and a changed issue's comments, and read in full the request that
    /// dates the cursor, a page and a request per issue for its comments (ENG-6).
    async fn estimate(&self, pass: Pass) -> Result<Estimate, Outcome> {
        let requests = match pass {
            Pass::Sweep { .. } => 1,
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
            _ => self.list_issues(arguments).await,
        }
    }

    /// One issue, by its number, or one comment, by its id on its issue; another issue at
    /// that number, or a comment on another issue, is `not_found`. A repository the sweep
    /// no longer finds, wherever it is now.
    async fn read(&self, arguments: Read) -> Result<Snapshot, Outcome> {
        match arguments.origin.kind {
            ObjectKind::Repository => self
                .read_repository(&arguments.origin.key, &arguments.path)
                .await
                .map(Snapshot::Repository),
            ObjectKind::Comment => self.read_comment(arguments).await,
            _ => self.read_issue(arguments).await,
        }
    }

    /// A window starting at the forge's time, for a read about to start.
    async fn cursor_now(&self, arguments: CursorNow) -> Result<Cursor, Outcome> {
        self.issues_cursor_now(arguments).await
    }

    /// One copy as the forge stores it, an issue by its number and a comment by its id; with
    /// no copy, the replica itself, another repository at its path being `not_found`. The forge answers `401` for a repository the token
    /// lost and `404` for a missing one, so a `404` is `not_found` as it stands.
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
            (kind, Some(_)) => Err(Outcome::refused(format!("a read of a {kind} copy"))),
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
    fn git_remote(&self, repository: &RepositoryPath, _side: Side) -> Result<GitRemote, Outcome> {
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
    fn derive_path(&self, arguments: DerivePath) -> Result<DerivedPath, Outcome> {
        let name = self.derive(&arguments.name)?;
        Ok(DerivedPath { name })
    }

    /// The fake forge links an issue's `#N` and `owner/name#N`, wherever a text holds one, and
    /// nothing else. Every text is closed.
    fn parse(&self, arguments: Parse) -> Result<Vec<Parsed>, Outcome> {
        let here = &arguments.repository;
        Ok(arguments
            .texts
            .iter()
            .map(|text| Parsed {
                closed: true,
                spans: references(&text.text, here),
            })
            .collect())
    }

    /// Each span takes its rendering as plain Markdown,
    /// and the rest of the text is kept byte for byte, lines the forge may run as commands
    /// included, until it ran one: each is inline code then (ENG-57), as an external
    /// tracker's `ABC-N` is once the replica has one.
    fn compose(&self, arguments: Compose) -> Result<Vec<Composed>, Outcome> {
        let command_ran = arguments.command_ran.unwrap_or(false);
        let external_tracker = arguments.external_tracker.unwrap_or(false);
        arguments
            .texts
            .into_iter()
            .map(|text| {
                let mut composed = String::with_capacity(text.text.len());
                let mut at = 0;
                for span in &text.spans {
                    let (start, end) = (span.start as usize, span.end as usize);
                    let Some(before) = text.text.get(at..start) else {
                        return Err(Outcome::refused("spans in order, on character boundaries"));
                    };
                    composed.push_str(before);
                    composed.push_str(&match &span.rendering {
                        Rendering::Reference {
                            repository: Some(repository),
                            number,
                        } => format!("{}/{}#{number}", repository.owner, repository.name),
                        Rendering::Reference { number, .. } => format!("#{number}"),
                        Rendering::Commit { sha, .. } => sha.clone(),
                        Rendering::Link { text, url } => format!("[{text}]({url})"),
                        Rendering::Text { text } => text.clone(),
                        Rendering::Url { url } => url.clone(),
                    });
                    at = end;
                }
                composed.push_str(text.text.get(at..).unwrap_or_default());
                let mut degraded = Vec::new();
                let mut code = |syntax, text: &str| {
                    degraded.push(Fallback {
                        syntax,
                        technique: Technique::InlineCode,
                    });
                    inline_code(text)
                };
                let commands = command_ran && text.kind == TextKind::Body;
                let lines = composed.split('\n').map(|line| {
                    if commands && line.starts_with('/') {
                        return code(Syntax::QuickAction, line);
                    }
                    let words = line.split_inclusive(char::is_whitespace).map(|word| {
                        let reference = word.trim_end();
                        if !external_tracker || !is_tracked(reference) {
                            return word.to_string();
                        }
                        let coded = code(Syntax::ExternalReference, reference);
                        coded + &word[reference.len()..]
                    });
                    words.collect()
                });
                let composed = lines.collect::<Vec<String>>().join("\n");
                Ok(Composed {
                    text: composed,
                    degraded,
                })
            })
            .collect()
    }

    fn url_of(&self, object: &ObjectPath) -> Result<Url, Outcome> {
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
            // The fake forge has no page for what Git holds, and no team.
            ObjectPath::Commit { .. }
            | ObjectPath::Blob { .. }
            | ObjectPath::Tree { .. }
            | ObjectPath::Team { .. } => return Err(Outcome::refused("a page of its own")),
        })
    }
}

/// The issues a text of `here` names, `#N` or `owner/name#N`, each a word up to what isn't
/// part of its number.
fn references(text: &str, here: &RepositoryPath) -> Vec<Span> {
    let in_path = |c: char| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.');
    text.match_indices('#')
        .filter_map(|(sigil, _)| {
            let after = &text[sigil + 1..];
            let digits = after.len() - after.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            let number = after[..digits].parse().ok()?;
            let path = &text[text[..sigil].trim_end_matches(in_path).len()..sigil];
            let repository = match path.split_once('/') {
                Some((owner, name)) if !name.contains('/') => RepositoryPath {
                    owner: owner.to_string(),
                    name: name.to_string(),
                },
                None if path.is_empty() => here.clone(),
                _ => return None,
            };
            Some(Span {
                start: (sigil - path.len()) as u64,
                end: (sigil + 1 + digits) as u64,
                target: Target::Number { repository, number },
            })
        })
        .collect()
}

/// Whether `word` is an external tracker's `ABC-N`.
fn is_tracked(word: &str) -> bool {
    word.split_once('-').is_some_and(|(key, number)| {
        !key.is_empty()
            && !number.is_empty()
            && key.bytes().all(|byte| byte.is_ascii_uppercase())
            && number.bytes().all(|byte| byte.is_ascii_digit())
    })
}

/// An answer's body, or the outcome its status stands for; any 2xx is success.
pub(crate) fn answered<T: DeserializeOwned>(
    response: &http::Response<Bytes>,
) -> Result<T, Outcome> {
    let status = response.status();
    if status.is_success() {
        decode(response.body())
    } else {
        Err(outcome_of(status, response.headers(), response.body()))
    }
}

/// A JSON answer, decoded.
pub(crate) fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, Outcome> {
    serde_json::from_slice(body).map_err(|error| {
        // Where decoding stopped, never serde's message, which quotes the forge's values.
        Outcome::from(Unreadable::Body {
            line: error.line() as u64,
            column: error.column() as u64,
        })
    })
}

/// The outcome a non-2xx status stands for. The engine assigns a `5xx` `unavailable` before
/// a connector sees it, but for one the connector pinned as an answer about the item. A `429` is `rate_limited`, the engine waiting for its
/// `Retry-After` itself. A `403` for a missing token scope names the scopes, each from the
/// forge's closed list, never anything else of its answer.
pub(crate) fn outcome_of(status: StatusCode, headers: &http::HeaderMap, body: &[u8]) -> Outcome {
    match status {
        StatusCode::UNAUTHORIZED => Outcome::NoAccess,
        StatusCode::FORBIDDEN => Outcome::Refused {
            lacking: "a permission".into(),
            token_scopes: serde_json::from_slice::<api::Refusal>(body)
                .ok()
                .filter(|refusal| refusal.reason == api::MISSING_SCOPE)
                .map(|refusal| {
                    refusal
                        .scopes
                        .into_iter()
                        .filter(|scope| api::TOKEN_SCOPES.contains(&scope.as_str()))
                        .collect()
                })
                .unwrap_or_default(),
        },
        StatusCode::NOT_FOUND => Outcome::NotFound,
        StatusCode::CONFLICT => Outcome::PathTaken,
        // Forgejo's answer to a write inside an archived repository.
        StatusCode::LOCKED => Outcome::refused("an unarchived repository"),
        StatusCode::UNPROCESSABLE_ENTITY => Outcome::Validation { field: None },
        StatusCode::TOO_MANY_REQUESTS => Outcome::RateLimited {
            retry_after: headers
                .get(http::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse().ok()),
        },
        status => Outcome::from(Unreadable::Status {
            status: status.as_u16(),
        }),
    }
}
