// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The relation probe (GH-16).
//!
//! No relation change moves an issue's `updatedAt`, so nothing else a sweep reads shows one
//! made on its own. The repository's issue events listing records each on both ends. At the
//! relation-probe cadence, which the engine keeps (ENG-10), one conditional GET a repository
//! asks for it: a `304` says no event came since, and is free. On a `200` the listing,
//! newest first, is read back to the newest event the cursor holds, and the issues its
//! relation events name are reported.

use std::collections::{BTreeMap, BTreeSet};

use http::StatusCode;
use http::header::ETAG;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use strait_sdk::protocol::Outcome;
use strait_sdk::request::{url_with_segments, with_query};
use url::Url;

use crate::client::Client;
use crate::endpoints::Endpoints;
use crate::sweep::SweptRepository;
use crate::{outcome, rest};

/// The events a relation change leaves, on one end or the other (ADR 0008).
const RELATION_EVENTS: [&str; 12] = [
    "sub_issue_added",
    "sub_issue_removed",
    "parent_issue_added",
    "parent_issue_removed",
    "blocked_by_added",
    "blocked_by_removed",
    "blocking_added",
    "blocking_removed",
    "relates_to_added",
    "relates_to_removed",
    "marked_as_duplicate",
    "unmarked_as_duplicate",
];

/// Where a repository's events were last read to: positions only (GH-41).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Mark {
    /// The server's time when the sweep that first saw the repository started. Its issues are
    /// read whole after that, with their relations, so no earlier event matters.
    since: Timestamp,
    /// The newest event read, once a probe read any.
    newest: Option<u64>,
    /// The listing's tag as the last probe was answered.
    etag: Option<String>,
}

impl Mark {
    pub(crate) fn new(since: Timestamp) -> Self {
        Mark {
            since,
            newest: None,
            etag: None,
        }
    }
}

/// What a probe of one repository found: the issues whose relations changed, by node id,
/// and where its events are read to now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Probed {
    pub(crate) issues: Vec<String>,
    pub(crate) mark: Mark,
}

/// Probes each repository `marks` holds a mark of, by its key, and whose issues are enabled.
/// The probe adds to the sweep and never holds it back: a repository whose probe fails keeps
/// its mark, for the next one to read back to. One GitHub couldn't answer at all, or that hit
/// the rate limit, ends the probes.
pub(crate) async fn probe<'a>(
    client: &Client,
    endpoints: &Endpoints,
    repositories: &[SweptRepository],
    marks: impl Fn(&str) -> Option<&'a Mark>,
) -> BTreeMap<String, Probed> {
    let mut probed = BTreeMap::new();
    for swept in repositories {
        let repository = &swept.repository;
        let key = &repository.origin.key;
        let Some(mark) = marks(key).filter(|_| repository.features.issues) else {
            continue;
        };
        let url = with_query(
            url_with_segments(
                &endpoints.api,
                [
                    "repos",
                    repository.owner.as_str(),
                    &repository.name,
                    "issues",
                    "events",
                ],
            ),
            "per_page",
            "100",
        );
        match read_back(client, url, mark).await {
            Ok(found) => {
                probed.insert(key.clone(), found);
            }
            Err(outcome) => {
                tracing::warn!(
                    repository = %key,
                    "the relation probe failed, and reads the same events next time: {outcome}"
                );
                if matches!(outcome, Outcome::RateLimited { .. } | Outcome::Unavailable) {
                    break;
                }
            }
        }
    }
    probed
}

/// Reads a repository's events back to `mark`.
async fn read_back(client: &Client, first: Url, mark: &Mark) -> Result<Probed, Outcome> {
    let (status, headers, answer) =
        rest::send_unless(client, first.as_str(), mark.etag.as_deref()).await?;
    if status == StatusCode::NOT_MODIFIED {
        return Ok(Probed {
            issues: Vec::new(),
            mark: mark.clone(),
        });
    }
    if !status.is_success() {
        return Err(outcome::from_response(status, &headers, &answer.body));
    }
    let etag = headers
        .get(ETAG)
        .and_then(|etag| etag.to_str().ok())
        .map(str::to_string);
    let mut newest = mark.newest;
    let mut seen = BTreeSet::new();
    let mut issues = Vec::new();
    let mut page = answer;
    loop {
        let events: Vec<Event> = rest::decode(&page.body)?;
        for event in events {
            let read = match mark.newest {
                Some(newest) => event.id <= newest,
                None => event.created_at < mark.since,
            };
            if read {
                page.next = None;
                break;
            }
            newest = newest.max(Some(event.id));
            if !RELATION_EVENTS.contains(&event.event.as_str()) {
                continue;
            }
            // Pull requests are rollout step 2 (SCOPE-23).
            if let Some(issue) = event.issue.filter(|issue| issue.pull_request.is_none())
                && seen.insert(issue.node_id.clone())
            {
                issues.push(issue.node_id);
            }
        }
        let Some(next) = page.next else { break };
        page = rest::get(client, &next).await?;
    }
    Ok(Probed {
        issues,
        mark: Mark {
            since: mark.since,
            newest,
            etag,
        },
    })
}

#[derive(Deserialize)]
struct Event {
    id: u64,
    event: String,
    created_at: Timestamp,
    /// Absent for an issue deleted since.
    #[serde(default)]
    issue: Option<EventIssue>,
}

#[derive(Deserialize)]
struct EventIssue {
    node_id: String,
    #[serde(default)]
    pull_request: Option<serde_json::Value>,
}
