// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reading relations (GH-19).
//!
//! No relation change moves an issue's `updatedAt`, so every issue read reads its relations
//! again, and so does a probe's for the issues it named (GH-16), and the reconciliation pass
//! as it lists them ([`crate::keys`], GH-24). One GraphQL query reads 100
//! issues by their node ids: the parent, the original of a duplicate, what blocks the issue
//! and what it relates to. `blocking` and `subIssues` are the reverse views of relations the
//! issue at the other end is read for, so they aren't asked for (ADR 0004). A connection past
//! its first 100 is read to its end before the issue is reported: one cut off leaves the
//! issue incomplete, never with fewer relations (GH-36).

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::json;
use strait_sdk::model::{ObjectKind, Origin, Relation, RelationKind};
use strait_sdk::protocol::{
    Cursor, IncompleteObject, IssueRelations, List, Listed, Outcome, RelationEnd, RepositoryPath,
};

use crate::client::Client;
use crate::endpoints::Endpoints;
use crate::issues::origin;
use crate::page::{self, PageSize};
use crate::{WHOLE_LISTING, graphql};

/// Issues per call (GH-19): a call that times out is asked again for half (ADR 0008).
const BATCH: u32 = 100;

/// What an issue whose relations weren't read is missing.
pub(crate) const FIELD: &str = "relations";

/// Why an issue GitHub answered an error for is incomplete.
pub(crate) const UNREAD: &str = "GitHub answered an error for its relations";

/// An issue at the other end of a relation, by the id its origin carries: `databaseId` is a
/// 32-bit integer, which issue ids have outgrown.
macro_rules! end {
    () => {
        "fullDatabaseId number repository { databaseId name owner { login } }"
    };
}

/// What an [`IssueNode`] is read from: an issue's id, and the first page of its relations.
macro_rules! relation_fields {
    () => {
        concat!(
            "fullDatabaseId\n      parent { ",
            $crate::relations::end!(),
            " }\n      duplicateOf { ",
            $crate::relations::end!(),
            " }\n      blockedBy(first: 100) { pageInfo { hasNextPage endCursor } nodes { ",
            $crate::relations::end!(),
            " } }\n      relatesTo(first: 100) { pageInfo { hasNextPage endCursor } nodes { ",
            $crate::relations::end!(),
            " } }"
        )
    };
}

pub(crate) use {end, relation_fields};

pub(crate) const RELATIONS_QUERY: &str = concat!(
    "query Relations($ids: [ID!]!) {\n  nodes(ids: $ids) {\n    ... on Issue {\n      ",
    relation_fields!(),
    "\n    }\n  }\n  rateLimit { cost limit remaining resetAt }\n}"
);

/// The query for a later page of one connection of one issue.
macro_rules! page_query {
    ($field:literal) => {
        concat!(
            "query RelationPage($id: ID!, $after: String) {\n  node(id: $id) {\n    ... on Issue {\n      connection: ",
            $field,
            "(first: 100, after: $after) { pageInfo { hasNextPage endCursor } nodes { ",
            end!(),
            " } }\n    }\n  }\n  rateLimit { cost limit remaining resetAt }\n}"
        )
    };
}

const BLOCKED_BY_PAGE_QUERY: &str = page_query!("blockedBy");
const RELATES_TO_PAGE_QUERY: &str = page_query!("relatesTo");

/// What a read of one issue's relations found.
#[derive(Debug)]
pub(crate) enum Reading {
    /// All of them.
    Whole(IssueRelations),
    /// Not all of them, and why: the issue isn't propagated (GH-36).
    Partial { issue: Origin, reason: String },
    /// An error in place of the issue: which one it is, and whether it exists, isn't known.
    Unread,
    /// GitHub answers no issue at that node id: deleted, or out of the token's reach.
    Gone,
}

/// The relations of the issues with these node ids, one reading for each, in their order. A
/// transient or unreadable answer is the outcome of the whole read.
pub(crate) async fn of_issues(
    client: &Client,
    endpoints: &Endpoints,
    instance: &str,
    node_ids: &[&str],
) -> Result<Vec<Reading>, Outcome> {
    let mut read = Vec::with_capacity(node_ids.len());
    let mut page = PageSize::full(BATCH);
    while read.len() < node_ids.len() {
        let left = &node_ids[read.len()..];
        // What the last call asked for, which is the one that answered.
        let mut batch = left;
        let (body, _) = page::sized(client, &mut page, |size| {
            batch = &left[..left.len().min(size as usize)];
            graphql::request(endpoints, RELATIONS_QUERY, json!({ "ids": batch }))
        })
        .await?;
        let (data, unread) = graphql::nodes::<NodesData>(&body)?;
        if data.nodes.len() != batch.len() {
            return Err(Outcome::Incomplete {
                reason: "the relation read answered another number of issues".into(),
                fields: vec![FIELD.into()],
            });
        }
        for (place, (node, node_id)) in data.nodes.into_iter().zip(batch).enumerate() {
            read.push(match node {
                None if unread.contains(&place) => Reading::Unread,
                None => Reading::Gone,
                Some(node) if unread.contains(&place) => Reading::Partial {
                    issue: origin(instance, node.full_database_id),
                    reason: UNREAD.into(),
                },
                Some(node) => whole(client, endpoints, instance, node_id, node).await?,
            });
        }
    }
    Ok(read)
}

/// The relations of the issues a probe named, on their own (GH-16). One deleted since is
/// left out. One GitHub answered an error for, and nothing else, can't be named in the answer,
/// so it is the outcome of the read, which is made again.
pub(crate) async fn list(
    client: &Client,
    endpoints: &Endpoints,
    instance: &str,
    arguments: List,
) -> Result<Listed, Outcome> {
    let node_ids: Vec<&str> = arguments.issues.iter().map(String::as_str).collect();
    let mut listed = Listed {
        snapshots: Vec::new(),
        relations: Vec::new(),
        incomplete: Vec::new(),
        cursor: Cursor(WHOLE_LISTING.to_string()),
    };
    for reading in of_issues(client, endpoints, instance, &node_ids).await? {
        match reading {
            Reading::Whole(relations) => listed.relations.push(relations),
            Reading::Partial { issue, reason } => listed.incomplete.push(IncompleteObject {
                origin: issue,
                fields: vec![FIELD.into()],
                reason,
            }),
            Reading::Unread => {
                return Err(Outcome::Incomplete {
                    reason: UNREAD.into(),
                    fields: vec![FIELD.into()],
                });
            }
            Reading::Gone => {}
        }
    }
    Ok(listed)
}

/// Every relation of one issue, its connections read to their end.
pub(crate) async fn whole(
    client: &Client,
    endpoints: &Endpoints,
    instance: &str,
    node_id: &str,
    node: IssueNode,
) -> Result<Reading, Outcome> {
    let issue = origin(instance, node.full_database_id);
    let mut blocked_by = node.blocked_by;
    let mut relates_to = node.relates_to;
    for (connection, query) in [
        (&mut blocked_by, BLOCKED_BY_PAGE_QUERY),
        (&mut relates_to, RELATES_TO_PAGE_QUERY),
    ] {
        match read_to_end(client, endpoints, node_id, connection, query).await {
            Ok(()) => {}
            Err(
                outcome @ (Outcome::RateLimited { .. }
                | Outcome::Unavailable
                | Outcome::UnreadableResponse { .. }),
            ) => return Err(outcome),
            Err(outcome) => {
                return Ok(Reading::Partial {
                    issue,
                    reason: outcome.to_string(),
                });
            }
        }
    }
    let named = node
        .parent
        .into_iter()
        .map(|end| (RelationKind::Parent, end))
        .chain(
            node.duplicate_of
                .into_iter()
                .map(|end| (RelationKind::DuplicateOf, end)),
        )
        .chain(blocked_by.ends().map(|end| (RelationKind::Blocks, end)))
        .chain(relates_to.ends().map(|end| (RelationKind::RelatesTo, end)));
    // Each once: a connection that moves while it is paged can show one on two pages.
    let mut seen = BTreeSet::new();
    let mut relations = Vec::new();
    let mut ends = BTreeMap::new();
    for (kind, end) in named {
        if !seen.insert((kind, end.full_database_id)) {
            continue;
        }
        let there = origin(instance, end.full_database_id);
        relations.push(match kind {
            // Read from the blocked side (GH-19).
            RelationKind::Blocks => Relation::between(kind, there, issue.clone()),
            _ => Relation::between(kind, issue.clone(), there),
        });
        ends.insert(end.full_database_id, end.into_end(instance));
    }
    Ok(Reading::Whole(IssueRelations {
        issue,
        relations,
        ends: ends.into_values().collect(),
    }))
}

/// Reads a connection's pages past the first into it (GH-19).
async fn read_to_end(
    client: &Client,
    endpoints: &Endpoints,
    node_id: &str,
    connection: &mut Connection,
    query: &str,
) -> Result<(), Outcome> {
    while connection.page_info.has_next_page {
        let after = connection.page_info.end_cursor.take().ok_or_else(cut_off)?;
        let request = graphql::request(endpoints, query, json!({ "id": node_id, "after": after }));
        let body = graphql::execute(client, request).await?;
        let next = graphql::data::<NodeData>(&body, graphql::NotFound::IsNull)?
            .and_then(|data| data.node)
            .ok_or_else(cut_off)?
            .connection;
        connection.nodes.extend(next.nodes);
        connection.page_info = next.page_info;
    }
    Ok(())
}

/// A connection that stopped before its last page: never read as a shorter one (GH-36).
fn cut_off() -> Outcome {
    Outcome::Incomplete {
        reason: "a relation's connection was cut off mid-pagination".into(),
        fields: vec![FIELD.into()],
    }
}

/// A `BigInt`, which GraphQL answers as a string.
fn big_int<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    String::deserialize(deserializer)?
        .parse()
        .map_err(serde::de::Error::custom)
}

#[derive(Deserialize)]
struct NodesData {
    nodes: Vec<Option<IssueNode>>,
}

#[derive(Deserialize)]
struct NodeData {
    node: Option<PageNode>,
}

#[derive(Deserialize)]
struct PageNode {
    connection: Connection,
}

/// An issue with the first page of its relations, as [`relation_fields`] asks for them.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IssueNode {
    #[serde(deserialize_with = "big_int")]
    pub(crate) full_database_id: u64,
    parent: Option<End>,
    duplicate_of: Option<End>,
    blocked_by: Connection,
    relates_to: Connection,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Connection {
    page_info: PageInfo,
    nodes: Vec<Option<End>>,
}

impl Connection {
    /// The issues it holds. One the token can't read is answered `null`: a relation nothing
    /// is known of but that it exists, which no copy can show.
    fn ends(self) -> impl Iterator<Item = End> {
        self.nodes.into_iter().flatten()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct End {
    #[serde(deserialize_with = "big_int")]
    full_database_id: u64,
    number: u64,
    repository: EndRepository,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EndRepository {
    database_id: u64,
    name: String,
    owner: Owner,
}

#[derive(Deserialize)]
struct Owner {
    login: String,
}

impl End {
    fn into_end(self, instance: &str) -> RelationEnd {
        RelationEnd {
            origin: origin(instance, self.full_database_id),
            repository: Origin {
                instance: instance.to_string(),
                kind: ObjectKind::Repository,
                key: self.repository.database_id.to_string(),
            },
            path: RepositoryPath {
                owner: self.repository.owner.login,
                name: self.repository.name,
            },
            number: self.number,
        }
    }
}
