// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Labels: what a test creates, edits and deletes, and the API's label routes.

use axum::Json;
use axum::extract::{Path as Segments, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};

use super::issues::issues_of;
use super::{Disagreement, Forge, ForgeState};
use crate::api;

impl Forge {
    /// Creates a label on `owner/name`, dated by the clock, and returns its id.
    pub fn create_label(&self, owner: &str, name: &str, label: &str, color: &str) -> u64 {
        let now = self.now();
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        let id = state.next_id();
        let label = api::Label {
            id,
            name: label.to_string(),
            color: color.to_string(),
            description: None,
            updated_at: now,
        };
        state
            .labels
            .entry(repository)
            .or_default()
            .insert(id, label);
        id
    }

    /// Changes the label `id` of `owner/name`, which moves its update date to the clock's
    /// time.
    pub fn edit_label(&self, owner: &str, name: &str, id: u64, edit: impl FnOnce(&mut api::Label)) {
        let now = self.now();
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        let label = state
            .labels
            .get_mut(&repository)
            .and_then(|labels| labels.get_mut(&id))
            .unwrap_or_else(|| panic!("no label {id} on {owner}/{name}"));
        edit(label);
        label.updated_at = now;
    }

    /// Deletes the label `id` of `owner/name`, which moves no issue's date.
    pub fn delete_label(&self, owner: &str, name: &str, id: u64) {
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        assert!(
            state.delete_label(repository, id),
            "no label {id} on {owner}/{name}"
        );
    }

    /// The labels of `owner/name`, by id.
    pub fn labels(&self, owner: &str, name: &str) -> Vec<api::Label> {
        let state = self.state();
        let repository = state.repository_id(owner, name);
        state
            .labels
            .get(&repository)
            .map(|labels| labels.values().cloned().collect())
            .unwrap_or_default()
    }
}

impl ForgeState {
    /// Deletes a label, off everything that carries it, and says whether there was one.
    fn delete_label(&mut self, repository: u64, id: u64) -> bool {
        let labels = self.labels.entry(repository).or_default();
        let deleted = labels.remove(&id).is_some();
        self.strip_label(repository, id);
        deleted
    }
}

pub(super) async fn list_labels(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let state = forge.state();
    let labels: Vec<api::Label> = state
        .labels
        .get(&repository)
        .map(|labels| labels.values().cloned().collect())
        .unwrap_or_default();
    Json(labels).into_response()
}

pub(super) async fn create_label(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    headers: HeaderMap,
    Json(mut create): Json<api::CreateLabel>,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let now = forge.now();
    let mut state = forge.state();
    let description = create
        .description
        .map(|text| state.as_stored(text))
        .transpose();
    (create.name, create.description) = match (state.as_stored(create.name), description) {
        (Ok(name), Ok(description)) => (name, description),
        (Err(status), _) | (_, Err(status)) => return status.into_response(),
    };
    let held = state.labels.entry(repository).or_default();
    if held.values().any(|label| label.name == create.name) && state.unique_names {
        return StatusCode::CONFLICT.into_response();
    }
    let id = state.next_id();
    let label = api::Label {
        id,
        name: create.name,
        color: create.color,
        description: create.description.filter(|text| !text.is_empty()),
        updated_at: now,
    };
    state
        .labels
        .entry(repository)
        .or_default()
        .insert(id, label.clone());
    (StatusCode::CREATED, Json(label)).into_response()
}

pub(super) async fn get_label(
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
    match labels.and_then(|labels| labels.get(&id)) {
        Some(label) => {
            let mut label = label.clone();
            if state.disagrees(Disagreement::ColorsChange) {
                label.color = format!("#{:06x}", state.requests.len());
            }
            Json(label).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub(super) async fn edit_label(
    State(forge): State<Forge>,
    Segments((owner, name, id)): Segments<(String, String, u64)>,
    headers: HeaderMap,
    Json(mut edit): Json<api::EditLabel>,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let now = forge.now();
    let mut state = forge.state();
    for text in [&mut edit.name, &mut edit.description] {
        *text = match text.take().map(|text| state.as_stored(text)).transpose() {
            Ok(held) => held,
            Err(status) => return status.into_response(),
        };
    }
    let Some(label) = state
        .labels
        .get_mut(&repository)
        .and_then(|labels| labels.get_mut(&id))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(name) = edit.name {
        label.name = name;
    }
    if let Some(color) = edit.color {
        label.color = color;
    }
    if let Some(description) = edit.description {
        label.description = Some(description).filter(|text| !text.is_empty());
    }
    label.updated_at = now;
    Json(label.clone()).into_response()
}

pub(super) async fn delete_label(
    State(forge): State<Forge>,
    Segments((owner, name, id)): Segments<(String, String, u64)>,
    headers: HeaderMap,
) -> Response {
    match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) if forge.state().delete_label(repository, id) => {
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(_) => StatusCode::NOT_FOUND.into_response(),
        Err(response) => response,
    }
}
