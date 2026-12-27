// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The search over what a namespace's repositories hold, and the commit a ref points at.

use axum::Json;
use axum::extract::{Path as Segments, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use strait_sdk::model::ObjectKind;

use super::{Forge, ForgeState, authenticated};
use crate::api;

/// What a search looks for: the objects of one kind updated at `updated_since` or later whose
/// body holds `text`.
#[derive(serde::Deserialize)]
pub(super) struct Search {
    kind: ObjectKind,
    #[serde(default)]
    updated_since: Option<Timestamp>,
    #[serde(default)]
    text: Option<String>,
}

pub(super) async fn search(
    State(forge): State<Forge>,
    Segments(login): Segments<String>,
    Query(search): Query<Search>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authenticated(&forge, &headers) {
        return response;
    }
    let state = forge.state();
    if state.namespace(&login).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(mut found) = state.bodies(&login, search.kind) else {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    };
    found.retain(|found| {
        let body = found.body.as_deref().unwrap_or_default();
        search
            .updated_since
            .is_none_or(|since| found.updated_at >= since)
            && search.text.as_ref().is_none_or(|text| body.contains(text))
    });
    Json(found).into_response()
}

impl ForgeState {
    /// Every issue, comment or release of a namespace; none for a kind the forge searches not.
    fn bodies(&self, login: &str, kind: ObjectKind) -> Option<Vec<api::Found>> {
        let mut found = Vec::new();
        for ((owner, name), repository) in &self.repositories {
            if owner != login {
                continue;
            }
            let of = |id, number, author: &Option<api::User>, body: &Option<String>, updated_at| {
                api::Found {
                    id,
                    number,
                    repository: repository.id,
                    owner: owner.clone(),
                    name: name.clone(),
                    author: author.clone(),
                    body: body.clone(),
                    updated_at,
                }
            };
            let id = &repository.id;
            match kind {
                ObjectKind::Issue => {
                    let held = self
                        .issues
                        .get(id)
                        .into_iter()
                        .flat_map(|held| held.values());
                    found.extend(held.map(|one| {
                        let number = Some(one.number);
                        of(one.id, number, &one.author, &one.body, one.updated_at)
                    }));
                }
                ObjectKind::Comment => {
                    let held = self.comments.get(id);
                    let held = held.into_iter().flat_map(|held| held.values());
                    found.extend(
                        held.map(|one| of(one.id, None, &one.author, &one.body, one.updated_at)),
                    );
                }
                ObjectKind::Release => {
                    let held = self.releases.get(id);
                    let held = held.into_iter().flat_map(|held| held.values());
                    found.extend(
                        held.map(|one| of(one.id, None, &one.author, &one.body, one.updated_at)),
                    );
                }
                _ => return None,
            }
        }
        Some(found)
    }
}

#[derive(serde::Deserialize)]
pub(super) struct At {
    r#ref: String,
}

/// The commit a ref of a repository points at, `404` with no such ref.
pub(super) async fn commit(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    Query(At { r#ref }): Query<At>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authenticated(&forge, &headers) {
        return response;
    }
    if forge.get(&owner, &name).is_none() || !r#ref.starts_with("refs/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let commit = format!("{}^{{commit}}", r#ref);
    match forge.git(&owner, &name, &["log", "-1", "--format=%B", &commit, "--"]) {
        Ok(read) if read.status.success() => Json(api::Commit {
            message: String::from_utf8_lossy(&read.stdout).into_owned(),
        })
        .into_response(),
        Ok(_) => StatusCode::NOT_FOUND.into_response(),
        Err(status) => status.into_response(),
    }
}
