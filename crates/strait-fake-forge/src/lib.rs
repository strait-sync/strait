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
use strait_sdk::model::{Features, ObjectKind, Origin, Repository};
use strait_sdk::protocol::{
    Account, Action, CredentialKind, Cursor, Detection, GitRemote, Known, Manifest, Namespace,
    Outcome, Presentation, Probe, ProbedNamespace, ReplicaKey, ReplicaObject, ReplicaRepository,
    ReplicaSettings, RepositoryPath, Role, Side, Swept, Unreadable, WriteItem, Written,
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
                })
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
        })
    }

    /// Lists the repositories the namespace owns. A repository whose last push differs from
    /// the cursor's, or that the cursor doesn't know, has its refs reported moved.
    async fn detect(
        &self,
        namespace: &Namespace,
        cursor: Option<&Cursor>,
        _known: &Known,
    ) -> Result<Detection, Outcome> {
        let previous = cursor::Marks::decode(cursor)?;
        let url = self.api(["namespaces", &namespace.login, "repositories"]);
        let listed: api::Repositories = self.get(url).await?;
        // A login that now names a namespace of the other kind is not the one configured.
        if listed.namespace.kind != namespace.kind {
            return Err(Outcome::NotFound);
        }
        let mut next = cursor::Marks::default();
        let repositories = listed
            .repositories
            .into_iter()
            .map(|repository| {
                let pushed_at = repository.pushed_at;
                let refs_moved = previous.moved(repository.id, pushed_at);
                next.record(repository.id, pushed_at);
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
            cursor: next.encode(),
        })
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

    fn url_of(&self, repository: &Repository) -> Result<Url, Outcome> {
        Ok(url_with_segments(
            &self.url,
            [repository.owner.as_str(), repository.name.as_str()],
        ))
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
