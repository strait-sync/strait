// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The collection listing (GH-15).
//!
//! Labels and releases can't be ordered by update time, so the sweep can't see an edit to
//! one. Every cycle, after the sweep, one GraphQL query per 25 repositories reads, by
//! their node ids, the first 100 labels' and releases' `updatedAt` and each collection's
//! `totalCount`. At the collection-listing cadence, which the engine keeps (ENG-10), the
//! labels and releases past the first 100 are read too, a page of 100 a query.
//!
//! Labels are listed oldest first, so a label created later joins the last page and the
//! first 100 stay the first 100 until one of them is deleted. Releases are listed newest
//! first, since the ones people edit are the last ones. GitHub orders them by a date a
//! publication can move back, to its tag's commit: the count, and the tags the engine sees,
//! find those (ADR 0008).

use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::Deserialize;
use serde_json::json;
use strait_sdk::protocol::Outcome;

use crate::client::Client;
use crate::endpoints::Endpoints;
use crate::graphql;
use crate::sweep::{Newest, SweptRepository};

/// Repositories per collection-listing query (GH-15).
const BATCH: usize = 25;

pub(crate) const COLLECTIONS_QUERY: &str = r#"query Collections($ids: [ID!]!) {
  nodes(ids: $ids) {
    ... on Repository {
      databaseId
      labels(first: 100, orderBy: {field: CREATED_AT, direction: ASC}) { pageInfo { hasNextPage endCursor } nodes { updatedAt } }
      releases(first: 100, orderBy: {field: CREATED_AT, direction: DESC}) { totalCount pageInfo { hasNextPage endCursor } nodes { updatedAt } }
    }
  }
  rateLimit { cost limit remaining resetAt }
}"#;

pub(crate) const LABEL_PAGE_QUERY: &str = r#"query LabelPage($id: ID!, $after: String) {
  node(id: $id) {
    ... on Repository {
      labels(first: 100, after: $after, orderBy: {field: CREATED_AT, direction: ASC}) { pageInfo { hasNextPage endCursor } nodes { updatedAt } }
    }
  }
  rateLimit { cost limit remaining resetAt }
}"#;

pub(crate) const RELEASE_PAGE_QUERY: &str = r#"query ReleasePage($id: ID!, $after: String) {
  node(id: $id) {
    ... on Repository {
      releases(first: 100, after: $after, orderBy: {field: CREATED_AT, direction: DESC}) { pageInfo { hasNextPage endCursor } nodes { updatedAt } }
    }
  }
  rateLimit { cost limit remaining resetAt }
}"#;

/// What the collection listing read of one repository.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Collections {
    /// The newest `updatedAt` among its first 100 labels.
    pub(crate) labels_edited: Option<Timestamp>,
    /// The newest `updatedAt` among the labels past the first 100: `None` when they weren't
    /// listed this cycle, `Some(None)` when there are none.
    pub(crate) labels_edited_beyond: Option<Option<Timestamp>>,
    /// The releases' `totalCount` and the newest `updatedAt` among the first 100.
    pub(crate) releases: Newest,
    /// The newest `updatedAt` among the releases past the first 100, as for labels.
    pub(crate) releases_edited_beyond: Option<Option<Timestamp>>,
}

/// Lists the collections of every swept repository, by its `databaseId`; with `beyond`,
/// the labels and releases past the first 100 too. A repository gone since the sweep is left out.
pub(crate) async fn list(
    client: &Client,
    endpoints: &Endpoints,
    repositories: &[SweptRepository],
    beyond: bool,
) -> Result<BTreeMap<String, Collections>, Outcome> {
    let mut listed = BTreeMap::new();
    for batch in repositories.chunks(BATCH) {
        let ids: Vec<&str> = batch.iter().map(|swept| swept.node_id.as_str()).collect();
        let request = graphql::request(endpoints, COLLECTIONS_QUERY, json!({ "ids": ids }));
        let body = graphql::execute(client, request).await?;
        let data = graphql::data::<NodesData>(&body, graphql::NotFound::IsNull)?
            .ok_or_else(|| graphql::missing("nodes"))?;
        for (node, swept) in data.nodes.into_iter().zip(batch) {
            // A repository deleted since the sweep answers `null`: the next sweep reports it.
            let Some(node) = node else { continue };
            let key = node.database_id.to_string();
            if key != swept.repository.origin.key {
                return Err(Outcome::Incomplete {
                    reason: "the collection listing answered another repository".into(),
                    fields: vec!["labels".into()],
                });
            }
            let mut collections = Collections {
                labels_edited: newest(&node.labels.nodes),
                labels_edited_beyond: None,
                releases: Newest {
                    count: node.releases.total_count,
                    stamp: newest(&node.releases.page.nodes),
                },
                releases_edited_beyond: None,
            };
            if beyond {
                let past = |collection, first| {
                    newest_beyond(client, endpoints, &swept.node_id, collection, first)
                };
                collections.labels_edited_beyond =
                    Some(past(Collection::Labels, node.labels.page_info).await?);
                collections.releases_edited_beyond =
                    Some(past(Collection::Releases, node.releases.page.page_info).await?);
            }
            listed.insert(key, collections);
        }
    }
    Ok(listed)
}

/// A collection that is read past its first page.
#[derive(Debug, Clone, Copy)]
enum Collection {
    Labels,
    Releases,
}

/// The newest `updatedAt` among a repository's labels or releases past the first page,
/// which ended at `first`, page by page.
async fn newest_beyond(
    client: &Client,
    endpoints: &Endpoints,
    node_id: &str,
    collection: Collection,
    first: PageInfo,
) -> Result<Option<Timestamp>, Outcome> {
    let query = match collection {
        Collection::Labels => LABEL_PAGE_QUERY,
        Collection::Releases => RELEASE_PAGE_QUERY,
    };
    let mut last = first;
    let mut newest_seen = None;
    loop {
        let after = match (last.has_next_page, last.end_cursor) {
            (true, Some(cursor)) => cursor,
            (true, None) => return Err(cut_off(collection)),
            (false, _) => return Ok(newest_seen),
        };
        let variables = json!({ "id": node_id, "after": after });
        let request = graphql::request(endpoints, query, variables);
        let body = graphql::execute(client, request).await?;
        let page = graphql::data::<NodeData>(&body, graphql::NotFound::IsNull)?
            .and_then(|data| data.node)
            .and_then(|node| node.labels.or(node.releases))
            .ok_or_else(|| cut_off(collection))?;
        newest_seen = newest_seen.max(newest(&page.nodes));
        last = page.page_info;
    }
}

fn newest(nodes: &[Option<UpdatedAt>]) -> Option<Timestamp> {
    nodes.iter().flatten().map(|node| node.updated_at).max()
}

/// A listing that stopped before its last page: never read as a shorter one (GH-36).
fn cut_off(collection: Collection) -> Outcome {
    let field = match collection {
        Collection::Labels => "labels",
        Collection::Releases => "releases",
    };
    Outcome::Incomplete {
        reason: "the collection listing was cut off mid-pagination".into(),
        fields: vec![field.into()],
    }
}

#[derive(Deserialize)]
struct NodesData {
    nodes: Vec<Option<RepositoryNode>>,
}

#[derive(Deserialize)]
struct NodeData {
    node: Option<PageNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RepositoryNode {
    database_id: u64,
    labels: Page,
    releases: Releases,
}

/// A later page, of the one collection its query names.
#[derive(Deserialize)]
struct PageNode {
    labels: Option<Page>,
    releases: Option<Page>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    page_info: PageInfo,
    nodes: Vec<Option<UpdatedAt>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Releases {
    total_count: u64,
    #[serde(flatten)]
    page: Page,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdatedAt {
    updated_at: Timestamp,
}
