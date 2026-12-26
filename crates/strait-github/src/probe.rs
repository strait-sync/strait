// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The probe of a source namespace (GH-9): the account the credential resolves to, and the
//! namespace answering to the configured login with its kind, `databaseId` and node id. One
//! GraphQL query reads both. The connector reports; the engine refuses.

use serde::Deserialize;
use serde_json::json;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{
    Account, Namespace, NamespaceKind, Outcome, Probe, ProbedNamespace, Readable,
};

use crate::client::Client;
use crate::endpoints::Endpoints;
use crate::graphql;

/// `repositoryOwner(login:)` answers for a user and an organization alike, so a login
/// configured as the wrong kind is told apart from one that doesn't resolve.
pub(crate) const QUERY: &str = r#"query Probe($login: String!) {
  viewer { databaseId login }
  repositoryOwner(login: $login) {
    __typename
    login
    ... on User { databaseId id }
    ... on Organization { databaseId id }
  }
  rateLimit { cost limit remaining resetAt }
}"#;

pub(crate) async fn probe(
    client: &Client,
    endpoints: &Endpoints,
    namespace: &Namespace,
) -> Result<Probe, Outcome> {
    let variables = json!({ "login": namespace.login });
    let body = graphql::execute(client, graphql::request(endpoints, QUERY, variables)).await?;
    parse(&body)
}

fn parse(body: &[u8]) -> Result<Probe, Outcome> {
    // An unknown login answers `null`, with or without a `NOT_FOUND` error: no namespace.
    let data: Data =
        graphql::data(body, graphql::NotFound::IsNull)?.ok_or_else(|| graphql::missing("data"))?;
    let viewer = data.viewer.ok_or_else(|| graphql::missing("viewer"))?;
    let account = Account {
        id: viewer
            .database_id
            .ok_or_else(|| graphql::missing("viewer.databaseId"))?,
        login: viewer.login,
    };
    let namespace = match data.repository_owner {
        None => None,
        Some(owner) => {
            let kind = match owner.typename.as_str() {
                "User" => NamespaceKind::User,
                "Organization" => NamespaceKind::Organization,
                _ => return Err(graphql::missing("repositoryOwner.__typename")),
            };
            Some(ProbedNamespace {
                kind,
                login: owner.login,
                id: owner
                    .database_id
                    .ok_or_else(|| graphql::missing("repositoryOwner.databaseId"))?,
                node_id: owner.id,
            })
        }
    };
    Ok(Probe {
        account,
        namespace,
        // A source writes nothing: no role is read, and nothing of a destination's.
        namespace_owner: None,
        can_create: None,
        role: None,
        // The token's expiry comes with the warning before it (#44).
        expires_at: None,
        tier: None,
        bucket_limits: Vec::new(),
        version: None,
        // GraphQL selects fields (GH-24).
        keys_only: Some(true),
        drift_check: None,
        lower: Vec::new(),
        visibilities: Vec::new(),
        repository_size_limit: None,
        push_size_limit: None,
        object_formats: Vec::new(),
        lfs: None,
        attachments: None,
        asset_size_limit: None,
        title_limit: None,
        readable: vec![
            Readable {
                kind: ObjectKind::Issue,
                fields: ISSUE_FIELDS.iter().map(|field| field.to_string()).collect(),
            },
            Readable {
                kind: ObjectKind::Comment,
                fields: COMMENT_FIELDS
                    .iter()
                    .map(|field| field.to_string())
                    .collect(),
            },
            Readable {
                kind: ObjectKind::Label,
                fields: LABEL_FIELDS.iter().map(|field| field.to_string()).collect(),
            },
            Readable {
                kind: ObjectKind::Milestone,
                fields: MILESTONE_FIELDS
                    .iter()
                    .map(|field| field.to_string())
                    .collect(),
            },
            Readable {
                kind: ObjectKind::Release,
                fields: RELEASE_FIELDS
                    .iter()
                    .map(|field| field.to_string())
                    .collect(),
            },
            Readable {
                kind: ObjectKind::Asset,
                fields: ASSET_FIELDS.iter().map(|field| field.to_string()).collect(),
            },
        ],
        degraded: Vec::new(),
        rendered: Vec::new(),
    })
}

/// The fields of the model's issue the connector reads (GH-30), by their names in the model.
const ISSUE_FIELDS: [&str; 17] = [
    "number",
    "title",
    "body",
    "author",
    "state",
    "close_reason",
    "closed_by",
    "created_at",
    "updated_at",
    "closed_at",
    "locked",
    "lock_reason",
    "assignees",
    "labels",
    "milestone",
    "issue_type",
    "reactions",
];

/// The fields of the model's release the connector reads (GH-33), and of its asset (GH-34).
/// GitHub has no asset that is a link, so `url` isn't one.
const RELEASE_FIELDS: [&str; 9] = [
    "tag",
    "name",
    "body",
    "author",
    "draft",
    "prerelease",
    "latest",
    "published_at",
    "assets",
];
const ASSET_FIELDS: [&str; 7] = [
    "kind",
    "name",
    "label",
    "content_type",
    "size",
    "digest",
    "created_at",
];

/// The fields of the model's comment the connector reads (GH-31). `reply_to` and
/// `internal` aren't, since GitHub never sets them.
const COMMENT_FIELDS: [&str; 6] = [
    "body",
    "author",
    "created_at",
    "updated_at",
    "minimized",
    "reactions",
];

/// The fields of the model's label the connector reads (GH-34).
const LABEL_FIELDS: [&str; 3] = ["name", "color", "description"];

/// The fields of the model's milestone the connector reads (GH-34). `start` isn't, since
/// GitHub has none.
const MILESTONE_FIELDS: [&str; 8] = [
    "number",
    "title",
    "description",
    "state",
    "due",
    "created_at",
    "updated_at",
    "closed_at",
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Data {
    viewer: Option<Viewer>,
    repository_owner: Option<Owner>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Viewer {
    database_id: Option<u64>,
    login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Owner {
    #[serde(rename = "__typename")]
    typename: String,
    login: String,
    database_id: Option<u64>,
    id: Option<String>,
}
