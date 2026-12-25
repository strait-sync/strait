// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What carries a label's or a milestone's copy, which is deleted only when no native object
//! does (GL-38, ENG-74): GitLab lists a project's issues and its merge requests apart, each in
//! every state.
//!
//! The listings filter by a label's name or a milestone's title, which a group's may have too.
//! So the filter is only a way to read less: each entry says itself which labels it carries and
//! which milestone it belongs to, by their ids, and that decides.

use std::collections::BTreeSet;

use gitlab::api::endpoint_prelude::*;
use gitlab::api::projects::Project as GetProject;
use serde::Deserialize;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{
    Carrier, CarrierKind, Carriers, CarriersFound, CopyKey, Outcome, ReplicaKey,
};

use crate::client::Client;
use crate::projects::{id_of, identified};
use crate::read::not_found_or_no_access;
use crate::repositories::built;
use crate::{labels, milestones};

/// The largest page GitLab answers.
const PAGE_SIZE: u64 = 100;

/// The names GitLab takes for a filter of its own, whatever their case, and so finds no label
/// or milestone by.
const FILTERS: [&str; 9] = [
    "none",
    "any",
    "no label",
    "no milestone",
    "any milestone",
    "upcoming",
    "started",
    "#upcoming",
    "#started",
];

/// `GET /projects/:id/issues` or `GET /projects/:id/merge_requests`, one page of those that
/// carry a label or a milestone, in every state. The oldest first, so that one created meanwhile
/// moves none to a page already read. A single one's own endpoint answers its labels' names
/// alone.
#[derive(Debug)]
pub(crate) struct ListCarriers<'a> {
    pub(crate) project: u64,
    pub(crate) kind: CarrierKind,
    /// The filter's name, and its value.
    pub(crate) by: Option<(&'static str, &'a str)>,
    pub(crate) page: u64,
}

impl Endpoint for ListCarriers<'_> {
    fn method(&self) -> Method {
        Method::GET
    }

    fn endpoint(&self) -> Cow<'static, str> {
        let listing = match self.kind {
            CarrierKind::Issue => "issues",
            CarrierKind::ChangeRequest => "merge_requests",
        };
        format!("projects/{}/{listing}", self.project).into()
    }

    fn parameters(&self) -> QueryParams<'_> {
        let mut parameters = QueryParams::default();
        parameters
            .push("state", "all")
            .push("scope", "all")
            .push("with_labels_details", true)
            .push("order_by", "created_at")
            .push("sort", "asc")
            .push("page", self.page)
            .push("per_page", PAGE_SIZE);
        if let Some((name, value)) = self.by {
            parameters.push(name, value);
        }
        parameters
    }
}

/// An issue or a merge request, as its listing answers it.
#[derive(Debug, Clone, Deserialize)]
struct Listed {
    id: u64,
    iid: u64,
    labels: Vec<Id>,
    milestone: Option<Id>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
struct Id {
    id: u64,
}

/// What a project says of its merge requests.
#[derive(Debug, Clone, Deserialize)]
struct MergeRequests {
    merge_requests_access_level: Option<String>,
}

/// Every issue and merge request of a replica that carries a copy.
pub(crate) async fn list(client: &Client, arguments: Carriers) -> Result<CarriersFound, Outcome> {
    let Carriers {
        kind,
        replica,
        copy,
    } = arguments;
    let project = id_of(&replica)?;
    let (_, id) = identified(Some(copy), &kind.to_string())?;
    // Its name now, which a person may have changed, and as GitLab holds it (GL-36).
    let read = match kind {
        ObjectKind::Label => labels::find(client, project, id)
            .await
            .map(|label| ("labels", label.name)),
        ObjectKind::Milestone => milestones::find(client, project, id)
            .await
            .map(|milestone| ("milestone", milestone.title)),
        kind => return Err(Outcome::refused(format!("what carries a {kind}"))),
    };
    let (field, name) = match read {
        Err(Outcome::NotFound) => return Err(not_found_or_no_access(client, &replica).await),
        read => read?,
    };
    // GitLab cuts a filter on labels at its commas.
    let filtered = !FILTERS.contains(&name.trim().to_lowercase().as_str()) && !name.contains(',');
    let by = filtered.then_some((field, name.as_str()));
    let mut carriers = Vec::new();
    for listing in [CarrierKind::Issue, CarrierKind::ChangeRequest] {
        let mut page = ListCarriers {
            project,
            kind: listing,
            by,
            page: 1,
        };
        let mut seen = BTreeSet::new();
        loop {
            let listed: Vec<Listed> = match client.get(&page).await {
                Ok(listed) => listed,
                Err(refusal) => {
                    if listing == CarrierKind::ChangeRequest
                        && matches!(refusal.outcome, Outcome::Refused { .. })
                        && merge_requests_off(client, project).await?
                    {
                        break;
                    }
                    return Err(unlisted(client, &replica, refusal.outcome).await);
                }
            };
            // One page after another until one holds nothing new.
            let mut last = true;
            for listed in listed {
                if !seen.insert(listed.id) {
                    continue;
                }
                last = false;
                let carries = match kind {
                    ObjectKind::Milestone => listed.milestone == Some(Id { id }),
                    _ => listed.labels.contains(&Id { id }),
                };
                if carries {
                    carriers.push(Carrier {
                        kind: listing,
                        object: CopyKey {
                            key: listed.id.to_string(),
                            number: Some(listed.iid),
                        },
                    });
                }
            }
            if last {
                break;
            }
            page.page += 1;
        }
    }
    Ok(CarriersFound { carriers })
}

/// Whether a project's merge requests are off, as Strait leaves them on a replica (GL-14):
/// GitLab then refuses to list them, and shows none.
async fn merge_requests_off(client: &Client, project: u64) -> Result<bool, Outcome> {
    let get = GetProject::builder().project(project).build();
    let project: MergeRequests = client.get(&built(get)?).await?;
    Ok(project.merge_requests_access_level.as_deref() == Some("disabled"))
}

/// What a listing failed with. Its `404` is never the copy's, which was just read, and which
/// `not_found` would tell the engine is gone.
async fn unlisted(client: &Client, replica: &ReplicaKey, outcome: Outcome) -> Outcome {
    if outcome != Outcome::NotFound {
        return outcome;
    }
    match not_found_or_no_access(client, replica).await {
        Outcome::NotFound => Outcome::refused("the listing of a replica's issues"),
        outcome => outcome,
    }
}
