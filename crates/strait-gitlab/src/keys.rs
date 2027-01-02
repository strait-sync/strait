// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The keys of what a replica holds, native objects among them, through GraphQL with selected
//! fields only (GL-11, GL-44): ids and update stamps, and never the content.
//!
//! A GraphQL id names its type and then the id REST gives, by which copies are known. A
//! release has none: it is known by its project and its tag.

use jiff::Timestamp;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{KeysFound, KeysIn, ObjectKey, Outcome, ReplicaKey, Unreadable};

use crate::client::Client;
use crate::projects::id_of;
use crate::read::not_found_or_no_access;

/// The largest page GitLab answers.
const PAGE_SIZE: u32 = 100;

/// Issues a page of those listed with their comments, of which GitLab looks a page up for each:
/// it took 7 seconds for 100 issues of its own, and cuts a query off after 30.
const COMMENTED_PAGE_SIZE: u32 = 50;

/// What a page says of the next.
macro_rules! page_info {
    () => {
        "pageInfo { hasNextPage endCursor }"
    };
}

/// A listing of what one project holds, by the project's id, wherever its path is now.
macro_rules! listing {
    ($connection:literal, $nodes:expr) => {
        concat!(
            "query Keys($ids: [ID!], $first: Int!, $after: String) {\n",
            "  projects(ids: $ids) { nodes {\n    held: ",
            $connection,
            " { ",
            page_info!(),
            " nodes { ",
            $nodes,
            " } }\n  } }\n}"
        )
    };
}

const ISSUES_QUERY: &str = listing!(
    "issues(first: $first, after: $after, state: all, sort: CREATED_ASC)",
    "id updatedAt"
);
const LABELS_QUERY: &str = listing!("labels(first: $first, after: $after)", "id updatedAt");
const MILESTONES_QUERY: &str = listing!(
    "milestones(first: $first, after: $after, sort: CREATED_ASC)",
    "id updatedAt"
);
const RELEASES_QUERY: &str = listing!(
    "releases(first: $first, after: $after, sort: CREATED_ASC)",
    "tagName"
);
/// Without what GitLab writes on an issue itself, when a label is added say.
const COMMENTS_QUERY: &str = listing!(
    "issues(first: $first, after: $after, state: all, sort: CREATED_ASC)",
    concat!(
        "id notes(first: 100, filter: ONLY_COMMENTS) { ",
        page_info!(),
        " nodes { id updatedAt } }"
    )
);
/// A later page of one issue's comments.
const ISSUE_COMMENTS_QUERY: &str = concat!(
    "query IssueComments($id: IssueID!, $after: String) {\n",
    "  issue(id: $id) { notes(first: 100, after: $after, filter: ONLY_COMMENTS) { ",
    page_info!(),
    " nodes { id updatedAt } } }\n}"
);

/// The key of every object of one kind, with when it was last updated, which GitLab doesn't
/// say of a release.
pub(crate) async fn list(client: &Client, arguments: KeysIn) -> Result<KeysFound, Outcome> {
    let KeysIn { kind, replica } = arguments;
    let mut keys = Vec::new();
    match kind {
        ObjectKind::Issue => {
            for issue in held::<Stamped>(client, &replica, ISSUES_QUERY, PAGE_SIZE).await? {
                keys.push(issue.key()?);
            }
        }
        ObjectKind::Milestone => {
            let milestones = held::<Stamped>(client, &replica, MILESTONES_QUERY, PAGE_SIZE);
            for milestone in milestones.await? {
                keys.push(milestone.key()?);
            }
        }
        ObjectKind::Label => {
            for label in held::<Stamped>(client, &replica, LABELS_QUERY, PAGE_SIZE).await? {
                // GitLab lists the labels of the project's groups with its own.
                if label.id.starts_with("gid://gitlab/ProjectLabel/") {
                    keys.push(label.key()?);
                }
            }
        }
        ObjectKind::Comment => {
            let size = COMMENTED_PAGE_SIZE;
            for issue in held::<Commented>(client, &replica, COMMENTS_QUERY, size).await? {
                for comment in comments(client, issue).await? {
                    keys.push(comment.key()?);
                }
            }
        }
        ObjectKind::Release => {
            let project = id_of(&replica)?;
            let releases = held::<Release>(client, &replica, RELEASES_QUERY, PAGE_SIZE).await?;
            keys.extend(releases.into_iter().map(|release| ObjectKey {
                key: format!("{project}/{}", release.tag_name),
                updated_at: None,
                number: None,
            }));
        }
        kind => return Err(Outcome::refused(format!("the keys of {kind}"))),
    }
    Ok(KeysFound {
        keys,
        relations: Vec::new(),
        incomplete: Vec::new(),
    })
}

/// Everything a listing holds of a replica, to its last page.
async fn held<T: DeserializeOwned>(
    client: &Client,
    replica: &ReplicaKey,
    query: &str,
    first: u32,
) -> Result<Vec<T>, Outcome> {
    let id = format!("gid://gitlab/Project/{}", id_of(replica)?);
    let mut held = Vec::new();
    let mut after = None;
    loop {
        let variables = json!({ "ids": [id], "first": first, "after": after });
        let data: Projects<T> = client.graphql(query, variables).await?;
        let Some(project) = data.projects.nodes.into_iter().next() else {
            // GraphQL leaves out a project the account can't see, and doesn't say why.
            return Err(match not_found_or_no_access(client, replica).await {
                Outcome::NotFound => Outcome::refused("a listing of what a replica holds"),
                outcome => outcome,
            });
        };
        let page = project.ok_or_else(cut_off)?.held.ok_or_else(cut_off)?;
        after = page.read_into(&mut held)?;
        if after.is_none() {
            return Ok(held);
        }
    }
}

/// Every comment of an issue: the page it was listed with, and those after it.
async fn comments(client: &Client, issue: Commented) -> Result<Vec<Stamped>, Outcome> {
    let mut comments = Vec::new();
    let mut after = issue.notes.ok_or_else(cut_off)?.read_into(&mut comments)?;
    while after.is_some() {
        let variables = json!({ "id": issue.id, "after": after });
        let data: IssueComments = client.graphql(ISSUE_COMMENTS_QUERY, variables).await?;
        // One deleted meanwhile is answered null: what its comments were isn't known.
        let page = data.issue.and_then(|issue| issue.notes);
        after = page.ok_or_else(cut_off)?.read_into(&mut comments)?;
    }
    Ok(comments)
}

/// A listing that stopped before its last page: never read as a shorter one.
fn cut_off() -> Outcome {
    Outcome::Incomplete {
        reason: "the listing of keys was cut off".into(),
        fields: Vec::new(),
    }
}

#[derive(Deserialize)]
struct Projects<T> {
    projects: Nodes<Option<Project<T>>>,
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize)]
struct Project<T> {
    held: Option<Connection<T>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Connection<T> {
    page_info: PageInfo,
    nodes: Vec<Option<T>>,
}

impl<T> Connection<T> {
    /// Adds the page's nodes to those before it, and says where the next one starts, if there
    /// is one.
    fn read_into(self, read: &mut Vec<T>) -> Result<Option<String>, Outcome> {
        for node in self.nodes {
            read.push(node.ok_or_else(cut_off)?);
        }
        match (self.page_info.has_next_page, self.page_info.end_cursor) {
            (false, _) => Ok(None),
            (true, None) => Err(cut_off()),
            (true, after) => Ok(after),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

/// An object by its GraphQL id.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stamped {
    id: String,
    updated_at: Timestamp,
}

impl Stamped {
    fn key(self) -> Result<ObjectKey, Outcome> {
        let id = self.id.rsplit('/').next();
        let id: u64 = id
            .and_then(|id| id.parse().ok())
            .ok_or_else(|| Outcome::from(Unreadable::MissingField { field: "id".into() }))?;
        Ok(ObjectKey {
            key: id.to_string(),
            updated_at: Some(self.updated_at),
            number: None,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Release {
    tag_name: String,
}

/// An issue with the first page of its comments.
#[derive(Deserialize)]
struct Commented {
    id: String,
    notes: Option<Connection<Stamped>>,
}

#[derive(Deserialize)]
struct IssueComments {
    issue: Option<LaterComments>,
}

#[derive(Deserialize)]
struct LaterComments {
    notes: Option<Connection<Stamped>>,
}
