// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reading issues (GH-18, GH-29, GH-30, GH-36).
//!
//! A delta read is `GET /repos/{o}/{r}/issues?since=…&state=all&sort=updated`, every page;
//! items carrying `pull_request` are dropped, since pull requests are rollout step 2. The
//! listing doesn't carry `closed_by`, so each closed issue is read once more on its own,
//! and each issue's comments are read in one paginated call, which an issue with none
//! skips (GH-18). The relations of every issue listed are read again with it, since changing
//! one moves no issue's `updated_at` (GH-19). The labels the issues carry are reported whole
//! after them, each once, so that an edit an issue read reveals reaches the replica in the same
//! pass (GH-20). A field the connector failed to read makes the issue incomplete, never an
//! empty value.

use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use strait_sdk::model::{
    Actor, CloseReason, Dialect, Issue, IssueState, LockReason, Markdown, MilestoneReference,
    ObjectKind, Origin, Snapshot,
};
use strait_sdk::protocol::{
    Cursor, CursorNow, IncompleteObject, IssueRelations, List, Listed, Outcome, Read, ReadObject,
    RepositoryPath,
};
use strait_sdk::request::{url_with_segments, with_query};
use url::Url;

use crate::actor::RestUser;
use crate::client::Client;
use crate::comments::{self, OfIssue};
use crate::endpoints::Endpoints;
use crate::labels::RestLabel;
use crate::reactions::RestReactions;
use crate::relations::{self, Reading};
use crate::{missing, outcome, rest};

/// Issues per page, GitHub's most.
const PER_PAGE: &str = "100";

/// The cursor of one repository's issues: positions only, never a text (ST-14). `since` is
/// the server's time when the last read started, never the local clock (GH-41); the next
/// delta read asks for issues updated at or after it, so windows overlap with inclusive
/// bounds and an issue updated in the second the last read started is read again.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct IssueCursor {
    version: u32,
    since: Option<Timestamp>,
    /// Whether the reads up to it read relations. A cursor from before they were isn't read
    /// from: every issue is read again, once (GH-19).
    #[serde(default)]
    relations: bool,
}

const CURSOR_VERSION: u32 = 1;

impl IssueCursor {
    fn decode(blob: Option<&Cursor>) -> Result<Self, Outcome> {
        let Some(Cursor(text)) = blob else {
            return Ok(IssueCursor {
                version: CURSOR_VERSION,
                since: None,
                relations: true,
            });
        };
        match serde_json::from_str::<IssueCursor>(text) {
            Ok(cursor) if cursor.version == CURSOR_VERSION => Ok(cursor),
            _ => Err(Outcome::CursorUnusable),
        }
    }

    fn encode(&self) -> Cursor {
        Cursor(serde_json::to_string(self).expect("a cursor always serializes"))
    }
}

/// The delta read of one repository's issues, from the cursor's window, or all of them.
pub(crate) async fn list(
    client: &Client,
    endpoints: &Endpoints,
    instance: &str,
    arguments: List,
) -> Result<Listed, Outcome> {
    if arguments.kind != ObjectKind::Issue {
        return Err(Outcome::refused(format!("a listing of {}", arguments.kind)));
    }
    let cursor = IssueCursor::decode(arguments.cursor.as_ref())?;
    let mut url = issues_url(endpoints, &arguments.path);
    for (name, value) in [
        ("state", "all"),
        ("sort", "updated"),
        ("direction", "asc"),
        ("per_page", PER_PAGE),
    ] {
        url = with_query(url, name, value);
    }
    if let Some(since) = cursor.since.filter(|_| cursor.relations) {
        url = with_query(url, "since", &since.to_string());
    }
    let listing: rest::Listing<RestIssue> = rest::all_pages(client, url.as_str(), "issues").await?;

    let next = IssueCursor {
        version: CURSOR_VERSION,
        since: Some(listing.date),
        relations: true,
    };
    let mut listed = Listed {
        snapshots: Vec::new(),
        relations: Vec::new(),
        incomplete: Vec::new(),
        cursor: next.encode(),
    };
    // Pull requests are rollout step 2 (GH-18, SCOPE-23).
    let issues: Vec<RestIssue> = listing
        .items
        .into_iter()
        .filter(|item| item.pull_request.is_none())
        .collect();
    let mut relations = read_relations(client, endpoints, instance, &issues).await?;
    // The labels the issues carry, each once, by id (GH-20).
    let mut labels = BTreeMap::new();
    for item in issues {
        let relations = match relations
            .remove(&item.id)
            .unwrap_or(Err("no node id".into()))
        {
            Ok(relations) => relations,
            Err(reason) => {
                listed
                    .incomplete
                    .push(without_relations(instance, item.id, reason));
                continue;
            }
        };
        let closed_by = if item.state == "closed" {
            match closer(client, endpoints, &arguments.path, item.number, item.id).await {
                Ok(closed_by) => closed_by,
                Err(outcome @ (Outcome::RateLimited { .. } | Outcome::Unavailable)) => {
                    return Err(outcome);
                }
                Err(outcome) => {
                    listed.incomplete.push(IncompleteObject {
                        origin: origin(instance, item.id),
                        fields: vec!["closed_by".into()],
                        reason: outcome.to_string(),
                    });
                    continue;
                }
            }
        } else {
            None
        };
        let commented = item.comments.is_some_and(|comments| comments > 0);
        let carried = item.labels.clone();
        let issue = match item.into_issue(client, instance, &arguments.repository, closed_by) {
            Ok(issue) => issue,
            Err(incomplete) => {
                listed.incomplete.push(incomplete);
                continue;
            }
        };
        let mut read_comments = Vec::new();
        if commented {
            let read = comments::of_issue(
                client,
                endpoints,
                instance,
                OfIssue {
                    repository: &arguments.repository,
                    path: &arguments.path,
                    issue: &issue.origin,
                    number: issue.number,
                },
            )
            .await;
            match read {
                Ok((comments, incomplete)) => {
                    read_comments = comments;
                    listed.incomplete.extend(incomplete);
                }
                // An issue whose comments weren't all read isn't propagated, and the
                // cursor stays before it (GH-36).
                Err(Outcome::Incomplete { reason, fields }) => {
                    listed.incomplete.push(IncompleteObject {
                        origin: issue.origin,
                        fields,
                        reason,
                    });
                    continue;
                }
                Err(outcome) => return Err(outcome),
            }
        }
        // The issue, then its comments in the order GitHub created them.
        listed.snapshots.push(Snapshot::Issue(issue));
        listed.relations.push(relations);
        let comments = read_comments.into_iter().map(Snapshot::Comment);
        listed.snapshots.extend(comments);
        for label in carried.into_iter().flatten() {
            labels.entry(label.id).or_insert(label);
        }
    }
    for label in labels.into_values() {
        match label.into_label(instance, &arguments.repository) {
            Ok(label) => listed.snapshots.push(Snapshot::Label(label)),
            Err(incomplete) => listed.incomplete.push(incomplete),
        }
    }
    Ok(listed)
}

/// A cursor at the present, by the server's clock, for a read about to start: the server's
/// time from `GET /rate_limit`, which spends nothing of the rate limit (GH-27, GH-41).
pub(crate) async fn cursor_now(
    client: &Client,
    endpoints: &Endpoints,
    arguments: CursorNow,
) -> Result<Cursor, Outcome> {
    if arguments.kind != ObjectKind::Issue {
        return Err(Outcome::refused(format!("a cursor of {}", arguments.kind)));
    }
    let url = url_with_segments(&endpoints.api, ["rate_limit"]);
    let answer = rest::get(client, url.as_str()).await?;
    Ok(IssueCursor {
        version: CURSOR_VERSION,
        since: Some(rest::require_server_date(answer.date)?),
        relations: true,
    }
    .encode())
}

/// One issue and its relations, with its comments where they are asked for, by the number the
/// sync state recorded for it or the reconciliation pass listed (GH-24), or what became of it
/// (GH-22): `moved` with its successor, `deleted`, or `not_found` once its repository was read.
/// Another issue at that number, or a pull request, isn't this one.
pub(crate) async fn read(
    client: &Client,
    endpoints: &Endpoints,
    instance: &str,
    arguments: Read,
) -> Result<ReadObject, Outcome> {
    let (Some(repository), Some(number), ObjectKind::Issue) = (
        arguments.repository.as_ref(),
        arguments.number,
        arguments.origin.kind,
    ) else {
        return Err(Outcome::refused(format!(
            "a read of {} by its key",
            arguments.origin.kind
        )));
    };
    let url = url_with_segments(
        &issues_url(endpoints, &arguments.path),
        [&*number.to_string()],
    );
    let (mut status, mut headers, mut answer) = rest::send(client, url.as_str()).await?;
    let led_to = answer.led_to.take();
    if led_to.as_ref().is_some_and(missing::is_discussion) {
        return Err(Outcome::Deleted);
    }
    // A redirect the transport left to the connector.
    if status.is_redirection()
        && let Some(there) = &led_to
    {
        (status, headers, answer) = rest::send(client, there.as_str()).await?;
    }
    if !status.is_success() {
        return Err(
            match outcome::from_response(status, &headers, &answer.body) {
                Outcome::NotFound => {
                    missing::gone(client, endpoints, repository, &arguments.path).await
                }
                outcome => outcome,
            },
        );
    }
    let item: RestIssue = rest::decode(&answer.body)?;
    if item.pull_request.is_some() || item.id.to_string() != arguments.origin.key {
        return Err(match &item.repository_url {
            Some(there) if led_to.is_some() && item.pull_request.is_none() => {
                missing::moved(client, (item.id, item.number), there).await
            }
            _ => missing::gone(client, endpoints, repository, &arguments.path).await,
        });
    }
    let closed_by = if item.state == "closed" {
        item.closed_by.clone().flatten()
    } else {
        None
    };
    let issues = std::slice::from_ref(&item);
    let relations = read_relations(client, endpoints, instance, issues)
        .await?
        .remove(&item.id)
        .unwrap_or(Err("no node id".into()));
    let commented = item.comments.is_some_and(|comments| comments > 0);
    let (issue, relations) = relations
        .map_err(|reason| without_relations(instance, item.id, reason))
        .and_then(|relations| {
            let issue = item.into_issue(client, instance, repository, closed_by)?;
            Ok((issue, relations))
        })
        .map_err(|incomplete| Outcome::Incomplete {
            reason: incomplete.reason,
            fields: incomplete.fields,
        })?;
    let (comments, incomplete) = if commented && arguments.comments.unwrap_or(false) {
        let of = OfIssue {
            repository,
            path: &arguments.path,
            issue: &issue.origin,
            number: issue.number,
        };
        comments::of_issue(client, endpoints, instance, of).await?
    } else {
        Default::default()
    };
    Ok(ReadObject {
        snapshot: Snapshot::Issue(issue),
        relations: Some(relations),
        comments,
        incomplete,
    })
}

/// The relations of each of these issues, by its id, or why they weren't read (GH-19). An
/// issue GitHub answered without a node id has none.
async fn read_relations(
    client: &Client,
    endpoints: &Endpoints,
    instance: &str,
    issues: &[RestIssue],
) -> Result<BTreeMap<u64, Result<IssueRelations, String>>, Outcome> {
    let (ids, node_ids): (Vec<u64>, Vec<&str>) = issues
        .iter()
        .filter_map(|issue| Some((issue.id, issue.node_id.as_deref()?)))
        .unzip();
    let read = relations::of_issues(client, endpoints, instance, &node_ids).await?;
    let read = ids.into_iter().zip(read).map(|(id, reading)| {
        let reading = match reading {
            Reading::Whole(relations) if relations.issue == origin(instance, id) => Ok(relations),
            Reading::Whole(_) => Err("another issue answered at its node id".into()),
            Reading::Partial { reason, .. } => Err(reason),
            Reading::Unread => Err(relations::UNREAD.into()),
            Reading::Gone => Err("no issue answered at its node id".into()),
        };
        (id, reading)
    });
    Ok(read.collect())
}

/// An issue whose relations weren't all read: not propagated, and the cursor stays before it
/// (GH-36).
fn without_relations(instance: &str, id: u64, reason: String) -> IncompleteObject {
    IncompleteObject {
        origin: origin(instance, id),
        fields: vec![relations::FIELD.into()],
        reason,
    }
}

/// Who closed a closed issue: the listing doesn't say, its own GET does.
async fn closer(
    client: &Client,
    endpoints: &Endpoints,
    path: &RepositoryPath,
    number: u64,
    id: u64,
) -> Result<Option<RestUser>, Outcome> {
    let url = url_with_segments(&issues_url(endpoints, path), [&*number.to_string()]);
    let item: RestIssue = rest::decode(&rest::get(client, url.as_str()).await?.body)?;
    if item.id != id {
        return Err(Outcome::Incomplete {
            reason: "another issue answered at its number".into(),
            fields: vec!["closed_by".into()],
        });
    }
    Ok(item.closed_by.flatten())
}

fn issues_url(endpoints: &Endpoints, path: &RepositoryPath) -> Url {
    url_with_segments(
        &endpoints.api,
        ["repos", path.owner.as_str(), &path.name, "issues"],
    )
}

/// An issue, by GitHub's database id of it.
pub(crate) fn origin(instance: &str, id: u64) -> Origin {
    Origin {
        instance: instance.to_string(),
        kind: ObjectKind::Issue,
        key: id.to_string(),
    }
}

/// An issue as GitHub's REST API answers it, with only the fields the model reads.
#[derive(Debug, Clone, Deserialize)]
struct RestIssue {
    id: u64,
    /// What GraphQL reads its relations by (GH-19); absent from an answer that cut it, which
    /// leaves the issue incomplete (GH-36).
    #[serde(default)]
    node_id: Option<String>,
    /// The API URL of its repository, which names a transferred issue's (GH-22).
    #[serde(default)]
    repository_url: Option<String>,
    number: u64,
    title: String,
    body: Option<String>,
    user: Option<RestUser>,
    state: String,
    state_reason: Option<String>,
    locked: bool,
    active_lock_reason: Option<String>,
    #[serde(default)]
    assignees: Option<Vec<RestUser>>,
    /// The labels it carries, whole; absent from an answer that cut it, which leaves the
    /// issue incomplete (GH-36).
    #[serde(default)]
    labels: Option<Vec<RestLabel>>,
    milestone: Option<RestMilestone>,
    #[serde(rename = "type")]
    issue_type: Option<RestType>,
    created_at: Timestamp,
    updated_at: Timestamp,
    closed_at: Option<Timestamp>,
    /// Present only on a single issue's GET: absent is `None`, `null` is `Some(None)`.
    #[serde(default, deserialize_with = "present")]
    closed_by: Option<Option<RestUser>>,
    pull_request: Option<serde_json::Value>,
    /// How many comments the issue has: none, and they aren't read.
    /// How many comments the issue has; absent from an answer that cut it, which leaves
    /// the issue incomplete (GH-36).
    #[serde(default)]
    comments: Option<u64>,
    #[serde(default)]
    reactions: Option<RestReactions>,
}

#[derive(Debug, Clone, Deserialize)]
struct RestMilestone {
    id: u64,
    title: String,
}

#[derive(Debug, Clone, Deserialize)]
struct RestType {
    name: String,
}

fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

impl RestIssue {
    /// The issue's snapshot, or the fields that keep it from being one (GH-36).
    fn into_issue(
        self,
        client: &Client,
        instance: &str,
        repository: &Origin,
        closed_by: Option<RestUser>,
    ) -> Result<Issue, IncompleteObject> {
        let mut unread = Vec::new();
        let mut actor = |user: &RestUser, field: &str| match user.actor(client, instance) {
            Ok(actor) => Some(actor),
            Err(_) => {
                unread.push(field.to_string());
                None
            }
        };
        let author = match &self.user {
            Some(user) => actor(user, "author"),
            None => None,
        };
        let assignees: Vec<Actor> = self
            .assignees
            .iter()
            .flatten()
            .filter_map(|user| actor(user, "assignees"))
            .collect();
        let closed_by = closed_by.as_ref().and_then(|user| actor(user, "closed_by"));
        if self.user.is_none() {
            unread.push("author".into());
        }
        // A missing count, rollup or list is never read as none (GH-36).
        if self.comments.is_none() {
            unread.push("comments".into());
        }
        if self.labels.is_none() {
            unread.push("labels".into());
        }
        let reactions = match &self.reactions {
            Some(reactions) => reactions.counts(),
            None => {
                unread.push("reactions".into());
                Vec::new()
            }
        };
        let state = match self.state.as_str() {
            "open" => Some(IssueState::Open),
            "closed" => Some(IssueState::Closed),
            _ => {
                unread.push("state".into());
                None
            }
        };
        let (Some(author), Some(state), true) = (author, state, unread.is_empty()) else {
            unread.dedup();
            return Err(IncompleteObject {
                origin: origin(instance, self.id),
                fields: unread,
                reason: "GitHub answered values the model can't read".into(),
            });
        };
        let close_reason = match (state, self.state_reason.as_deref()) {
            (IssueState::Closed, Some("completed")) => Some(CloseReason::Completed),
            (IssueState::Closed, Some("not_planned")) => Some(CloseReason::NotPlanned),
            (IssueState::Closed, Some("duplicate")) => Some(CloseReason::Duplicate),
            (IssueState::Closed, Some(other)) if other != "reopened" => {
                // The forge's value itself is never logged (ADR 0016).
                tracing::warn!(issue = self.id, "an unknown close reason isn't read");
                None
            }
            _ => None,
        };
        let lock_reason = match self.active_lock_reason.as_deref() {
            None => None,
            Some("off-topic") => Some(LockReason::OffTopic),
            Some("too heated") => Some(LockReason::TooHeated),
            Some("resolved") => Some(LockReason::Resolved),
            Some("spam") => Some(LockReason::Spam),
            Some(_) => {
                // The forge's value itself is never logged (ADR 0016).
                tracing::warn!(issue = self.id, "an unknown lock reason isn't read");
                None
            }
        };
        Ok(Issue {
            origin: origin(instance, self.id),
            repository: repository.clone(),
            number: self.number,
            title: self.title,
            body: self
                .body
                .filter(|text| !text.is_empty())
                .map(|text| Markdown {
                    dialect: Dialect::Gfm,
                    text,
                }),
            author,
            state,
            close_reason,
            closed_by: if state == IssueState::Closed {
                closed_by
            } else {
                None
            },
            created_at: self.created_at,
            updated_at: self.updated_at,
            closed_at: if state == IssueState::Closed {
                self.closed_at
            } else {
                None
            },
            locked: self.locked,
            lock_reason: if self.locked { lock_reason } else { None },
            assignees,
            labels: self
                .labels
                .iter()
                .flatten()
                .map(|label| label.origin(instance))
                .collect(),
            milestone: self.milestone.map(|milestone| MilestoneReference {
                origin: Origin {
                    instance: instance.to_string(),
                    kind: ObjectKind::Milestone,
                    key: milestone.id.to_string(),
                },
                title: milestone.title,
            }),
            issue_type: self.issue_type.map(|kind| kind.name),
            reactions,
        })
    }
}
