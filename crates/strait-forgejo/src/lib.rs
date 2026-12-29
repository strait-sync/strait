// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Strait's Forgejo destination connector, a core connector.
//!
//! It uses `forgejo-api`'s types only, since its client builds its own HTTP client and
//! keeps its endpoints private: the endpoint layer here builds each request from a closed
//! list of routes (FJ-41) and the engine's transport sends it (FJ-1).

mod assets;
mod attachments;
mod carriers;
mod comments;
mod compose;
mod endpoints;
mod feeds;
mod find;
mod keys;
mod labels;
mod listing;
mod milestones;
mod outcome;
mod pages;
mod pins;
mod probe;
mod read;
mod releases;
mod repositories;
mod techniques;
mod uploads;
mod write;

use async_trait::async_trait;
use bytes::Bytes;
use http::{Request, Response};
use strait_sdk::batch::Moves;
use strait_sdk::protocol::{
    AttachmentHolder, BlobUpload, CandidatesFound, CapabilityDeclaration, CapabilityScopeKind,
    Carriers, CarriersFound, Compose, Composed, CredentialKind, DerivePath, DerivedPath, Find,
    GitRemote, KeysFound, KeysIn, Manifest, Namespace, ObjectPath, Outcome, Presentation, Probe,
    ProbeContainer, ProbeTechniques, ProbedContainer, ProbedTechniques, ReadCopy, ReplicaObject,
    RepositoryPath, Role, Side, SurfaceVersions, Unreadable, WriteItem, Written,
};
use strait_sdk::techniques::{InUse, KitProofs, NEUTRALISATION};
use strait_sdk::transport::{Bucket, HttpService, RefusedBody, send};
use strait_sdk::{Connector, ConnectorContext};
use url::Url;

pub use endpoints::{PAGES, ROUTES, route_of};
pub use pins::pins;

use endpoints::Endpoints;

/// The `kind` of a Forgejo instance.
pub const KIND: &str = "forgejo";

/// Forgejo's API bucket (FJ-4).
pub const API: Bucket = Bucket("api");
/// Forgejo's Git and LFS bucket (FJ-4).
pub const GIT: Bucket = Bucket("git");

/// What the Forgejo connector declares it can ever do. One credential kind: an access token,
/// of a dedicated user for an organization or of its owner for a personal namespace, in the
/// `Authorization` header (FJ-3).
pub fn manifest() -> Manifest {
    Manifest {
        id: KIND.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        versions: SurfaceVersions::current(),
        name: Some("Forgejo".to_string()),
        roles: vec![Role::Destination],
        credential_kinds: vec![CredentialKind {
            name: "token".to_string(),
            presentation: Presentation::Bearer,
        }],
        buckets: vec![API.0.to_string(), GIT.0.to_string()],
        capabilities: capabilities(),
        attachments: Some(AttachmentHolder::Object),
    }
}

/// The scope each capability the connector names varies at (PROTO-30, ADR 0014): widening and
/// the techniques in use per instance, deletion per organization by the account's role, and a
/// replica's settings and archiving per repository, by Admin on it (FJ-6).
fn capabilities() -> Vec<CapabilityDeclaration> {
    [
        (VISIBILITY, CapabilityScopeKind::Instance),
        (NEUTRALISATION, CapabilityScopeKind::Instance),
        (probe::DELETE, CapabilityScopeKind::Organization),
        (probe::SETTINGS, CapabilityScopeKind::Repository),
        (probe::ARCHIVING, CapabilityScopeKind::Repository),
    ]
    .into_iter()
    .map(|(name, scope)| CapabilityDeclaration {
        name: name.to_string(),
        scope,
    })
    .collect()
}

/// The capability of widening a replica, which an instance with `FORCE_PRIVATE` lacks
/// (FJ-18).
const VISIBILITY: &str = "repository.visibility";

/// The Forgejo connector for one instance and credential.
pub struct Forgejo {
    endpoints: Endpoints,
    transport: HttpService,
    /// What the kit proved of the techniques (NEU-17).
    proven: KitProofs,
}

impl Forgejo {
    pub fn new(context: ConnectorContext) -> Self {
        Forgejo {
            endpoints: Endpoints::for_instance(&context.url),
            transport: context.transport,
            proven: techniques::PROVEN,
        }
    }
}

#[async_trait]
impl Connector for Forgejo {
    fn manifest(&self) -> Manifest {
        manifest()
    }

    async fn probe(&self, namespace: &Namespace) -> Result<Probe, Outcome> {
        probe::probe(&self.transport, &self.endpoints, namespace).await
    }

    async fn probe_container(&self, arguments: ProbeContainer) -> Result<ProbedContainer, Outcome> {
        probe::container(&self.transport, &self.endpoints, arguments).await
    }

    async fn probe_techniques(
        &self,
        arguments: ProbeTechniques,
    ) -> Result<ProbedTechniques, Outcome> {
        let login = arguments.account.login.clone();
        let proofs = techniques::Proofs {
            transport: &self.transport,
            endpoints: &self.endpoints,
            login: &login,
        };
        strait_sdk::techniques::probe(&proofs, &self.proven, arguments).await
    }

    async fn read_copy(&self, arguments: ReadCopy) -> Result<ReplicaObject, Outcome> {
        read::copy(&self.transport, &self.endpoints, arguments).await
    }

    /// The issues and pull requests that carry a label or a milestone, in every state (FJ-34).
    async fn carriers(&self, arguments: Carriers) -> Result<CarriersFound, Outcome> {
        carriers::list(&self.transport, &self.endpoints, arguments).await
    }

    /// The keys of what a replica holds, native objects among them (FJ-39).
    async fn keys_in(&self, arguments: KeysIn) -> Result<KeysFound, Outcome> {
        keys::list(&self.transport, &self.endpoints, arguments).await
    }

    /// What Strait may have written in the namespace, each candidate's marker checked exactly,
    /// and the repositories nothing proves are replicas (FJ-38).
    async fn find(&self, arguments: Find) -> Result<CandidatesFound, Outcome> {
        find::candidates(&self.transport, &self.endpoints, arguments).await
    }

    async fn write(&self, batch: Vec<WriteItem>) -> Vec<Result<Written, Outcome>> {
        let mut results = Vec::with_capacity(batch.len());
        let mut moves = Moves::default();
        for item in batch {
            let result = write::item(&self.transport, &self.endpoints, moves.follow(item)).await;
            moves.record(&result);
            results.push(result);
        }
        results
    }

    /// Adds an asset to a release's copy, or an attachment to an issue's or a comment's, its
    /// bytes the engine's (FJ-29, FJ-30, PROTO-24), unless an earlier upload of it landed there
    /// (FJ-31).
    async fn blob_upload(&self, arguments: BlobUpload) -> Result<Written, Outcome> {
        match arguments.object {
            ReplicaObject::Attachment(_) => {
                attachments::upload(&self.transport, &self.endpoints, arguments).await
            }
            _ => assets::upload(&self.transport, &self.endpoints, arguments).await,
        }
    }

    async fn compose(&self, arguments: Compose) -> Result<Vec<Composed>, Outcome> {
        let options = compose::Options {
            external_tracker: arguments.external_tracker.unwrap_or(false),
            techniques: &InUse::proven(&arguments.techniques),
        };
        arguments
            .texts
            .iter()
            .map(|text| compose::compose(text, options))
            .collect()
    }

    /// The page of a replica, or of what one holds (CLI-21, ENG-43).
    async fn url_of(&self, object: &ObjectPath) -> Result<Url, Outcome> {
        pages::url_of(&self.endpoints, object)
    }

    /// A replica's Git remote. Forgejo takes the token as the password of basic auth, under
    /// any username.
    async fn git_remote(
        &self,
        repository: &RepositoryPath,
        side: Side,
    ) -> Result<GitRemote, Outcome> {
        if side != Side::Destination {
            return Err(Outcome::refused("the source role"));
        }
        Ok(GitRemote {
            url: self.endpoints.git_remote(repository).to_string(),
            presentation: Presentation::Basic {
                username: "strait".into(),
            },
        })
    }

    /// The path a source repository takes on Forgejo: its name, or one derived by the
    /// pinned rule when Forgejo refuses it (FJ-16).
    async fn derive_path(&self, arguments: DerivePath) -> Result<DerivedPath, Outcome> {
        let name = repositories::derive_path(&arguments.name)?;
        Ok(DerivedPath { name })
    }
}

/// Sends a request, for the body of its answer; any 2xx is success.
async fn call(transport: &HttpService, request: Request<Bytes>) -> Result<Bytes, Outcome> {
    exchange(transport, request).await.map(Response::into_body)
}

/// Sends a request, for its whole answer; any 2xx is success.
async fn exchange(
    transport: &HttpService,
    request: Request<Bytes>,
) -> Result<Response<Bytes>, Outcome> {
    let pinned = request.extensions().get::<RefusedBody>().cloned();
    let response = send(transport, request).await?;
    if response.status().is_success() {
        Ok(response)
    } else if pinned.is_some_and(|pinned| pinned.0.contains(&response.status())) {
        Err(Outcome::Validation { field: None })
    } else {
        Err(outcome::from_response(
            response.status(),
            response.headers(),
            response.body(),
        ))
    }
}

fn decode<T: serde::de::DeserializeOwned>(body: Bytes) -> Result<T, Outcome> {
    serde_json::from_slice(&body).map_err(|error| {
        // Where, never serde's message, which quotes the forge's values (ADR 0016).
        Outcome::from(Unreadable::Body {
            line: error.line() as u64,
            column: error.column() as u64,
        })
    })
}

fn missing(field: &'static str) -> Outcome {
    Outcome::from(Unreadable::MissingField {
        field: field.to_string(),
    })
}

#[cfg(test)]
mod tests;
