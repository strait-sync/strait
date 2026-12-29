// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The files the forge serves by their links, as a page or a body links them: a release's asset
//! by its tag and its name, and an attachment by its id. A public repository's are served to
//! anyone, and a private one's to no token, as GitLab refuses its uploads to one: only a
//! session, which nothing here has, reads them.

use axum::extract::{Path as Segments, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use strait_sdk::model::Visibility;

use super::routes::token;
use super::{Disagreement, Forge};

/// `/{owner}/{name}/releases/download/{tag}/{asset}`.
pub(super) async fn asset(
    State(forge): State<Forge>,
    Segments((owner, name, tag, asset)): Segments<(String, String, String, String)>,
    headers: HeaderMap,
) -> Response {
    let id = {
        let state = forge.state();
        let repository = state.repositories.get(&(owner, name));
        repository.and_then(|repository| {
            let mut releases = state.releases.get(&repository.id)?.values();
            let release = releases.find(|release| release.tag == tag)?;
            let held = release.assets.iter().find(|held| held.name == asset)?;
            Some((repository.id, held.id))
        })
    };
    let Some((repository, id)) = id else {
        return StatusCode::NOT_FOUND.into_response();
    };
    forge.download(repository, &headers, forge.asset_content(id))
}

/// `/attachments/{id}`, wherever its repository is now.
pub(super) async fn attachment(
    State(forge): State<Forge>,
    Segments(id): Segments<u64>,
    headers: HeaderMap,
) -> Response {
    let Some((repository, moved)) = forge.attachment_holder(id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if moved && forge.state().disagrees(Disagreement::MovesBreakUploads) {
        return StatusCode::NOT_FOUND.into_response();
    }
    forge.download(repository, &headers, forge.attachment_content(id))
}

impl Forge {
    fn download(&self, repository: u64, headers: &HeaderMap, content: Option<Bytes>) -> Response {
        let to_token = self.account(token(headers).as_deref()).is_some();
        let state = self.state();
        let mut held = state.repositories.values();
        let public = held
            .find(|held| held.id == repository)
            .is_some_and(|held| held.visibility == Visibility::Public);
        let served = public || (to_token && state.disagrees(Disagreement::PrivateUploadsServed));
        match content.filter(|_| served) {
            Some(content) => content.into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        }
    }
}
