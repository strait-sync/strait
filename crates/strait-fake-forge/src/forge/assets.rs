// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The assets of releases: what a test adds and limits, the API's asset routes, and the storage
//! an asset's download is redirected to.
//!
//! The storage is another origin than the forge, as GitHub's is: a client that brings the
//! forge's credential there is answered `400`, as S3 answers a request signed twice, so that a
//! test sees a credential that leaks (GH-38).

use std::collections::BTreeSet;

use axum::extract::{Path as Segments, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use bytes::Bytes;
use jiff::Timestamp;
use sha2::{Digest, Sha256};
use strait_sdk::protocol::Blob;
use url::Url;

use super::issues::issues_of;
use super::{Forge, ForgeState};
use crate::api;

impl Forge {
    /// Adds a file to the release `id` of `owner/name`, and returns the asset's id.
    pub fn add_asset(&self, owner: &str, name: &str, id: u64, file: &str, content: &[u8]) -> u64 {
        let now = self.now();
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        let create = api::CreateAsset {
            name: file.to_string(),
            label: None,
            url: None,
        };
        let content = Bytes::copy_from_slice(content);
        state
            .create_asset(repository, id, create, content, now)
            .unwrap_or_else(|| panic!("no release {id} on {owner}/{name}"))
            .id
    }

    /// The bytes of the asset `id`, while a release holds it.
    pub fn asset_content(&self, id: u64) -> Option<Bytes> {
        let state = self.state();
        state.held_asset(id)?;
        state.asset_contents.get(&id).cloned()
    }

    /// Sets the largest asset the forge takes, in bytes; a bigger one is refused with `413`.
    pub fn set_asset_size_limit(&self, bytes: Option<u64>) {
        self.state().limits.asset_size = bytes;
    }

    /// Makes the forge's probe leave its asset limit out, or report it again.
    pub fn hide_asset_size_limit(&self, hidden: bool) {
        self.state().limits.asset_size_hidden = hidden;
    }

    /// Makes the forge take an asset's link alone, never its bytes, or both again.
    pub fn set_asset_links_only(&self, links_only: bool) {
        self.state().limits.asset_links_only = links_only;
    }

    /// Makes the storage answer each download with `429`, or serve them again.
    pub fn throttle_storage(&self, throttled: bool) {
        self.state().limits.storage_throttled = throttled;
    }

    /// Refuses the assets whose file name ends in each of these, and no other: no endpoint
    /// tells which.
    pub fn refuse_asset_types(&self, endings: &[&str]) {
        self.state().refused_asset_types =
            endings.iter().map(|ending| ending.to_string()).collect();
    }

    /// Holds an upload's bytes as the engine does, and returns the handle a connector gets:
    /// [`Forge::transport`] sends them where a request's body names it.
    pub fn hold_blob(&self, content: &[u8]) -> Blob {
        let mut state = self.state();
        let id = format!("blob{}", state.next_id());
        state
            .held_blobs
            .insert(id.clone(), Bytes::copy_from_slice(content));
        Blob {
            id,
            size: content.len() as u64,
        }
    }

    /// The base URL of the storage the forge redirects an asset's download to.
    pub fn storage_url(&self) -> &Url {
        &self.shared.storage
    }

    /// The storage: an asset's bytes at the URL the forge signed for it.
    pub(super) fn storage(&self) -> Router {
        Router::new()
            .fallback(stored)
            .layer(axum::middleware::from_fn_with_state(
                self.clone(),
                super::routes::record,
            ))
            .with_state(self.clone())
    }
}

/// What a test made of the types of asset a forge takes: the endings it refuses.
pub(super) type RefusedTypes = BTreeSet<String>;

impl ForgeState {
    /// The asset `id`, whichever release holds it, and its repository's id.
    fn held_asset(&self, id: u64) -> Option<(u64, &api::Asset)> {
        self.releases.iter().find_map(|(repository, releases)| {
            releases
                .values()
                .flat_map(|release| &release.assets)
                .find(|asset| asset.id == id)
                .map(|asset| (*repository, asset))
        })
    }

    fn create_asset(
        &mut self,
        repository: u64,
        release: u64,
        create: api::CreateAsset,
        content: Bytes,
        now: Timestamp,
    ) -> Option<api::Asset> {
        let id = self.next_id();
        let file = create.url.is_none();
        let asset = api::Asset {
            id,
            name: create.name,
            label: create.label.filter(|label| !label.is_empty()),
            content_type: file.then(|| "application/octet-stream".to_string()),
            size: file.then_some(content.len() as u64),
            digest: file.then(|| hex(&Sha256::digest(&content))),
            created_at: now,
            url: create.url,
        };
        let release = self.release(repository, release)?;
        release.assets.push(asset.clone());
        release.updated_at = now;
        if file {
            self.asset_contents.insert(id, content);
        }
        Some(asset)
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(super) fn refusal(status: StatusCode, reason: &str) -> Response {
    let refusal = api::Refusal {
        reason: reason.into(),
        scopes: Vec::new(),
    };
    (status, Json(refusal)).into_response()
}

pub(super) async fn create_asset(
    State(forge): State<Forge>,
    Segments((owner, name, id)): Segments<(String, String, u64)>,
    Query(create): Query<api::CreateAsset>,
    headers: HeaderMap,
    content: Bytes,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let now = forge.now();
    let mut state = forge.state();
    if create.url.is_none() {
        let limit = state.limits.asset_size;
        if limit.is_some_and(|limit| content.len() as u64 > limit) {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        }
        let refused = |ending: &String| create.name.ends_with(ending.as_str());
        if state.refused_asset_types.iter().any(refused) {
            return refusal(StatusCode::UNPROCESSABLE_ENTITY, api::ASSET_TYPE);
        }
        if state.limits.asset_links_only {
            return StatusCode::UNPROCESSABLE_ENTITY.into_response();
        }
    }
    let taken = |release: &mut api::Release| {
        let mut names = release.assets.iter().map(|asset| &asset.name);
        names.any(|name| *name == create.name)
    };
    if state.release(repository, id).is_some_and(taken) {
        return StatusCode::CONFLICT.into_response();
    }
    match state.create_asset(repository, id, create, content, now) {
        Some(asset) => (StatusCode::CREATED, Json(asset)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub(super) async fn get_asset(
    State(forge): State<Forge>,
    Segments((owner, name, id, asset)): Segments<(String, String, u64, u64)>,
    headers: HeaderMap,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let release = forge.state().served_release(repository, id);
    let mut assets = release.into_iter().flat_map(|release| release.assets);
    match assets.find(|held| held.id == asset) {
        Some(asset) => Json(asset).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub(super) async fn edit_asset(
    State(forge): State<Forge>,
    Segments((owner, name, id, asset)): Segments<(String, String, u64, u64)>,
    headers: HeaderMap,
    Json(edit): Json<api::EditAsset>,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let now = forge.now();
    let mut state = forge.state();
    let Some(release) = state.release(repository, id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(held) = release.assets.iter_mut().find(|held| held.id == asset) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(name) = edit.name {
        held.name = name;
    }
    if let Some(label) = edit.label {
        held.label = Some(label).filter(|text| !text.is_empty());
    }
    if let Some(url) = edit.url {
        held.url = Some(url);
    }
    let held = held.clone();
    release.updated_at = now;
    Json(held).into_response()
}

pub(super) async fn delete_asset(
    State(forge): State<Forge>,
    Segments((owner, name, id, asset)): Segments<(String, String, u64, u64)>,
    headers: HeaderMap,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let now = forge.now();
    let mut state = forge.state();
    let Some(release) = state.release(repository, id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let before = release.assets.len();
    release.assets.retain(|held| held.id != asset);
    if release.assets.len() == before {
        return StatusCode::NOT_FOUND.into_response();
    }
    release.updated_at = now;
    StatusCode::NO_CONTENT.into_response()
}

/// An asset's download: a redirect to the storage, at a URL that is its own authorization.
pub(super) async fn download_asset(
    State(forge): State<Forge>,
    Segments((owner, name, asset)): Segments<(String, String, u64)>,
    headers: HeaderMap,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let held = forge
        .state()
        .held_asset(asset)
        .is_some_and(|(on, held)| on == repository && held.url.is_none());
    if !held {
        return StatusCode::NOT_FOUND.into_response();
    }
    let signed = signed(forge.storage_url(), "assets", asset);
    (StatusCode::FOUND, [(http::header::LOCATION, signed)]).into_response()
}

/// The URL of a file on the storage, which is its own authorization.
pub(super) fn signed(storage: &Url, kind: &str, id: u64) -> String {
    format!("{storage}{kind}/{id}?signature={}", signature(kind, id))
}

/// The storage's routes, `/assets/{id}?signature=…` and `/attachments/{id}?signature=…`.
async fn stored(State(forge): State<Forge>, request: Request) -> Response {
    if forge.state().limits.storage_throttled {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    if request.headers().contains_key(http::header::AUTHORIZATION) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let path = request.uri().path().trim_start_matches('/');
    let file = path.split_once('/');
    let file = file.and_then(|(kind, id)| Some((kind, id.parse::<u64>().ok()?)));
    let Some((kind, id)) = file else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if request.uri().query() != Some(&format!("signature={}", signature(kind, id))) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let content = match kind {
        "assets" => forge.asset_content(id),
        "attachments" => forge.attachment_content(id),
        _ => None,
    };
    match content {
        Some(content) => content.into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn signature(kind: &str, id: u64) -> String {
    hex(&Sha256::digest(format!("fake-forge-{kind}-{id}")))
}
