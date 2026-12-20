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

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::Request;
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::json;
use strait_sdk::model::{Features, ObjectFormat, ObjectKind, Origin, Repository, Visibility};
use strait_sdk::protocol::{Namespace, NamespaceKind, Outcome};

use crate::client::Client;
use crate::endpoints::Endpoints;
use crate::{graphql, rest};

/// Repositories on a sweep's first page, and the most on any page (GH-11).
const PAGE_SIZE: u32 = 25;

/// How long a sweep call should take at most: a call under half of it grows the page
/// (GH-11, ADR 0008).
const AIM: Duration = Duration::from_secs(5);

/// The repositories a namespace's sweep asks for a page. It starts at 25, halves after a
/// timeout, and doubles back towards 25 after a call that took under half the 5-second aim
/// (GH-11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PageSize(u32);

impl Default for PageSize {
    fn default() -> Self {
        PageSize(PAGE_SIZE)
    }
}

impl PageSize {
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

/// Each namespace's page size, which the connector keeps from one sweep to the next: a
/// large organization's timeouts never shrink another's pages.
#[derive(Debug, Default)]
pub(crate) struct PageSizes(Mutex<HashMap<String, PageSize>>);

impl PageSizes {
    fn of(&self, namespace: &Namespace) -> PageSize {
        let sizes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        sizes.get(&namespace.login).copied().unwrap_or_default()
    }

    fn set(&self, namespace: &Namespace, size: PageSize) {
        let mut sizes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        sizes.insert(namespace.login.clone(), size);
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

/// What a sweep read: the namespace's `databaseId`, the repositories it owns, and the
/// server's time when it answered the first page (GH-41).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Swept {
    pub(crate) namespace_id: u64,
    pub(crate) repositories: Vec<SweptRepository>,
    pub(crate) started: Timestamp,
}

/// Sweeps every repository `namespace` owns, page by page, at the page size the namespace's
/// last calls left (GH-11).
pub(crate) async fn sweep(
    client: &Client,
    endpoints: &Endpoints,
    sizes: &PageSizes,
    instance: &str,
    namespace: &Namespace,
) -> Result<Swept, Outcome> {
    let mut repositories = Vec::new();
    let mut namespace_id = None;
    let mut after: Option<String> = None;
    let mut started = None;
    loop {
        let (body, date) = page(client, endpoints, sizes, namespace, after.as_deref()).await?;
        if started.is_none() {
            started = Some(rest::require_server_date(date)?);
        }
        let page = parse_page(&body)?;
        if *namespace_id.get_or_insert(page.database_id) != page.database_id {
            return Err(Outcome::Incomplete {
                reason: "the namespace changed between two sweep pages".into(),
                fields: Vec::new(),
            });
        }
        let connection = page.repositories;
        for node in connection.nodes.into_iter().flatten() {
            if node.owner.id != page.id {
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
                    namespace_id: page.database_id,
                    repositories,
                    started: started.expect("the first page answered"),
                });
            }
        }
    }
}

/// One sweep page after `after`. A call that times out, which the engine answers
/// `unavailable` as it does any `5xx`, is asked once more at half the page; a second
/// timeout is the sweep's outcome, and the next sweep starts at the smaller page (GH-11).
async fn page(
    client: &Client,
    endpoints: &Endpoints,
    sizes: &PageSizes,
    namespace: &Namespace,
    after: Option<&str>,
) -> Result<(Bytes, Option<Timestamp>), Outcome> {
    let mut size = sizes.of(namespace);
    let mut retried = false;
    loop {
        let sent = Instant::now();
        let request = request(endpoints, namespace, size, after);
        match graphql::execute_dated(client, request).await {
            Ok(answer) => {
                size.answered(sent.elapsed());
                sizes.set(namespace, size);
                return Ok(answer);
            }
            Err(Outcome::Unavailable) if size.get() > 1 => {
                size.timed_out();
                sizes.set(namespace, size);
                tracing::debug!(page = size.get(), "a sweep page timed out: asked at half");
                if retried {
                    return Err(Outcome::Unavailable);
                }
                retried = true;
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
            node_id: self.id,
            issues: self.issues.newest(),
            milestones: self.milestones.newest(),
            labels: self.labels.newest(),
        })
    }
}
