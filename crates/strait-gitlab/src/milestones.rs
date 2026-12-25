// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Milestones as copies: a milestone of the replica's own project each, never a group's
//! (GL-35), its title, description, state and due date native (GL-37). A copy's key is the
//! milestone's id, by which GitLab finds the project's own alone. The number GitLab gives it
//! isn't its source's, and it states no closing date.
//!
//! The `gitlab` crate only creates one, and lists the other endpoints as "Todo" (GL-1).

use gitlab::api::endpoint_prelude::*;
use gitlab::api::projects::milestones::CreateProjectMilestone;
use jiff::civil::Date;
use serde::Deserialize;
use serde_json::json;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model;
use strait_sdk::protocol::{CopyKey, Outcome, ReplicaKey, ReplicaMilestone, Written};

use crate::client::Client;
use crate::compose::title_as_stored;
use crate::outcome::Refusal;
use crate::projects::{id_of, identified};
use crate::repositories::built;
use crate::written::{unfinished, written};

/// A project milestone, as GitLab answers one.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Milestone {
    pub(crate) id: u64,
    pub(crate) title: String,
    pub(crate) description: Option<String>,
    pub(crate) state: MilestoneState,
    pub(crate) due_date: Option<Date>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum MilestoneState {
    Active,
    Closed,
}

/// What an edit does to a milestone's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StateEvent {
    Close,
    Activate,
}

/// `GET /projects/:id/milestones`, one page.
#[cfg_attr(not(test), expect(dead_code, reason = "#43 completes a lost create"))]
#[derive(Debug)]
pub(crate) struct ListMilestones {
    pub(crate) project: u64,
    pub(crate) page: u64,
    pub(crate) per_page: u64,
}

impl Endpoint for ListMilestones {
    fn method(&self) -> Method {
        Method::GET
    }

    fn endpoint(&self) -> Cow<'static, str> {
        format!("projects/{}/milestones", self.project).into()
    }

    fn parameters(&self) -> QueryParams<'_> {
        let mut parameters = QueryParams::default();
        parameters
            .push("page", self.page)
            .push("per_page", self.per_page);
        parameters
    }
}

/// `GET /projects/:id/milestones/:milestone_id`.
#[derive(Debug)]
pub(crate) struct GetMilestone {
    pub(crate) project: u64,
    pub(crate) milestone: u64,
}

impl Endpoint for GetMilestone {
    fn method(&self) -> Method {
        Method::GET
    }

    fn endpoint(&self) -> Cow<'static, str> {
        format!("projects/{}/milestones/{}", self.project, self.milestone).into()
    }
}

/// `PUT /projects/:id/milestones/:milestone_id`: the fields given, and nothing else.
#[derive(Debug)]
pub(crate) struct EditMilestone<'a> {
    pub(crate) project: u64,
    pub(crate) milestone: u64,
    pub(crate) title: Option<&'a str>,
    pub(crate) description: Option<&'a str>,
    /// `YYYY-MM-DD`; empty clears it.
    pub(crate) due_date: Option<&'a str>,
    pub(crate) state_event: Option<StateEvent>,
}

impl Endpoint for EditMilestone<'_> {
    fn method(&self) -> Method {
        Method::PUT
    }

    fn endpoint(&self) -> Cow<'static, str> {
        format!("projects/{}/milestones/{}", self.project, self.milestone).into()
    }

    fn body(&self) -> Result<Option<(&'static str, Vec<u8>)>, BodyError> {
        let mut body = json!({});
        for (field, value) in [
            ("title", self.title),
            ("description", self.description),
            ("due_date", self.due_date),
        ] {
            if let Some(value) = value {
                body[field] = json!(value);
            }
        }
        if let Some(event) = self.state_event {
            body["state_event"] = json!(match event {
                StateEvent::Close => "close",
                StateEvent::Activate => "activate",
            });
        }
        JsonParams::into_body(&body)
    }
}

/// `DELETE /projects/:id/milestones/:milestone_id`.
#[derive(Debug)]
pub(crate) struct DeleteMilestone {
    pub(crate) project: u64,
    pub(crate) milestone: u64,
}

impl Endpoint for DeleteMilestone {
    fn method(&self) -> Method {
        Method::DELETE
    }

    fn endpoint(&self) -> Cow<'static, str> {
        format!("projects/{}/milestones/{}", self.project, self.milestone).into()
    }
}

impl Milestone {
    /// The replica milestone a written fingerprint and a read before write take (GL-39).
    fn copy(self) -> ReplicaMilestone {
        ReplicaMilestone {
            title: self.title,
            description: self.description.unwrap_or_default(),
            state: match self.state {
                MilestoneState::Active => model::MilestoneState::Open,
                MilestoneState::Closed => model::MilestoneState::Closed,
            },
            due: self.due_date,
        }
    }
}

/// Creates a milestone on the project, then closes it if it is closed, which no create says,
/// and re-reads it. Once it exists, a request that fails leaves the item unfinished, never
/// failed, so that it is never created again (ENG-83).
pub(crate) async fn create(
    client: &Client,
    replica: ReplicaKey,
    milestone: ReplicaMilestone,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let project = id_of(&replica)?;
    if !mask.has("title") {
        // GitLab creates no milestone without one.
        return Err(Outcome::Validation {
            field: Some("title".into()),
        });
    }
    let milestone = sent(milestone);
    let mut create = CreateProjectMilestone::builder();
    create.project(project).title(milestone.title.as_str());
    if mask.has("description") {
        create.description(milestone.description.as_str());
    }
    if let Some(due) = milestone.due.filter(|_| mask.has("due")) {
        // The crate takes another library's date.
        create.due_date(due.to_string().parse().map_err(|_| Outcome::Validation {
            field: Some("due".into()),
        })?);
    }
    let created: Milestone = client
        .get(&built(create.build())?)
        .await
        .map_err(refused_field)?;
    let copy = CopyKey {
        key: created.id.to_string(),
        number: None,
    };
    let finished = async {
        if mask.has("state") && milestone.state == model::MilestoneState::Closed {
            set_state(client, project, created.id, StateEvent::Close).await?;
        }
        reread(client, replica.clone(), &copy, &milestone, mask).await
    };
    Ok(finished
        .await
        .unwrap_or_else(|outcome| unfinished(replica, copy, Vec::new(), outcome)))
}

/// Edits the milestone's fields the mask names, then its state, and re-reads it. GitLab closes
/// or reopens a milestone before it checks the rest of a request, so the state goes alone and
/// last: a refused edit leaves the copy as it was. One in the state asked for stays in it.
pub(crate) async fn update(
    client: &Client,
    replica: ReplicaKey,
    copy: Option<CopyKey>,
    milestone: ReplicaMilestone,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let project = id_of(&replica)?;
    let (copy, id) = identified(copy, "milestone")?;
    let milestone = sent(milestone);
    let due = milestone.due.map_or(String::new(), |due| due.to_string());
    let edited = ["title", "description", "due"]
        .iter()
        .any(|field| mask.has(field));
    if edited {
        let edit = EditMilestone {
            project,
            milestone: id,
            title: mask.has("title").then_some(milestone.title.as_str()),
            description: mask
                .has("description")
                .then_some(milestone.description.as_str()),
            due_date: mask.has("due").then_some(due.as_str()),
            state_event: None,
        };
        client.call(&edit).await.map_err(refused_field)?;
    }
    if mask.has("state") {
        let event = match milestone.state {
            model::MilestoneState::Open => StateEvent::Activate,
            model::MilestoneState::Closed => StateEvent::Close,
        };
        match set_state(client, project, id, event).await {
            Err(outcome) if edited => return Ok(unfinished(replica, copy, Vec::new(), outcome)),
            state => state?,
        }
    }
    reread(client, replica, &copy, &milestone, mask).await
}

/// Deletes the milestone, once the engine looked at what belongs to it (GL-38).
pub(crate) async fn delete(
    client: &Client,
    replica: ReplicaKey,
    copy: Option<CopyKey>,
) -> Result<Written, Outcome> {
    let project = id_of(&replica)?;
    let (_, milestone) = identified(copy, "milestone")?;
    client.call(&DeleteMilestone { project, milestone }).await?;
    Ok(written(replica, Vec::new(), Vec::new()))
}

async fn set_state(
    client: &Client,
    project: u64,
    milestone: u64,
    event: StateEvent,
) -> Result<(), Outcome> {
    let edit = EditMilestone {
        project,
        milestone,
        title: None,
        description: None,
        due_date: None,
        state_event: Some(event),
    };
    client.call(&edit).await?;
    Ok(())
}

/// A milestone's copy as GitLab stores it (GL-39).
pub(crate) async fn read(
    client: &Client,
    replica: &ReplicaKey,
    copy: CopyKey,
) -> Result<ReplicaMilestone, Outcome> {
    let (_, id) = identified(Some(copy), "milestone")?;
    Ok(find(client, id_of(replica)?, id).await?.copy())
}

/// The project's own milestone `id`.
pub(crate) async fn find(client: &Client, project: u64, id: u64) -> Result<Milestone, Outcome> {
    let get = GetMilestone {
        project,
        milestone: id,
    };
    Ok(client.get(&get).await?)
}

/// The written result from a re-read, never the write's answer (GL-40).
async fn reread(
    client: &Client,
    replica: ReplicaKey,
    copy: &CopyKey,
    sent: &ReplicaMilestone,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let stored = read(client, &replica, copy.clone()).await?;
    let degraded = mask.differing(sent, &stored);
    Ok(Written {
        copy: Some(copy.clone()),
        fingerprint: Some(mask.fingerprint(&stored)),
        ..written(replica, Vec::new(), degraded)
    })
}

/// The milestone as it is sent: its title as GitLab stores one.
fn sent(milestone: ReplicaMilestone) -> ReplicaMilestone {
    ReplicaMilestone {
        title: title_as_stored(&milestone.title),
        ..milestone
    }
}

/// The outcome of a refused write, the field GitLab names under the protocol's name: a title
/// a milestone of the project's groups holds is one (GL-37).
fn refused_field(refusal: Refusal) -> Outcome {
    refusal.of_named(&[
        ("title", "title"),
        ("description", "description"),
        ("due_date", "due"),
    ])
}
