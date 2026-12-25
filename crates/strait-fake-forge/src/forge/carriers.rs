// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What carries a label or a milestone: issues, and the change requests a test opens, which
//! Strait never writes. The API lists both, in every state, and a label or a milestone deleted
//! is taken off each.

use axum::Json;
use axum::extract::{Path as Segments, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};

use super::issues::issues_of;
use super::{Forge, ForgeState};
use crate::api;

impl Forge {
    /// Opens a merge or pull request on `owner/name`, set up by `edit`, and returns its number.
    pub fn open_change_request(
        &self,
        owner: &str,
        name: &str,
        edit: impl FnOnce(&mut api::ChangeRequest),
    ) -> u64 {
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        let number = state.next_number(repository);
        let mut change = api::ChangeRequest {
            id: state.next_id(),
            number,
            open: true,
            labels: Vec::new(),
            milestone: None,
        };
        edit(&mut change);
        state.next_numbers.insert(repository, number + 1);
        let changes = state.change_requests.entry(repository).or_default();
        changes.insert(number, change);
        number
    }

    /// Changes the change request `number` of `owner/name`.
    pub fn edit_change_request(
        &self,
        owner: &str,
        name: &str,
        number: u64,
        edit: impl FnOnce(&mut api::ChangeRequest),
    ) {
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        let change = state
            .change_requests
            .get_mut(&repository)
            .and_then(|changes| changes.get_mut(&number))
            .unwrap_or_else(|| panic!("no change request {owner}/{name}!{number}"));
        edit(change);
    }
}

impl ForgeState {
    /// Takes a label off everything that carries it. It moves no date.
    pub(super) fn strip_label(&mut self, repository: u64, label: u64) {
        for issue in self.issues.entry(repository).or_default().values_mut() {
            issue.labels.retain(|id| *id != label);
        }
        let changes = self.change_requests.entry(repository).or_default();
        for change in changes.values_mut() {
            change.labels.retain(|id| *id != label);
        }
    }

    /// Takes a milestone off everything that carries it. It moves no date.
    pub(super) fn strip_milestone(&mut self, repository: u64, milestone: u64) {
        for issue in self.issues.entry(repository).or_default().values_mut() {
            issue.milestone = issue.milestone.filter(|id| *id != milestone);
        }
        let changes = self.change_requests.entry(repository).or_default();
        for change in changes.values_mut() {
            change.milestone = change.milestone.filter(|id| *id != milestone);
        }
    }

    /// Every issue and change request whose labels and milestone `carries` picks.
    fn carriers(
        &self,
        repository: u64,
        carries: impl Fn(&[u64], Option<u64>) -> bool,
    ) -> Vec<api::Carrier> {
        let issues = self.issues.get(&repository).into_iter().flatten();
        let issues = issues
            .filter(|(_, issue)| carries(&issue.labels, issue.milestone))
            .map(|(number, issue)| (issue.id, *number, false));
        let changes = self.change_requests.get(&repository).into_iter().flatten();
        let changes = changes
            .filter(|(_, change)| carries(&change.labels, change.milestone))
            .map(|(number, change)| (change.id, *number, true));
        issues
            .chain(changes)
            .map(|(id, number, change_request)| api::Carrier {
                id,
                number,
                change_request,
            })
            .collect()
    }
}

pub(super) async fn of_label(
    State(forge): State<Forge>,
    Segments((owner, name, id)): Segments<(String, String, u64)>,
    headers: HeaderMap,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let state = forge.state();
    let labels = state.labels.get(&repository);
    if !labels.is_some_and(|labels| labels.contains_key(&id)) {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(state.carriers(repository, |labels, _| labels.contains(&id))).into_response()
}

pub(super) async fn of_milestone(
    State(forge): State<Forge>,
    Segments((owner, name, id)): Segments<(String, String, u64)>,
    headers: HeaderMap,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let state = forge.state();
    let milestones = state.milestones.get(&repository);
    if !milestones.is_some_and(|milestones| milestones.contains_key(&id)) {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(state.carriers(repository, |_, milestone| milestone == Some(id))).into_response()
}
