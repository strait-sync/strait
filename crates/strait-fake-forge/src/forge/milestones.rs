// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Milestones: what a test creates and edits, and the API's milestone routes. A milestone
//! closed takes the forge's time as its `closed_at`, never a date a client gives, as on
//! Forgejo.

use axum::Json;
use axum::extract::{Path as Segments, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use jiff::{SignedDuration, Timestamp};
use strait_sdk::model::MilestoneState;

use super::issues::issues_of;
use super::{Disagreement, Forge, ForgeState};
use crate::api;

impl Forge {
    /// Creates an open milestone on `owner/name`, dated by the clock, and returns its id.
    pub fn create_milestone(&self, owner: &str, name: &str, title: &str) -> u64 {
        let now = self.now();
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        let create = api::CreateMilestone {
            title: title.to_string(),
            description: None,
            state: MilestoneState::Open,
            due: None,
        };
        state.create_milestone(repository, create, now).id
    }

    /// Changes the milestone `id` of `owner/name`, which moves its update date to the
    /// clock's time.
    pub fn edit_milestone(
        &self,
        owner: &str,
        name: &str,
        id: u64,
        edit: impl FnOnce(&mut api::Milestone),
    ) {
        let now = self.now();
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        let milestone = state
            .milestones
            .get_mut(&repository)
            .and_then(|milestones| milestones.get_mut(&id))
            .unwrap_or_else(|| panic!("no milestone {id} on {owner}/{name}"));
        edit(milestone);
        milestone.updated_at = now;
    }

    /// Makes the forge ignore a closed milestone put on an issue, as GitLab before 19.8, or take
    /// it.
    pub fn set_closed_milestones_ignored(&self, ignored: bool) {
        self.state().limits.closed_milestones_ignored = ignored;
    }

    /// Has the listing leave a milestone out until this long after its create, as a forge does
    /// whose reads may answer from before a write.
    pub fn set_milestones_listed_after(&self, delay: SignedDuration) {
        self.state().capabilities.milestones_listed_after = delay;
    }

    /// Deletes the milestone `id` of `owner/name`, which moves no issue's date.
    pub fn delete_milestone(&self, owner: &str, name: &str, id: u64) {
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        assert!(
            state.delete_milestone(repository, id),
            "no milestone {id} on {owner}/{name}"
        );
    }

    /// The milestones of `owner/name`, by id.
    pub fn milestones(&self, owner: &str, name: &str) -> Vec<api::Milestone> {
        let state = self.state();
        let repository = state.repository_id(owner, name);
        state
            .milestones
            .get(&repository)
            .map(|milestones| milestones.values().cloned().collect())
            .unwrap_or_default()
    }
}

impl ForgeState {
    /// Whether the forge ignores milestone `id` put on an issue that isn't in it: a closed one,
    /// where it takes none.
    pub(super) fn ignores_milestone(&self, repository: u64, id: u64) -> bool {
        let milestone = self
            .milestones
            .get(&repository)
            .and_then(|held| held.get(&id));
        self.limits.closed_milestones_ignored
            && !self.disagrees(Disagreement::ClosedMilestonesTaken)
            && milestone.is_some_and(|milestone| milestone.state == MilestoneState::Closed)
    }

    /// Deletes a milestone, off everything that carries it, and says whether there was one.
    fn delete_milestone(&mut self, repository: u64, id: u64) -> bool {
        let milestones = self.milestones.entry(repository).or_default();
        let deleted = milestones.remove(&id).is_some();
        self.strip_milestone(repository, id);
        deleted
    }

    fn create_milestone(
        &mut self,
        repository: u64,
        create: api::CreateMilestone,
        now: Timestamp,
    ) -> api::Milestone {
        let id = self.next_id();
        let milestones = self.milestones.entry(repository).or_default();
        let number = milestones
            .values()
            .map(|milestone| milestone.number)
            .max()
            .unwrap_or(0)
            + 1;
        let milestone = api::Milestone {
            id,
            number,
            title: create.title,
            description: create.description.filter(|text| !text.is_empty()),
            state: create.state,
            due: create.due,
            created_at: now,
            updated_at: now,
            closed_at: (create.state == MilestoneState::Closed).then_some(now),
        };
        milestones.insert(id, milestone.clone());
        milestone
    }
}

pub(super) async fn list_milestones(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let now = forge.now();
    let state = forge.state();
    let mut milestones: Vec<api::Milestone> = state
        .milestones
        .get(&repository)
        .map(|milestones| milestones.values().cloned().collect())
        .unwrap_or_default();
    let delay = state.capabilities.milestones_listed_after;
    milestones.retain(|milestone| now.duration_since(milestone.created_at) >= delay);
    milestones.sort_by_key(|milestone| milestone.number);
    if state.disagrees(Disagreement::DueDatesShift) {
        for due in milestones.iter_mut().filter_map(|one| one.due.as_mut()) {
            *due = due.tomorrow().unwrap_or(*due);
        }
    }
    Json(milestones).into_response()
}

pub(super) async fn create_milestone(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    headers: HeaderMap,
    Json(mut create): Json<api::CreateMilestone>,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let now = forge.now();
    let mut state = forge.state();
    create.title = match state.as_stored(create.title) {
        Ok(title) => title,
        Err(status) => return status.into_response(),
    };
    let held = state.milestones.entry(repository).or_default();
    if held.values().any(|held| held.title == create.title) && state.unique_names {
        return StatusCode::CONFLICT.into_response();
    }
    let milestone = state.create_milestone(repository, create, now);
    (StatusCode::CREATED, Json(milestone)).into_response()
}

pub(super) async fn get_milestone(
    State(forge): State<Forge>,
    Segments((owner, name, id)): Segments<(String, String, u64)>,
    headers: HeaderMap,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    match forge
        .state()
        .milestones
        .get(&repository)
        .and_then(|milestones| milestones.get(&id))
    {
        Some(milestone) => Json(milestone.clone()).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub(super) async fn edit_milestone(
    State(forge): State<Forge>,
    Segments((owner, name, id)): Segments<(String, String, u64)>,
    headers: HeaderMap,
    Json(mut edit): Json<api::EditMilestone>,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let now = forge.now();
    let mut state = forge.state();
    edit.title = match edit.title.map(|title| state.as_stored(title)).transpose() {
        Ok(title) => title,
        Err(status) => return status.into_response(),
    };
    let Some(milestone) = state
        .milestones
        .get_mut(&repository)
        .and_then(|milestones| milestones.get_mut(&id))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(title) = edit.title {
        milestone.title = title;
    }
    if let Some(description) = edit.description {
        milestone.description = Some(description).filter(|text| !text.is_empty());
    }
    if let Some(state) = edit.state {
        if state != milestone.state {
            milestone.closed_at = (state == MilestoneState::Closed).then_some(now);
        }
        milestone.state = state;
    }
    if edit.clear_due {
        milestone.due = None;
    } else if let Some(due) = edit.due {
        milestone.due = Some(due);
    }
    milestone.updated_at = now;
    Json(milestone.clone()).into_response()
}

pub(super) async fn delete_milestone(
    State(forge): State<Forge>,
    Segments((owner, name, id)): Segments<(String, String, u64)>,
    headers: HeaderMap,
) -> Response {
    match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) if forge.state().delete_milestone(repository, id) => {
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(_) => StatusCode::NOT_FOUND.into_response(),
        Err(response) => response,
    }
}
