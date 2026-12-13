// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The one trait every connector implements, core and plugin alike (PROTO-21).

use async_trait::async_trait;
use url::Url;

use crate::model::Repository;
use crate::protocol::{
    Compose, Composed, Cursor, Detection, GitRemote, Known, Manifest, Namespace, Outcome, Parse,
    Parsed, Probe, RepositoryPath, Side, WriteItem, Written,
};
use crate::transport::HttpService;

/// What the engine gives a connector it starts for one forge instance and credential.
#[derive(Clone)]
pub struct ConnectorContext {
    /// The Strait-assigned instance id, which every origin the connector builds carries.
    pub instance: String,
    /// The instance's base URL, from the configuration.
    pub url: Url,
    /// The engine's transport, already bound to the instance's credential.
    pub transport: HttpService,
}

/// A connector: it reads or writes one kind of forge and translates its objects to and from
/// the canonical model. An operation outside the connector's roles answers
/// [`Outcome::Refused`].
#[async_trait]
pub trait Connector: Send + Sync {
    /// What the connector declares it can ever do.
    fn manifest(&self) -> Manifest;

    /// The account the credential resolves to, and the namespace answering to the
    /// configured login, of whichever kind it is (GH-9, FJ-6). It reports, and refuses
    /// nothing: the engine applies the rules.
    async fn probe(&self, namespace: &Namespace) -> Result<Probe, Outcome> {
        let _ = namespace;
        Err(not_in_role("probe"))
    }

    /// Source: what changed in a namespace since `cursor`, over the repositories it owns
    /// (ADR 0011, ENG-58).
    async fn detect(
        &self,
        namespace: &Namespace,
        cursor: Option<&Cursor>,
        known: &Known,
    ) -> Result<Detection, Outcome> {
        let _ = (namespace, cursor, known);
        Err(not_in_role("detect"))
    }

    /// Destination: writes one repository's batch, one result per item, in order. A
    /// replayed batch converges on the same end state.
    async fn write(&self, batch: Vec<WriteItem>) -> Vec<Result<Written, Outcome>> {
        batch.iter().map(|_| Err(not_in_role("write"))).collect()
    }

    /// The Git remote of a repository on this forge (GIT-3).
    fn git_remote(&self, repository: &RepositoryPath, side: Side) -> Result<GitRemote, Outcome> {
        let _ = (repository, side);
        Err(not_in_role("git_remote"))
    }

    /// Source: the spans of every text of one object that the forge autolinks, and whether
    /// each text is closed, one result per text in order (NEU-1, ENG-42).
    fn parse(&self, arguments: Parse) -> Result<Vec<Parsed>, Outcome> {
        let _ = arguments;
        Err(not_in_role("parse"))
    }

    /// Destination: every text of one object in the destination's dialect, its resolved spans
    /// formatted and the rest neutralised, one result per text in order (NEU-2, ENG-42).
    fn compose(&self, arguments: Compose) -> Result<Vec<Composed>, Outcome> {
        let _ = arguments;
        Err(not_in_role("compose"))
    }

    /// Source: the URL of an object on the source, for signposting and link forms.
    fn url_of(&self, repository: &Repository) -> Result<Url, Outcome> {
        let _ = repository;
        Err(not_in_role("url_of"))
    }
}

fn not_in_role(operation: &str) -> Outcome {
    Outcome::Refused {
        lacking: format!("the role for {operation}"),
    }
}
