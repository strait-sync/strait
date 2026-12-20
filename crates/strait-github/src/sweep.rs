// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The GraphQL sweep of a namespace's repositories (GH-10, GH-12).
//!
//! One query per page of repositories, over `organization(login:)` or `user(login:)` by the
//! configured kind, reads the namespace's `databaseId` and each repository's own fields, and
//! the newest issue, milestone and label with each connection's `totalCount`. It never lists
//! collections: the collection listing does, after it (GH-15). It asks only for the repositories the namespace owns (`ownerAffiliations:
//! [OWNER]`, ENG-58), and drops any whose owner isn't the namespace, so a repository the
//! namespace only collaborates on is never read.

use std::time::Duration;

use bytes::Bytes;
use http::Request;
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::json;
use strait_sdk::model::{Features, ObjectFormat, ObjectKind, Origin, Repository, Visibility};
use strait_sdk::protocol::{Namespace, NamespaceKind, Outcome};
use strait_sdk::transport::Held;
use tokio::time::Instant;

use crate::client::Client;
use crate::endpoints::Endpoints;
use crate::{graphql, rest};

/// Repositories on a sweep's first page, and the most on any page (GH-11).
const PAGE_SIZE: u32 = 25;

/// How long a sweep call should take at most: a call under half of it grows the page, and
/// a `5xx` that took at least this long is a timeout (GH-11, ADR 0008).
const AIM: Duration = Duration::from_secs(5);

/// The repositories a namespace's sweep asks for a page. It starts at 25, halves after a
/// timeout, and doubles back towards 25 after a call that took under half the 5-second aim
/// (GH-11). The cursor keeps it from one sweep to the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PageSize(u32);

impl Default for PageSize {
    fn default() -> Self {
        PageSize(PAGE_SIZE)
    }
}

impl PageSize {
    /// A page size a cursor kept, within 1 to 25 repositories.
    pub(crate) fn new(size: u32) -> Self {
        PageSize(size.clamp(1, PAGE_SIZE))
    }

    pub(crate) fn get(self) -> u32 {
        self.0
    }

    /// A call at this size timed out: the next asks for half, and never for none.
    pub(crate) fn timed_out(&mut self) {
        self.0 = (self.0 / 2).max(1);
    }

    /// A call at this size answered in `elapsed`.
    pub(crate) fn answered(&mut self, elapsed: Duration) {
        if elapsed < AIM / 2 {
            self.0 = self.0.saturating_mul(2).min(PAGE_SIZE);
        }
    }
}

/// The sweep's query over a namespace field of the root, aliased `namespace` so that both
/// kinds answer in the same shape.
macro_rules! sweep_query {
    ($field:literal) => {
        concat!(
            "query Sweep($login: String!, $first: Int!, $after: String) {\n  namespace: ",
            $field,
            r#"(login: $login) {
    databaseId
    id
    repositories(first: $first, after: $after, ownerAffiliations: [OWNER], orderBy: {field: CREATED_AT, direction: ASC}) {
      pageInfo { hasNextPage endCursor }
      nodes {
        databaseId
        id
        name
        owner { login id }
        isArchived
        visibility
        pushedAt
        diskUsage
        createdAt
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
  rateLimit { cost limit remaining resetAt }
}"#
        )
    };
}

pub(crate) const ORGANIZATION_QUERY: &str = sweep_query!("organization");
pub(crate) const USER_QUERY: &str = sweep_query!("user");

/// One repository the sweep read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SweptRepository {
    pub(crate) repository: Repository,
    pub(crate) pushed_at: Option<Timestamp>,
    /// Its size in bytes, from `diskUsage` in kilobytes: Git objects only, never its LFS
    /// objects (GH-12, GIT-26).
    pub(crate) size: Option<u64>,
    /// The repository's node id, which the collection listing reads it by (GH-15).
    pub(crate) node_id: String,
    /// The issues' `totalCount`, pull requests excluded, and the newest issue's `updatedAt`
    /// (GH-13).
    pub(crate) issues: Newest,
    /// The milestones' `totalCount` and the newest milestone's `updatedAt` (GH-14).
    pub(crate) milestones: Newest,
    /// The labels' `totalCount` and the newest label's `createdAt`: labels can't be ordered
    /// by update time (GH-15).
    pub(crate) labels: Newest,
}

/// A collection's `totalCount` and its newest member's stamp.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Newest {
    pub(crate) count: u64,
    pub(crate) stamp: Option<Timestamp>,
}

/// What a sweep read: the namespace's `databaseId`, the repositories it owns, the server's
/// time when it answered the first page (GH-41), and the page size its last call left
/// (GH-11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Swept {
    pub(crate) namespace_id: u64,
    pub(crate) repositories: Vec<SweptRepository>,
    pub(crate) started: Timestamp,
    pub(crate) page: PageSize,
}

/// Sweeps every repository `namespace` owns, page by page, from the page size `page` the
/// last sweep left (GH-11).
pub(crate) async fn sweep(
    client: &Client,
    endpoints: &Endpoints,
    instance: &str,
    namespace: &Namespace,
    mut page: PageSize,
) -> Result<Swept, Outcome> {
    let mut repositories = Vec::new();
    let mut namespace_id = None;
    let mut after: Option<String> = None;
    let mut started = None;
    loop {
        let (body, date) =
            sweep_page(client, endpoints, namespace, &mut page, after.as_deref()).await?;
        if started.is_none() {
            started = Some(rest::require_server_date(date)?);
        }
        let data = parse_page(&body)?;
        if *namespace_id.get_or_insert(data.database_id) != data.database_id {
            return Err(Outcome::Incomplete {
                reason: "the namespace changed between two sweep pages".into(),
                fields: Vec::new(),
            });
        }
        let connection = data.repositories;
        for node in connection.nodes.into_iter().flatten() {
            if node.owner.id != data.id {
                tracing::warn!(
                    repository = node.database_id,
                    "a repository the namespace doesn't own isn't synced"
                );
                continue;
            }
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
                    fields: Vec::new(),
                });
            }
            (false, _) => {
                return Ok(Swept {
                    namespace_id: data.database_id,
                    repositories,
                    started: started.expect("the first page answered"),
                    page,
                });
            }
        }
    }
}

/// One sweep page after `after`, at the page size `page`, which it leaves where the next
/// page should start. A timeout, a `5xx` that came after at least the aim, is asked again
/// after the same cursor at half the page, down to one repository; a `5xx` that came at
/// once is the forge failing, never the page's size, and is the sweep's outcome (GH-11).
/// The time is the forge's alone: what the engine's pacing held the request back for, a
/// backoff after the timeout among it, is taken off.
async fn sweep_page(
    client: &Client,
    endpoints: &Endpoints,
    namespace: &Namespace,
    page: &mut PageSize,
    after: Option<&str>,
) -> Result<(Bytes, Option<Timestamp>), Outcome> {
    loop {
        let held = Held::new();
        let mut request = request(endpoints, namespace, *page, after);
        request.extensions_mut().insert(held.clone());
        let sent = Instant::now();
        let answer = graphql::execute_dated(client, request).await;
        let elapsed = sent.elapsed().saturating_sub(held.get());
        match answer {
            Ok(answer) => {
                page.answered(elapsed);
                return Ok(answer);
            }
            Err(Outcome::Unavailable) if elapsed >= AIM && page.get() > 1 => {
                page.timed_out();
                tracing::debug!(page = page.get(), "a sweep page timed out: asked at half");
            }
            Err(outcome) => return Err(outcome),
        }
    }
}

/// The GraphQL request for one sweep page.
fn request(
    endpoints: &Endpoints,
    namespace: &Namespace,
    size: PageSize,
    after: Option<&str>,
) -> Request<Bytes> {
    let query = match namespace.kind {
        NamespaceKind::Organization => ORGANIZATION_QUERY,
        NamespaceKind::User => USER_QUERY,
    };
    let variables = json!({ "login": namespace.login, "first": size.get(), "after": after });
    graphql::request(endpoints, query, variables)
}

/// One sweep page's response. A namespace that doesn't resolve is `not_found`.
pub(crate) fn parse_page(body: &[u8]) -> Result<NamespaceData, Outcome> {
    graphql::data::<Data>(body, graphql::NotFound::IsOutcome)?
        .and_then(|data| data.namespace)
        .ok_or(Outcome::NotFound)
}

#[derive(Deserialize)]
struct Data {
    namespace: Option<NamespaceData>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NamespaceData {
    database_id: u64,
    id: String,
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
    id: String,
    name: String,
    owner: Owner,
    is_archived: bool,
    visibility: String,
    pushed_at: Option<Timestamp>,
    disk_usage: Option<u64>,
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
    issues: Stamped,
    milestones: Stamped,
    labels: Stamped,
}

/// A connection's `totalCount` and its first node's stamp, ordered newest first: its
/// `updatedAt`, or for labels its `createdAt`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stamped {
    total_count: u64,
    nodes: Vec<Option<Stamp>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stamp {
    #[serde(alias = "createdAt")]
    updated_at: Timestamp,
}

impl Stamped {
    fn newest(self) -> Newest {
        Newest {
            count: self.total_count,
            stamp: self
                .nodes
                .into_iter()
                .flatten()
                .next()
                .map(|node| node.updated_at),
        }
    }
}

#[derive(Deserialize)]
struct Owner {
    login: String,
    id: String,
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
            size: self
                .disk_usage
                .map(|kilobytes| kilobytes.saturating_mul(1024)),
            node_id: self.id,
            issues: self.issues.newest(),
            milestones: self.milestones.newest(),
            labels: self.labels.newest(),
        })
    }
}
