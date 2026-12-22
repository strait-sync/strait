// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Strait's GitHub source connector, a core connector.
//!
//! It reads a GitHub namespace, an organization or a user, through `octocrab`, running on
//! the engine's transport (GH-1): the engine presents the credential, sets the User-Agent
//! and counts every request; the connector builds requests and reads responses.

mod actor;
mod client;
mod collections;
mod comments;
mod cost;
mod cursor;
mod endpoints;
mod estimate;
mod graphql;
mod issues;
mod labels;
mod milestones;
mod outcome;
mod parse;
mod probe;
mod reactions;
mod repositories;
mod rest;
mod sweep;

use async_trait::async_trait;
use strait_sdk::model::{ObjectKind, Snapshot};
use strait_sdk::protocol::{
    CredentialKind, Cursor, CursorNow, Detection, Estimate, GitRemote, Known, List, Listed,
    Manifest, Namespace, ObjectPath, Outcome, Parse, Parsed, Pass, Presentation, Probe, Read,
    RepositoryPath, Role, Side,
};
use strait_sdk::{Connector, ConnectorContext};
use url::Url;

pub use client::{GIT, GRAPHQL, REST, SEARCH};

use endpoints::Endpoints;

/// The cursor of a listing that needs no position, labels' and milestones': whole every
/// time.
const WHOLE_LISTING: &str = r#"{"version":1}"#;

/// The `kind` of a GitHub instance.
pub const KIND: &str = "github";

/// What the GitHub connector declares it can ever do.
pub fn manifest() -> Manifest {
    Manifest {
        id: KIND.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        name: Some("GitHub".to_string()),
        roles: vec![Role::Source],
        credential_kinds: vec![CredentialKind {
            name: "github-pat".to_string(),
            presentation: Presentation::Bearer,
        }],
        buckets: [REST, GRAPHQL, SEARCH, GIT]
            .iter()
            .map(|bucket| bucket.0.to_string())
            .collect(),
        // A source: it writes nothing, so no capability of its varies by scope.
        capabilities: Vec::new(),
    }
}

/// The GitHub connector for one instance and credential.
pub struct GitHub {
    instance: String,
    endpoints: Endpoints,
    client: client::Client,
}

impl GitHub {
    /// Starts the connector. Needs a Tokio runtime: octocrab spawns its request buffer.
    pub fn new(context: ConnectorContext) -> Self {
        let endpoints = Endpoints::for_instance(&context.url);
        let client = client::Client::new(context.transport, endpoints.api.clone());
        GitHub {
            instance: context.instance,
            endpoints,
            client,
        }
    }
}

#[async_trait]
impl Connector for GitHub {
    fn manifest(&self) -> Manifest {
        manifest()
    }

    async fn probe(&self, namespace: &Namespace) -> Result<Probe, Outcome> {
        probe::probe(&self.client, &self.endpoints, namespace).await
    }

    async fn detect(
        &self,
        namespace: &Namespace,
        cursor: Option<&Cursor>,
        known: &Known,
    ) -> Result<Detection, Outcome> {
        let previous = cursor::GitHubCursor::decode(cursor)?;
        let swept = sweep::sweep(
            &self.client,
            &self.endpoints,
            &self.instance,
            namespace,
            previous.page(),
        )
        .await?;
        let beyond = known.collections_due.unwrap_or(false);
        // The collection listing adds to the sweep and never holds it back: one that fails
        // leaves each repository's label marks where they were, for the next cycle to
        // compare (GH-15).
        let collections =
            match collections::list(&self.client, &self.endpoints, &swept.repositories, beyond)
                .await
            {
                Ok(collections) => collections,
                Err(outcome) => {
                    tracing::warn!("the collection listing failed, read next cycle: {outcome}");
                    Default::default()
                }
            };
        Ok(previous.detection(swept, &collections, known))
    }

    async fn estimate(&self, pass: Pass) -> Result<Estimate, Outcome> {
        Ok(estimate::estimate(&pass))
    }

    async fn list(&self, arguments: List) -> Result<Listed, Outcome> {
        let (client, endpoints, instance) = (&self.client, &self.endpoints, &self.instance);
        match arguments.kind {
            ObjectKind::Label => labels::list(client, endpoints, instance, arguments).await,
            ObjectKind::Milestone => milestones::list(client, endpoints, instance, arguments).await,
            _ => issues::list(client, endpoints, instance, arguments).await,
        }
    }

    async fn read(&self, arguments: Read) -> Result<Snapshot, Outcome> {
        let (client, endpoints, instance) = (&self.client, &self.endpoints, &self.instance);
        match arguments.origin.kind {
            ObjectKind::Repository => {
                repositories::read(client, endpoints, instance, arguments).await
            }
            ObjectKind::Comment => comments::read(client, endpoints, instance, arguments).await,
            _ => issues::read(client, endpoints, instance, arguments).await,
        }
    }

    async fn cursor_now(&self, arguments: CursorNow) -> Result<Cursor, Outcome> {
        issues::cursor_now(&self.client, &self.endpoints, arguments).await
    }

    fn git_remote(&self, repository: &RepositoryPath, side: Side) -> Result<GitRemote, Outcome> {
        if side != Side::Source {
            return Err(Outcome::refused("the destination role"));
        }
        Ok(GitRemote {
            url: self.endpoints.git_remote(repository).to_string(),
            presentation: Presentation::Basic {
                username: "x-access-token".into(),
            },
        })
    }

    fn parse(&self, arguments: Parse) -> Result<Vec<Parsed>, Outcome> {
        Ok(arguments
            .texts
            .iter()
            .map(|text| parse::parse(text, &arguments.repository))
            .collect())
    }

    fn url_of(&self, object: &ObjectPath) -> Result<Url, Outcome> {
        Ok(match object {
            ObjectPath::Repository { owner, name } => {
                self.endpoints.repository_page(&RepositoryPath {
                    owner: owner.clone(),
                    name: name.clone(),
                })
            }
            ObjectPath::Issue { repository, number } => {
                self.endpoints.issue_page(repository, *number)
            }
            ObjectPath::Comment {
                repository,
                number,
                key,
            } => {
                let mut page = self.endpoints.issue_page(repository, *number);
                page.set_fragment(Some(&format!("issuecomment-{key}")));
                page
            }
        })
    }
}

#[cfg(test)]
mod tests;
