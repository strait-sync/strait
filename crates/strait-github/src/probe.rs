// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The probe of a source namespace (GH-9): the account the credential resolves to with when
//! its token expires, and the namespace answering to the configured login with its kind,
//! `databaseId` and node id. The connector reports; the engine refuses, but for a token of
//! a kind Strait doesn't take, which only GitHub's answer tells.
//!
//! A token's user is the query's `viewer`. A GitHub App's is its bot, which says nothing of
//! whose account the App is installed on: an installation reaches the repositories of that
//! account alone, so the owner of one says it.

use http::HeaderMap;
use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use serde::Deserialize;
use serde_json::json;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{
    Account, Namespace, NamespaceKind, Outcome, Probe, ProbedNamespace, Readable,
};
use strait_sdk::request::url_with_segments;

use crate::client::Client;
use crate::endpoints::Endpoints;
use crate::{graphql, rest};

/// `repositoryOwner(login:)` answers for a user and an organization alike, so a login
/// configured as the wrong kind is told apart from one that doesn't resolve.
macro_rules! query {
    ($viewer:literal) => {
        concat!(
            "query Probe($login: String!) {",
            $viewer,
            "
  repositoryOwner(login: $login) {
    __typename
    login
    ... on User { databaseId id }
    ... on Organization { databaseId id }
  }
  rateLimit { cost limit remaining resetAt }
}"
        )
    };
}

/// The query of a token's probe, and of an App's.
pub(crate) const QUERY: &str = query!("\n  viewer { databaseId login }");
pub(crate) const APP_QUERY: &str = query!("");

/// The scopes of a classic personal access token or of an OAuth token, which GitHub gives on
/// every answer to one, empty when it has none. Fine-grained tokens have permissions
/// instead, and no such header.
const CLASSIC_SCOPES: &str = "x-oauth-scopes";

/// When a personal access token expires (ADR 0010).
const EXPIRATION: &str = "github-authentication-token-expiration";

/// Probes with a fine-grained personal access token. A classic one is refused: its scopes
/// reach every organization its user belongs to (GH-7, ADR 0010).
pub(crate) async fn with_token(
    client: &Client,
    endpoints: &Endpoints,
    namespace: &Namespace,
) -> Result<Probe, Outcome> {
    let (body, headers) = ask(client, endpoints, QUERY, namespace).await?;
    if headers.contains_key(CLASSIC_SCOPES) {
        return Err(Outcome::refused("a fine-grained personal access token"));
    }
    let data = decode(&body)?;
    let viewer = data.viewer.ok_or_else(|| graphql::missing("viewer"))?;
    let account = Account {
        id: viewer
            .database_id
            .ok_or_else(|| graphql::missing("viewer.databaseId"))?,
        login: viewer.login,
    };
    probed(account, data.repository_owner, expiration(&headers))
}

/// Probes with a GitHub App's installation token, whose expiry the engine reads itself, in
/// the answer that gave it (PROTO-23). Of an installation that reaches no repository, nothing
/// says whose account it is on. An organization is read whoever's it is, so its App is taken
/// for the organization's own; a user's own repositories are read by an App on their account
/// alone (ADR 0017), so there it is refused.
pub(crate) async fn with_app(
    client: &Client,
    endpoints: &Endpoints,
    namespace: &Namespace,
) -> Result<Probe, Outcome> {
    let (body, _) = ask(client, endpoints, APP_QUERY, namespace).await?;
    let data = decode(&body)?;
    // The repositories the installation reaches, one of them.
    let mut url = url_with_segments(&endpoints.api, ["installation", "repositories"]);
    url.set_query(Some("per_page=1"));
    let reached = rest::get(client, url.as_str()).await?;
    let reached: Installation = rest::decode(&reached.body)?;
    let owner = reached.repositories.into_iter().next().map(|one| one.owner);
    let account = match (owner, &data.repository_owner) {
        (Some(owner), _) => Account {
            id: owner.id,
            login: owner.login,
        },
        (None, Some(owner)) if namespace.kind == NamespaceKind::Organization => Account {
            id: owner
                .database_id
                .ok_or_else(|| graphql::missing("repositoryOwner.databaseId"))?,
            login: owner.login.clone(),
        },
        (None, _) => {
            return Err(Outcome::refused(
                "a repository that the GitHub App's installation can read",
            ));
        }
    };
    probed(account, data.repository_owner, None)
}

async fn ask(
    client: &Client,
    endpoints: &Endpoints,
    query: &str,
    namespace: &Namespace,
) -> Result<(bytes::Bytes, HeaderMap), Outcome> {
    let variables = json!({ "login": namespace.login });
    graphql::execute_whole(client, graphql::request(endpoints, query, variables)).await
}

/// When a token expires, as GitHub's header says, `2027-01-09 21:40:57 UTC` or with an
/// offset in place of `UTC`: none for one that doesn't expire, which has no such header
/// (ADR 0010).
fn expiration(headers: &HeaderMap) -> Option<Timestamp> {
    let value = headers.get(EXPIRATION)?.to_str().ok()?.trim();
    match value.strip_suffix(" UTC") {
        Some(utc) => {
            let at: DateTime = utc.parse().ok()?;
            Some(at.to_zoned(TimeZone::UTC).ok()?.timestamp())
        }
        None => Timestamp::strptime("%Y-%m-%d %H:%M:%S %z", value).ok(),
    }
}

fn decode(body: &[u8]) -> Result<Data, Outcome> {
    // An unknown login answers `null`, with or without a `NOT_FOUND` error: no namespace.
    graphql::data(body, graphql::NotFound::IsNull)?.ok_or_else(|| graphql::missing("data"))
}

/// What the probe reports of `account` and of the namespace's `owner`.
fn probed(
    account: Account,
    owner: Option<Owner>,
    expires_at: Option<Timestamp>,
) -> Result<Probe, Outcome> {
    let namespace = match owner {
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
        expires_at,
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

#[derive(Deserialize)]
struct Installation {
    repositories: Vec<Reached>,
}

#[derive(Deserialize)]
struct Reached {
    owner: RepositoryOwner,
}

#[derive(Deserialize)]
struct RepositoryOwner {
    id: u64,
    login: String,
}
