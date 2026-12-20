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

use async_trait::async_trait;
use bytes::Bytes;
use http::{Method, Request, StatusCode};
use jiff::Timestamp;
use serde::Serialize;
use serde::de::DeserializeOwned;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{Features, ObjectKind, Origin, Repository, Snapshot, Visibility};
use strait_sdk::protocol::{
    Account, Action, BucketCost, Changed, Compose, Composed, CredentialKind, Cursor, CursorNow,
    Detection, Estimate, GitRemote, KindFields, Known, List, Listed, Manifest, Namespace,
    ObjectPath, Outcome, Parse, Parsed, Pass, Presentation, Probe, ProbedNamespace, Read, ReadCopy,
    Readable, Rendering, ReplicaKey, ReplicaObject, ReplicaRepository, ReplicaSettings,
    RepositoryPath, Role, Side, Swept, Unreadable, WriteItem, Written,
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
        name: Some("Fake Forge".to_string()),
        roles: vec![Role::Source, Role::Destination],
        credential_kinds: vec![CredentialKind {
            name: "token".to_string(),
            presentation: Presentation::Bearer,
        }],
        buckets: vec![API.0.to_string(), GIT.0.to_string()],
    }
}

/// The example connector for one fake-forge instance and credential.
pub struct FakeForge {
    instance: String,
    url: Url,
    transport: HttpService,
}

impl FakeForge {
    pub fn new(context: ConnectorContext) -> Self {
        FakeForge {
            instance: context.instance,
            url: context.url,
            transport: context.transport,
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
        let response = self.send(method, url, body).await?;
        decode(response.body())
    }

    /// Sends a request to the API and returns its answer whole, for a caller that needs its
    /// headers or expects no body; any 2xx is success.
    async fn send(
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
        let response = send(&self.transport, request).await?;
        let status = response.status();
        if !status.is_success() {
            return Err(outcome_of(status, response.headers()));
        }
        Ok(response)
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
            (Action::Update, ReplicaObject::ReplicaSettings(settings), Some(replica)) => {
                let degraded = self.write_settings(&replica.path, settings).await?;
                Ok(Written {
                    dropped: Vec::new(),
                    unfinished: None,
                    key: replica,
                    degraded,
                    copy: None,
                    fingerprint: None,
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

    /// Creates the replica, empty, in the source's object format, at the visibility the
    /// item names. A replayed create finds its path taken. A forge that forces private
    /// repositories creates a public one private: its visibility is reported dropped.
    async fn create_repository(&self, repository: ReplicaRepository) -> Result<Written, Outcome> {
        let (Some(namespace), Some(object_format)) =
            (&repository.namespace, repository.object_format)
        else {
            return Err(Outcome::ProtocolError {
                detail: "a repository create names no namespace or object format".into(),
            });
        };
        let url = self.api(["namespaces", &namespace.login, "repositories"]);
        let create = api::CreateRepository {
            name: repository.name,
            private: repository.visibility != Visibility::Public,
            object_format,
            default_branch: repository.default_branch,
        };
        let created: api::Repository = self.call(Method::POST, url, Some(&create)).await?;
        let dropped = if created.visibility == repository.visibility {
            Vec::new()
        } else {
            vec!["visibility".to_string()]
        };
        Ok(Written {
            dropped,
            unfinished: None,
            key: ReplicaKey {
                key: created.id.to_string(),
                path: RepositoryPath {
                    owner: created.owner,
                    name: created.name,
                },
            },
            degraded: Vec::new(),
            copy: None,
            fingerprint: None,
        })
    }

    /// Sets the replica's visibility, or whether it is archived, as the mask names them,
    /// and reads back what the forge kept: a forge forcing private repositories keeps a
    /// widened one private, and its visibility is reported dropped.
    async fn update_repository(
        &self,
        replica: ReplicaKey,
        repository: ReplicaRepository,
        mask: FieldMask<'_>,
    ) -> Result<Written, Outcome> {
        let url = self.api(["repositories", &replica.path.owner, &replica.path.name]);
        let edit = api::EditRepository {
            private: mask
                .has("visibility")
                .then_some(repository.visibility != Visibility::Public),
            archived: if mask.has("archived") {
                repository.archived
            } else {
                None
            },
            ..api::EditRepository::default()
        };
        let edited: api::Repository = self.call(Method::PATCH, url, Some(&edit)).await?;
        let dropped = if mask.has("visibility") && edited.visibility != repository.visibility {
            vec!["visibility".to_string()]
        } else {
            Vec::new()
        };
        Ok(Written {
            dropped,
            unfinished: None,
            key: replica,
            degraded: Vec::new(),
            copy: None,
            fingerprint: None,
        })
    }

    /// Every feature off, and the source's URL as the website. Setting the same values
    /// again changes nothing, so a replayed write converges. Returns the fields the forge
    /// didn't keep as sent: a website over [`api::WEBSITE_LIMIT`] is dropped, a loss that
    /// depends on the URL's length and so on the object (ENG-39).
    async fn write_settings(
        &self,
        replica: &RepositoryPath,
        settings: ReplicaSettings,
    ) -> Result<Vec<String>, Outcome> {
        let url = self.api(["repositories", &replica.owner, &replica.name]);
        let edit = api::EditRepository {
            features_off: settings.features_off.then_some(true),
            website: settings.signpost.clone(),
            ..api::EditRepository::default()
        };
        let edited: api::Repository = self.call(Method::PATCH, url, Some(&edit)).await?;
        let mut degraded = Vec::new();
        if settings.signpost.is_some() && edited.website != settings.signpost {
            degraded.push("signpost".to_string());
        }
        Ok(degraded)
    }

    /// A forge repository as a canonical one, its origin on this instance.
    fn canonical(&self, repository: api::Repository) -> Repository {
        Repository {
            origin: Origin {
                instance: self.instance.clone(),
                key: repository.id.to_string(),
                kind: ObjectKind::Repository,
            },
            owner: repository.owner,
            name: repository.name,
            visibility: repository.visibility,
            archived: repository.archived,
            created_at: repository.created_at,
            default_branch: repository.default_branch,
            description: repository.description,
            homepage: None,
            object_format: repository.object_format,
            fork_of: repository.fork_of.map(|id| Origin {
                instance: self.instance.clone(),
                key: id.to_string(),
                kind: ObjectKind::Repository,
            }),
            template: repository.template,
            topics: repository.topics,
            features: Features {
                discussions: false,
                issues: !repository.features_off,
                projects: false,
                wiki: !repository.features_off,
            },
        }
    }
}

#[async_trait]
impl Connector for FakeForge {
    fn manifest(&self) -> Manifest {
        manifest()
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
        let owner = match &found {
            Some(found) => Some(
                self.get::<api::Role>(self.api(["namespaces", &found.login, "role"]))
                    .await?
                    .owner,
            ),
            None => None,
        };
        Ok(Probe {
            account: Account {
                id: account.id,
                login: account.login,
            },
            namespace: found,
            namespace_owner: owner,
            repository_size_limit: limits.repository_size,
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

    /// Lists the repositories the namespace owns. A repository whose last push differs from
    /// the cursor's, or that the cursor doesn't know, has its refs reported moved; one whose
    /// newest issue update passed the cursor's, or came at or after the forge's time when
    /// the cursor was read, or whose issue count is neither the engine's nor the one a
    /// complete read explained, has its issues reported changed; one whose label or
    /// milestone count or newest update moved, or whose newest came at or after that time,
    /// has its labels or milestones reported changed.
    async fn detect(
        &self,
        namespace: &Namespace,
        cursor: Option<&Cursor>,
        known: &Known,
    ) -> Result<Detection, Outcome> {
        let previous = cursor::Marks::decode(cursor)?;
        let url = self.api(["namespaces", &namespace.login, "repositories"]);
        let (listed, answered): (api::Repositories, _) = self.get_dated(url).await?;
        // A login that now names a namespace of the other kind is not the one configured.
        if listed.namespace.kind != namespace.kind {
            return Err(Outcome::NotFound);
        }
        let mut next = cursor::Marks::from(answered);
        let mut changed = Vec::new();
        let repositories = listed
            .repositories
            .into_iter()
            .map(|repository| {
                let pushed_at = repository.pushed_at;
                let refs_moved = previous.moved(repository.id, pushed_at);
                let key = repository.id.to_string();
                let count: u64 = known
                    .counts
                    .iter()
                    .filter(|count| count.repository == key && count.kind == ObjectKind::Issue)
                    .map(|count| count.count)
                    .sum();
                let counted = repository.issue_count == count
                    || previous.explained(repository.id) == Some(repository.issue_count);
                if previous.issues_moved(repository.id, repository.issues_updated_at) || !counted {
                    changed.push(Changed {
                        repository: key.clone(),
                        kind: ObjectKind::Issue,
                    });
                }
                let labels = (repository.label_count, repository.labels_updated_at);
                let milestones = (repository.milestone_count, repository.milestones_updated_at);
                if previous.labels_moved(repository.id, labels) {
                    changed.push(Changed {
                        repository: key.clone(),
                        kind: ObjectKind::Label,
                    });
                }
                if previous.milestones_moved(repository.id, milestones) {
                    changed.push(Changed {
                        repository: key,
                        kind: ObjectKind::Milestone,
                    });
                }
                next.record_collections(repository.id, labels, milestones);
                next.record(
                    repository.id,
                    pushed_at,
                    repository.issues_updated_at,
                    repository.issue_count,
                );
                Swept {
                    repository: self.canonical(repository),
                    pushed_at,
                    refs_moved,
                }
            })
            .collect();
        Ok(Detection {
            namespace_id: listed.namespace.id,
            repositories,
            changed,
            events: Vec::new(),
            cursor: next.encode(),
        })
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
    /// that number, or a comment on another issue, is `not_found`.
    async fn read(&self, arguments: Read) -> Result<Snapshot, Outcome> {
        match arguments.origin.kind {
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
            (_, None) => {
                let url = self.api(["repositories", &replica.path.owner, &replica.path.name]);
                let stored: api::Repository = self.get(url).await?;
                // Another repository at the replica's path is not the replica.
                if stored.id.to_string() != replica.key {
                    return Err(Outcome::NotFound);
                }
                Ok(ReplicaObject::Repository(ReplicaRepository {
                    namespace: None,
                    name: stored.name,
                    visibility: stored.visibility,
                    archived: Some(stored.archived),
                    object_format: Some(stored.object_format),
                    default_branch: stored.default_branch,
                    description: None,
                    topics: Vec::new(),
                }))
            }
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
            (kind, Some(_)) => Err(Outcome::Refused {
                lacking: format!("a read of a {kind} copy"),
            }),
        }
    }

    async fn write(&self, batch: Vec<WriteItem>) -> Vec<Result<Written, Outcome>> {
        let mut results = Vec::with_capacity(batch.len());
        for item in batch {
            results.push(self.write_item(item).await);
        }
        results
    }

    /// The same remote on either side: the fake forge takes the token as the password of
    /// basic auth.
    fn git_remote(&self, repository: &RepositoryPath, _side: Side) -> Result<GitRemote, Outcome> {
        let name = format!("{}.git", repository.name);
        Ok(GitRemote {
            url: url_with_segments(&self.url, ["git", &repository.owner, &name]).to_string(),
            presentation: Presentation::Basic("strait".into()),
        })
    }

    /// The fake forge autolinks nothing: every text is closed and has no span.
    fn parse(&self, arguments: Parse) -> Result<Vec<Parsed>, Outcome> {
        Ok(arguments
            .texts
            .iter()
            .map(|_| Parsed {
                closed: true,
                spans: Vec::new(),
            })
            .collect())
    }

    /// The fake forge links nothing either: each span takes its rendering as plain Markdown,
    /// and the rest of the text is kept byte for byte.
    fn compose(&self, arguments: Compose) -> Result<Vec<Composed>, Outcome> {
        arguments
            .texts
            .into_iter()
            .map(|text| {
                let mut composed = String::with_capacity(text.text.len());
                let mut at = 0;
                for span in &text.spans {
                    let (start, end) = (span.start as usize, span.end as usize);
                    let Some(before) = text.text.get(at..start) else {
                        return Err(Outcome::Refused {
                            lacking: "spans in order, on character boundaries".into(),
                        });
                    };
                    composed.push_str(before);
                    composed.push_str(&match &span.rendering {
                        Rendering::Reference { number, .. } => format!("#{number}"),
                        Rendering::Commit { sha, .. } => sha.clone(),
                        Rendering::Link { text, url } => format!("[{text}]({url})"),
                        Rendering::Text { text } => text.clone(),
                        Rendering::Url { url } => url.clone(),
                    });
                    at = end;
                }
                composed.push_str(text.text.get(at..).unwrap_or_default());
                Ok(Composed {
                    text: composed,
                    degraded: Vec::new(),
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
        })
    }
}

/// A JSON answer, decoded.
fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, Outcome> {
    serde_json::from_slice(body).map_err(|error| {
        // Where decoding stopped, never serde's message, which quotes the forge's values.
        Outcome::from(Unreadable::Body {
            line: error.line() as u64,
            column: error.column() as u64,
        })
    })
}

/// The outcome a non-2xx status stands for. A `5xx` never reaches a connector: the engine
/// assigns it `unavailable`. A `429` is `rate_limited`, the engine waiting for its
/// `Retry-After` itself.
fn outcome_of(status: StatusCode, headers: &http::HeaderMap) -> Outcome {
    match status {
        StatusCode::UNAUTHORIZED => Outcome::NoAccess,
        StatusCode::FORBIDDEN => Outcome::Refused {
            lacking: "a permission".into(),
        },
        StatusCode::NOT_FOUND => Outcome::NotFound,
        StatusCode::CONFLICT => Outcome::PathTaken,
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
