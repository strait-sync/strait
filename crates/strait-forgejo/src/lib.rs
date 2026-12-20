// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Strait's Forgejo destination connector, a core connector.
//!
//! It uses `forgejo-api`'s types only, since its client builds its own HTTP client and
//! keeps its endpoints private: the endpoint layer here builds each request from a closed
//! list of routes (FJ-41) and the engine's transport sends it (FJ-1).

mod comments;
mod compose;
mod endpoints;
mod labels;
mod milestones;
mod outcome;
mod probe;
mod read;
mod repositories;
mod write;

use async_trait::async_trait;
use bytes::Bytes;
use http::Request;
use strait_sdk::batch::Moves;
use strait_sdk::protocol::{
    Compose, Composed, CredentialKind, DerivePath, DerivedPath, GitRemote, Manifest, Namespace,
    Outcome, Presentation, Probe, ReadCopy, ReplicaObject, RepositoryPath, Role, Side, Unreadable,
    WriteItem, Written,
};
use strait_sdk::transport::{Bucket, HttpService, send};
use strait_sdk::{Connector, ConnectorContext};

pub use endpoints::{ROUTES, Template, route_of};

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
        name: Some("Forgejo".to_string()),
        roles: vec![Role::Destination],
        credential_kinds: vec![CredentialKind {
            name: "token".to_string(),
            presentation: Presentation::Bearer,
        }],
        buckets: vec![API.0.to_string(), GIT.0.to_string()],
    }
}

/// The Forgejo connector for one instance and credential.
pub struct Forgejo {
    endpoints: Endpoints,
    transport: HttpService,
}

impl Forgejo {
    pub fn new(context: ConnectorContext) -> Self {
        Forgejo {
            endpoints: Endpoints::for_instance(&context.url),
            transport: context.transport,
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

    async fn read_copy(&self, arguments: ReadCopy) -> Result<ReplicaObject, Outcome> {
        read::copy(&self.transport, &self.endpoints, arguments).await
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

    fn compose(&self, arguments: Compose) -> Result<Vec<Composed>, Outcome> {
        let tracker = arguments.external_tracker.unwrap_or(false);
        arguments
            .texts
            .iter()
            .map(|text| compose::compose(text, tracker))
            .collect()
    }

    /// A replica's Git remote. Forgejo takes the token as the password of basic auth, under
    /// any username.
    fn git_remote(&self, repository: &RepositoryPath, side: Side) -> Result<GitRemote, Outcome> {
        if side != Side::Destination {
            return Err(Outcome::Refused {
                lacking: "the source role".into(),
            });
        }
        Ok(GitRemote {
            url: self.endpoints.git_remote(repository).to_string(),
            presentation: Presentation::Basic("strait".into()),
        })
    }

    /// The path a source repository takes on Forgejo: its name, or one derived by the
    /// pinned rule when Forgejo refuses it (FJ-16).
    fn derive_path(&self, arguments: DerivePath) -> Result<DerivedPath, Outcome> {
        let name = repositories::derive_path(&arguments.name)?;
        Ok(DerivedPath { name })
    }
}

/// Sends a request; any 2xx is success.
async fn call(transport: &HttpService, request: Request<Bytes>) -> Result<Bytes, Outcome> {
    let response = send(transport, request).await?;
    if response.status().is_success() {
        Ok(response.into_body())
    } else {
        Err(outcome::from_status(response.status(), response.headers()))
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
