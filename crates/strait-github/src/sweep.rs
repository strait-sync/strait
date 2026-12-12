// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The GraphQL sweep of an organization's repositories (GH-10, GH-12).
//!
//! One query per page of repositories reads each one's own fields and the newest issue,
//! milestone and label with each connection's `totalCount`. It never lists collections.

use bytes::Bytes;
use http::{HeaderValue, Method, Request};
use http_body_util::BodyExt;
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::json;
use strait_sdk::model::{Features, ObjectFormat, ObjectKind, Origin, Repository, Visibility};
use strait_sdk::protocol::Outcome;

use crate::client::{self, Client, GRAPHQL};
use crate::endpoints::Endpoints;
use crate::outcome;

/// Repositories per sweep page (GH-11).
const PAGE_SIZE: u32 = 25;

const QUERY: &str = r#"query Sweep($org: String!, $first: Int!, $after: String) {
  organization(login: $org) {
    repositories(first: $first, after: $after, orderBy: {field: CREATED_AT, direction: ASC}) {
      pageInfo { hasNextPage endCursor }
      nodes {
        databaseId
        name
        owner { login }
        isArchived
        visibility
        pushedAt
        createdAt
        diskUsage
        defaultBranchRef { name }
        description
        homepageUrl
        isFork
        isTemplate
        parent { databaseId }
        hasIssuesEnabled
        hasWikiEnabled
        hasProjectsEnabled
        hasDiscussionsEnabled
        repositoryTopics(first: 20) { nodes { topic { name } } }
        issues(first: 1, orderBy: {field: UPDATED_AT, direction: DESC}) { totalCount nodes { updatedAt } }
        milestones(first: 1, orderBy: {field: UPDATED_AT, direction: DESC}) { totalCount nodes { updatedAt } }
        labels(first: 1, orderBy: {field: CREATED_AT, direction: DESC}) { totalCount nodes { createdAt } }
      }
    }
  }
}"#;

/// One repository the sweep read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SweptRepository {
    pub(crate) repository: Repository,
    pub(crate) pushed_at: Option<Timestamp>,
}

/// Sweeps every repository of `organization`, page by page.
pub(crate) async fn sweep(
    client: &Client,
    endpoints: &Endpoints,
    instance: &str,
    organization: &str,
) -> Result<Vec<SweptRepository>, Outcome> {
    let mut repositories = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let page = page(client, endpoints, organization, after.as_deref()).await?;
        let connection = page.repositories;
        for node in connection.nodes.into_iter().flatten() {
            if let Some(swept) = node.into_swept(instance) {
                repositories.push(swept);
            }
        }
        match (
            connection.page_info.has_next_page,
            connection.page_info.end_cursor,
        ) {
            (true, Some(cursor)) => after = Some(cursor),
            (true, None) => {
                return Err(Outcome::Incomplete {
                    reason: "a sweep page has a next page and no cursor".into(),
                });
            }
            (false, _) => return Ok(repositories),
        }
    }
}

/// The GraphQL request for one sweep page. Every GraphQL call sends
/// `X-Github-Next-Global-ID: 1` (GH-5).
pub(crate) fn request(
    endpoints: &Endpoints,
    organization: &str,
    after: Option<&str>,
) -> Request<Bytes> {
    let body = json!({
        "query": QUERY,
        "variables": { "org": organization, "first": PAGE_SIZE, "after": after },
    });
    let mut request = Request::builder()
        .method(Method::POST)
        .uri(endpoints.graphql.as_str())
        .header(http::header::CONTENT_TYPE, "application/json")
        .header("x-github-next-global-id", HeaderValue::from_static("1"))
        .body(Bytes::from(body.to_string()))
        .expect("a valid GraphQL request");
    request.extensions_mut().insert(GRAPHQL);
    request
}

async fn page(
    client: &Client,
    endpoints: &Endpoints,
    organization: &str,
    after: Option<&str>,
) -> Result<OrganizationData, Outcome> {
    let response = client
        .octocrab
        .execute(request(endpoints, organization, after))
        .await
        .map_err(client::outcome_of)?;
    let (parts, body) = response.into_parts();
    if !parts.status.is_success() {
        return Err(outcome::from_status(parts.status, &parts.headers));
    }
    let body = body
        .collect()
        .await
        .map_err(|_| Outcome::ProtocolError {
            detail: "a sweep response's body can't be read".into(),
        })?
        .to_bytes();
    parse_page(&body)
}

/// One sweep page's response.
pub(crate) fn parse_page(body: &[u8]) -> Result<OrganizationData, Outcome> {
    let envelope: Envelope =
        serde_json::from_slice(body).map_err(|error| Outcome::ProtocolError {
            // Where, never serde's message, which quotes the forge's values (ADR 0016).
            detail: format!(
                "a sweep response doesn't decode ({:?} at line {}, column {})",
                error.classify(),
                error.line(),
                error.column()
            ),
        })?;
    if envelope
        .errors
        .iter()
        .any(|error| error.kind.as_deref() == Some("NOT_FOUND"))
    {
        return Err(Outcome::NotFound);
    }
    if !envelope.errors.is_empty() {
        // A partial page is never reported as if it were whole (GH-36).
        return Err(Outcome::Incomplete {
            reason: "the sweep answered GraphQL errors".into(),
        });
    }
    envelope
        .data
        .and_then(|data| data.organization)
        .ok_or(Outcome::NotFound)
}

#[derive(Deserialize)]
struct Envelope {
    data: Option<Data>,
    #[serde(default)]
    errors: Vec<GraphqlError>,
}

#[derive(Deserialize)]
struct GraphqlError {
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct Data {
    organization: Option<OrganizationData>,
}

#[derive(Deserialize)]
pub(crate) struct OrganizationData {
    repositories: Connection,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Connection {
    page_info: PageInfo,
    nodes: Vec<Option<Node>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Node {
    database_id: Option<u64>,
    name: String,
    owner: Login,
    is_archived: bool,
    visibility: String,
    pushed_at: Option<Timestamp>,
    created_at: Timestamp,
    default_branch_ref: Option<Name>,
    description: Option<String>,
    homepage_url: Option<String>,
    is_template: bool,
    parent: Option<Parent>,
    has_issues_enabled: bool,
    has_wiki_enabled: bool,
    has_projects_enabled: bool,
    has_discussions_enabled: bool,
    repository_topics: Topics,
}

#[derive(Deserialize)]
struct Login {
    login: String,
}

#[derive(Deserialize)]
struct Name {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Parent {
    database_id: Option<u64>,
}

#[derive(Deserialize)]
struct Topics {
    nodes: Vec<TopicNode>,
}

#[derive(Deserialize)]
struct TopicNode {
    topic: Name,
}

impl Node {
    /// The repository's snapshot. A repository whose visibility the model can't express
    /// isn't emitted: visibility is fail-closed (ENG-40).
    fn into_swept(self, instance: &str) -> Option<SweptRepository> {
        let origin = |id: u64| Origin {
            instance: instance.to_string(),
            kind: ObjectKind::Repository,
            key: id.to_string(),
        };
        let visibility = match self.visibility.as_str() {
            "PUBLIC" => Visibility::Public,
            "INTERNAL" => Visibility::Internal,
            "PRIVATE" => Visibility::Private,
            _ => {
                tracing::warn!(
                    repository = self.database_id,
                    "a repository with an unknown visibility isn't synced"
                );
                return None;
            }
        };
        let repository = Repository {
            origin: origin(self.database_id?),
            owner: self.owner.login,
            name: self.name,
            visibility,
            default_branch: self.default_branch_ref.map(|branch| branch.name),
            archived: self.is_archived,
            template: self.is_template,
            fork_of: self
                .parent
                .and_then(|parent| parent.database_id)
                .map(origin),
            topics: self
                .repository_topics
                .nodes
                .into_iter()
                .map(|node| node.topic.name)
                .collect(),
            description: self.description.filter(|text| !text.is_empty()),
            homepage: self.homepage_url.filter(|url| !url.is_empty()),
            features: Features {
                issues: self.has_issues_enabled,
                wiki: self.has_wiki_enabled,
                projects: self.has_projects_enabled,
                discussions: self.has_discussions_enabled,
            },
            // GitHub hosts SHA-1 repositories only.
            object_format: ObjectFormat::Sha1,
            created_at: self.created_at,
        };
        Some(SweptRepository {
            repository,
            pushed_at: self.pushed_at,
        })
    }
}
