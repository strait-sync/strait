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
mod cursor;
#[cfg(feature = "forge")]
mod forge;

use async_trait::async_trait;
use bytes::Bytes;
use http::{Method, Request, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use strait_sdk::fingerprint;
use strait_sdk::model::{
    Actor, ActorKind, Dialect, Features, Issue, IssueState, Markdown, ObjectKind, Origin,
    Repository, Snapshot,
};
use strait_sdk::protocol::{
    Account, Action, Changed, Compose, Composed, CopyKey, CredentialKind, Cursor, Detection,
    GitRemote, IncompleteObject, Known, List, Listed, Manifest, Namespace, ObjectPath, Outcome,
    Parse, Parsed, Presentation, Probe, ProbedNamespace, Read, Rendering, ReplicaIssue, ReplicaKey,
    ReplicaObject, ReplicaRepository, ReplicaSettings, RepositoryPath, Role, Side, Swept,
    Unreadable, WriteItem, Written,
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
        serde_json::from_slice(response.body()).map_err(|error| {
            // Where decoding stopped, never serde's message, which quotes the forge's values.
            Outcome::from(Unreadable::Body {
                line: error.line() as u64,
                column: error.column() as u64,
            })
        })
    }

    async fn get<T: DeserializeOwned>(&self, url: Url) -> Result<T, Outcome> {
        self.call(Method::GET, url, None::<&()>).await
    }

    async fn write_item(&self, item: WriteItem) -> Result<Written, Outcome> {
        match (item.action, item.object, item.replica) {
            (Action::Create, ReplicaObject::Repository(repository), None) => {
                self.create_repository(repository).await
            }
            (Action::Update, ReplicaObject::ReplicaSettings(settings), Some(replica)) => {
                let degraded = self.write_settings(&replica.path, settings).await?;
                Ok(Written {
                    key: replica,
                    degraded,
                    copy: None,
                    fingerprint: None,
                })
            }
            (Action::Create, ReplicaObject::Issue(issue), Some(replica)) => {
                let create = api::CreateIssue {
                    title: issue.title.clone(),
                    body: Some(issue.body.clone()),
                    state: issue.state,
                };
                let url = self.issues_url(&replica.path, None);
                let created: api::Issue = self.call(Method::POST, url, Some(&create)).await?;
                self.reread_issue(replica, created.number, &issue).await
            }
            (Action::Update, ReplicaObject::Issue(issue), Some(replica)) => {
                let Some(number) = item.copy.and_then(|copy| copy.number) else {
                    return Err(Outcome::ProtocolError {
                        detail: "an issue update names no copy number".into(),
                    });
                };
                let edit = api::EditIssue {
                    title: Some(issue.title.clone()),
                    body: Some(issue.body.clone()),
                    state: Some(issue.state),
                };
                let url = self.issues_url(&replica.path, Some(number));
                let _: api::Issue = self.call(Method::PATCH, url, Some(&edit)).await?;
                self.reread_issue(replica, number, &issue).await
            }
            _ => Err(Outcome::ProtocolError {
                detail: "a write item the example connector doesn't take".into(),
            }),
        }
    }

    /// Creates the replica, empty, in the source's object format. A replayed create finds
    /// its path taken.
    async fn create_repository(&self, repository: ReplicaRepository) -> Result<Written, Outcome> {
        let url = self.api(["namespaces", &repository.namespace.login, "repositories"]);
        let create = api::CreateRepository {
            name: repository.name,
            private: repository.private,
            object_format: repository.object_format,
            default_branch: repository.default_branch,
        };
        let created: api::Repository = self.call(Method::POST, url, Some(&create)).await?;
        Ok(Written {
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

    /// `/api/repositories/{owner}/{name}/issues`, or one issue's under it.
    fn issues_url(&self, repository: &RepositoryPath, number: Option<u64>) -> Url {
        let number = number.map(|number| number.to_string());
        self.api(
            [
                "repositories",
                &repository.owner,
                &repository.name,
                "issues",
            ]
            .into_iter()
            .chain(number.as_deref()),
        )
    }

    /// A written issue's result, from a re-read: its key and number, the fingerprint of the
    /// fields Strait writes as the forge stored them, and each of those it didn't store as
    /// sent.
    async fn reread_issue(
        &self,
        replica: ReplicaKey,
        number: u64,
        sent: &ReplicaIssue,
    ) -> Result<Written, Outcome> {
        let stored: api::Issue = self
            .get(self.issues_url(&replica.path, Some(number)))
            .await?;
        let written = ReplicaIssue {
            title: stored.title,
            body: stored.body.unwrap_or_default(),
            state: stored.state,
        };
        let degraded = [
            ("title", sent.title == written.title),
            ("body", sent.body == written.body),
            ("state", sent.state == written.state),
        ]
        .into_iter()
        .filter(|(_, kept)| !kept)
        .map(|(field, _)| field.to_string())
        .collect();
        Ok(Written {
            key: replica,
            degraded,
            copy: Some(CopyKey {
                key: stored.id.to_string(),
                number: Some(stored.number),
            }),
            fingerprint: Some(fingerprint::of(&written)),
        })
    }

    /// A forge issue as a canonical one, its origin on this instance, or what keeps it from
    /// being one: an issue whose author the forge didn't say is incomplete, never one with
    /// no author.
    fn issue(&self, repository: &Origin, issue: api::Issue) -> Result<Issue, IncompleteObject> {
        let instance = self.instance.clone();
        let origin = Origin {
            instance: instance.clone(),
            kind: ObjectKind::Issue,
            key: issue.id.to_string(),
        };
        let Some(author) = issue.author else {
            return Err(IncompleteObject {
                origin,
                fields: vec!["author".into()],
                reason: "the forge served the issue without its author".into(),
            });
        };
        Ok(Issue {
            origin,
            repository: repository.clone(),
            number: issue.number,
            title: issue.title,
            body: issue.body.map(|text| Markdown {
                dialect: Dialect::Gfm,
                text,
            }),
            author: Actor {
                instance,
                id: author.id,
                url: url_with_segments(&self.url, [author.login.as_str()]).to_string(),
                login: author.login,
                kind: ActorKind::User,
            },
            state: issue.state,
            close_reason: None,
            closed_by: None,
            created_at: issue.created_at,
            updated_at: issue.updated_at,
            closed_at: (issue.state == IssueState::Closed)
                .then_some(issue.closed_at)
                .flatten(),
            locked: false,
            lock_reason: None,
            assignees: Vec::new(),
            milestone: None,
            issue_type: None,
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
            fork_of: None,
            template: false,
            topics: Vec::new(),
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

    /// The token's account, the namespace answering to the login, of whichever kind, and
    /// the forge's repository size limit.
    async fn probe(&self, namespace: &Namespace) -> Result<Probe, Outcome> {
        let account: api::Account = self.get(self.api(["account"])).await?;
        let limits: api::Limits = self.get(self.api(["limits"])).await?;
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
        Ok(Probe {
            account: Account {
                id: account.id,
                login: account.login,
            },
            namespace: found,
            repository_size_limit: limits.repository_size,
            title_limit: limits.title.and_then(std::num::NonZeroU64::new),
        })
    }

    /// Lists the repositories the namespace owns. A repository whose last push differs from
    /// the cursor's, or that the cursor doesn't know, has its refs reported moved; one whose
    /// newest issue update passed the cursor's, or whose issue count is neither the engine's
    /// nor the one a complete read explained, has its issues reported changed.
    async fn detect(
        &self,
        namespace: &Namespace,
        cursor: Option<&Cursor>,
        known: &Known,
    ) -> Result<Detection, Outcome> {
        let previous = cursor::Marks::decode(cursor)?;
        let url = self.api(["namespaces", &namespace.login, "repositories"]);
        let listed: api::Repositories = self.get(url).await?;
        // A login that now names a namespace of the other kind is not the one configured.
        if listed.namespace.kind != namespace.kind {
            return Err(Outcome::NotFound);
        }
        let mut next = cursor::Marks::default();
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
                        repository: key,
                        kind: ObjectKind::Issue,
                    });
                }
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
            cursor: next.encode(),
        })
    }

    /// A repository's issues updated since the cursor's window, oldest update first, every
    /// page. A page that fails after the first leaves the listing cut off: `incomplete`,
    /// never a shorter list; a transient failure stays what it is.
    async fn list(&self, arguments: List) -> Result<Listed, Outcome> {
        if arguments.kind != ObjectKind::Issue {
            return Err(Outcome::Refused {
                lacking: format!("a listing of {}", arguments.kind),
            });
        }
        let mut window = cursor::Window::decode(arguments.cursor.as_ref())?;
        let mut issues = Vec::new();
        let mut page = Some(1);
        while let Some(number) = page {
            let mut url = self.issues_url(&arguments.path, None);
            if let Some(since) = window.since {
                url.query_pairs_mut()
                    .append_pair("since", &since.to_string());
            }
            url.query_pairs_mut()
                .append_pair("page", &number.to_string());
            let answered: api::IssuePage = match self.get(url).await {
                Ok(answered) => answered,
                Err(outcome) if number == 1 => return Err(outcome),
                Err(outcome @ (Outcome::RateLimited { .. } | Outcome::Unavailable)) => {
                    return Err(outcome);
                }
                Err(_) => {
                    return Err(Outcome::Incomplete {
                        reason: "the listing was cut off mid-pagination".into(),
                        fields: vec!["issues".into()],
                    });
                }
            };
            issues.extend(answered.issues);
            page = answered.next_page;
        }
        window.since = window
            .since
            .max(issues.iter().map(|issue| issue.updated_at).max());
        let mut listed = Listed {
            snapshots: Vec::new(),
            incomplete: Vec::new(),
            cursor: window.encode(),
        };
        for issue in issues {
            match self.issue(&arguments.repository, issue) {
                Ok(issue) => listed.snapshots.push(Snapshot::Issue(issue)),
                Err(incomplete) => listed.incomplete.push(incomplete),
            }
        }
        Ok(listed)
    }

    /// One issue, by its number; another issue at that number is `not_found`.
    async fn read(&self, arguments: Read) -> Result<Snapshot, Outcome> {
        let (Some(repository), Some(number)) = (&arguments.repository, arguments.number) else {
            return Err(Outcome::Refused {
                lacking: "a read by key".into(),
            });
        };
        let issue: api::Issue = self
            .get(self.issues_url(&arguments.path, Some(number)))
            .await?;
        if issue.id.to_string() != arguments.origin.key {
            return Err(Outcome::NotFound);
        }
        match self.issue(repository, issue) {
            Ok(issue) => Ok(Snapshot::Issue(issue)),
            Err(incomplete) => Err(Outcome::Incomplete {
                reason: incomplete.reason,
                fields: incomplete.fields,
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
        })
    }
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
