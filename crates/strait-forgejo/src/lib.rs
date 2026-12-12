// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Strait's Forgejo destination connector, a core connector.
//!
//! It uses `forgejo-api`'s types only, since its client builds its own HTTP client and
//! keeps its endpoints private: the endpoint layer here builds each request and the
//! engine's transport sends it (FJ-1).

mod endpoints;
mod outcome;
mod write;

use async_trait::async_trait;
use strait_sdk::protocol::{
    CredentialKind, GitRemote, Manifest, Outcome, Presentation, RepositoryPath, Role, Side,
    WriteItem, Written,
};
use strait_sdk::transport::{Bucket, HttpService};
use strait_sdk::{Connector, ConnectorContext};

use endpoints::Endpoints;

/// The `kind` of a Forgejo instance.
pub const KIND: &str = "forgejo";

/// Forgejo's API bucket (FJ-4).
pub const API: Bucket = Bucket("api");
/// Forgejo's Git and LFS bucket (FJ-4).
pub const GIT: Bucket = Bucket("git");

/// What the Forgejo connector declares it can ever do. One credential kind: an access token
/// of a dedicated user, in the `Authorization` header (FJ-3).
pub fn manifest() -> Manifest {
    Manifest {
        id: KIND.to_string(),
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

    async fn write(&self, batch: Vec<WriteItem>) -> Vec<Result<Written, Outcome>> {
        let mut results = Vec::with_capacity(batch.len());
        for item in batch {
            results.push(write::item(&self.transport, &self.endpoints, item).await);
        }
        results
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
}

#[cfg(test)]
mod tests;
