// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reading milestones (GH-14, GH-28, GH-34).
//!
//! A flagged repository's milestones are listed whole, in every state,
//! `GET /repos/{o}/{r}/milestones?state=all`, every page, and diffed by the engine against
//! the sync state: a page of 100 costs one request, as the ids-and-stamps listing would.
//! A milestone's origin is its `id`, never its number; its `due_on` timestamp becomes a
//! civil date by the pinned rule of [`due_date`].

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use serde::Deserialize;
use strait_sdk::model::{Milestone, MilestoneState, ObjectKind, Origin, Snapshot};
use strait_sdk::protocol::{Cursor, IncompleteObject, List, Listed, Outcome, RepositoryPath};
use strait_sdk::request::{url_with_segments, with_query};

use crate::client::Client;
use crate::endpoints::Endpoints;
use crate::rest;

/// Every milestone of a repository, open and closed.
pub(crate) async fn list(
    client: &Client,
    endpoints: &Endpoints,
    instance: &str,
    arguments: List,
) -> Result<Listed, Outcome> {
    let mut url = milestones_url(endpoints, &arguments.path);
    for (name, value) in [("state", "all"), ("per_page", "100")] {
        url = with_query(url, name, value);
    }
    let listing: rest::Listing<RestMilestone> =
        rest::all_pages(client, url.as_str(), "milestones").await?;
    let mut listed = Listed {
        relations: Vec::new(),
        snapshots: Vec::new(),
        incomplete: Vec::new(),
        cursor: Cursor(crate::WHOLE_LISTING.to_string()),
    };
    for milestone in listing.items {
        match milestone.into_milestone(instance, &arguments.repository) {
            Ok(milestone) => listed.snapshots.push(Snapshot::Milestone(milestone)),
            Err(incomplete) => listed.incomplete.push(incomplete),
        }
    }
    Ok(listed)
}

/// The pinned rule for GitHub's `due_on` (GH-34, ADR 0004): its date in UTC. GitHub stores a
/// due date as its midnight UTC, and older ones as midnight Pacific time, 07:00 or 08:00 UTC
/// by the season; both fall on it. It takes the date of what a client sends in Pacific time:
/// one sent as midnight UTC is stored as the day before, and is read as stored. The
/// conformance kit checks the rule against GitHub (KIT-C13).
pub(crate) fn due_date(due_on: Timestamp) -> Date {
    due_on.to_zoned(TimeZone::UTC).date()
}

fn milestones_url(endpoints: &Endpoints, path: &RepositoryPath) -> url::Url {
    url_with_segments(
        &endpoints.api,
        ["repos", path.owner.as_str(), &path.name, "milestones"],
    )
}

/// A milestone as GitHub's REST API answers it, with only the fields the model reads.
#[derive(Debug, Clone, Deserialize)]
struct RestMilestone {
    id: u64,
    number: u64,
    title: String,
    description: Option<String>,
    state: String,
    due_on: Option<Timestamp>,
    created_at: Timestamp,
    updated_at: Timestamp,
    closed_at: Option<Timestamp>,
}

impl RestMilestone {
    /// The milestone's snapshot, or the field that keeps it from being one (GH-36).
    fn into_milestone(
        self,
        instance: &str,
        repository: &Origin,
    ) -> Result<Milestone, IncompleteObject> {
        let origin = Origin {
            instance: instance.to_string(),
            kind: ObjectKind::Milestone,
            key: self.id.to_string(),
        };
        let state = match self.state.as_str() {
            "open" => MilestoneState::Open,
            "closed" => MilestoneState::Closed,
            _ => {
                // The forge's value itself is never logged (ADR 0016).
                return Err(IncompleteObject {
                    origin,
                    fields: vec!["state".into()],
                    reason: "GitHub answered a state the model can't read".into(),
                });
            }
        };
        Ok(Milestone {
            origin,
            repository: repository.clone(),
            number: self.number,
            title: self.title,
            description: self.description.filter(|text| !text.is_empty()),
            state,
            due: self.due_on.map(due_date),
            created_at: self.created_at,
            updated_at: self.updated_at,
            closed_at: self.closed_at.filter(|_| state == MilestoneState::Closed),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(due_on: &str) -> String {
        due_date(due_on.parse().unwrap()).to_string()
    }

    #[test]
    fn a_due_on_is_its_date_in_utc() {
        // As GitHub stores one today: midnight UTC.
        assert_eq!(date("2026-12-24T00:00:00Z"), "2026-12-24");
        // As it stored older ones: midnight Pacific, in winter and in summer.
        assert_eq!(date("2026-12-24T08:00:00Z"), "2026-12-24");
        assert_eq!(date("2026-06-30T07:00:00Z"), "2026-06-30");
        // The last second of the day is still that day.
        assert_eq!(date("2026-12-24T23:59:59Z"), "2026-12-24");
    }
}
