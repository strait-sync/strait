// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Releases and their assets: what a test publishes, edits and limits, the API's release
//! routes, and the storage an asset's download is redirected to.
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
    /// Publishes a release on the tag `tag` of `owner/name`, by the user `author`, dated by
    /// the clock, with no name and no body, and returns its id. The tag is a name alone: a
    /// test's release may be on one its repository doesn't hold.
    pub fn create_release(&self, owner: &str, name: &str, author: &str, tag: &str) -> u64 {
        let now = self.now();
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        let author = state
            .namespaces
            .get(author)
            .map(|namespace| api::User {
                id: namespace.id,
                login: namespace.login.clone(),
            })
            .unwrap_or_else(|| panic!("no user {author:?}"));
        let create = api::CreateRelease {
            tag: tag.to_string(),
            name: None,
            body: None,
            draft: false,
            prerelease: false,
            published_at: None,
        };
        state.create_release(repository, author, create, now).id
    }

    /// Changes the release `id` of `owner/name`, its assets included, which moves its update
    /// date to the clock's time.
    pub fn edit_release(
        &self,
        owner: &str,
        name: &str,
        id: u64,
        edit: impl FnOnce(&mut api::Release),
    ) {
        let now = self.now();
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        let release = state
            .release(repository, id)
            .unwrap_or_else(|| panic!("no release {id} on {owner}/{name}"));
        edit(release);
        release.updated_at = now;
    }

    /// Deletes the release `id` of `owner/name` with its assets. Its tag stays.
    pub fn delete_release(&self, owner: &str, name: &str, id: u64) {
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        let removed = state
            .releases
            .get_mut(&repository)
            .and_then(|releases| releases.remove(&id));
        assert!(removed.is_some(), "no release {id} on {owner}/{name}");
    }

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

    /// The releases of `owner/name` with their assets, drafts included, by id.
    pub fn releases(&self, owner: &str, name: &str) -> Vec<api::Release> {
        let state = self.state();
        let mut releases = state.served_releases(state.repository_id(owner, name));
        releases.sort_by_key(|release| release.id);
        releases
    }

    /// The bytes of the asset `id`, while a release holds it.
    pub fn asset_content(&self, id: u64) -> Option<Bytes> {
        let state = self.state();
        state.held_asset(id)?;
        state.asset_contents.get(&id).cloned()
    }

    /// Makes the release `id` the latest of `owner/name`, or leaves it to the forge, which
    /// takes the one last published that is no prerelease.
    pub fn set_latest_release(&self, owner: &str, name: &str, id: Option<u64>) {
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        match id {
            Some(id) => state.latest_releases.insert(repository, id),
            None => state.latest_releases.remove(&repository),
        };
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

    /// Whether the bare repository of `owner/name` holds the tag `tag`.
    fn holds_tag(&self, owner: &str, name: &str, tag: &str) -> bool {
        let reference = format!("refs/tags/{tag}");
        self.git(
            owner,
            name,
            &["rev-parse", "--verify", "--quiet", &reference],
        )
        .is_ok_and(|held| held.status.success())
    }
}

/// What a test made of the types of asset a forge takes: the endings it refuses.
pub(super) type RefusedTypes = BTreeSet<String>;

impl ForgeState {
    fn release(&mut self, repository: u64, id: u64) -> Option<&mut api::Release> {
        self.releases.get_mut(&repository)?.get_mut(&id)
    }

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

    /// A repository's releases as the API serves them, newest first, each saying whether it is
    /// the latest.
    fn served_releases(&self, repository: u64) -> Vec<api::Release> {
        let mut releases: Vec<api::Release> = self
            .releases
            .get(&repository)
            .map(|releases| releases.values().cloned().collect())
            .unwrap_or_default();
        releases.sort_by_key(|release| std::cmp::Reverse((release.published_at, release.id)));
        let chosen = self.latest_releases.get(&repository).copied();
        let public = |release: &&api::Release| !release.draft && !release.prerelease;
        let latest = chosen.or_else(|| releases.iter().find(public).map(|release| release.id));
        for release in &mut releases {
            release.latest = !release.draft && latest == Some(release.id);
        }
        releases
    }

    fn served_release(&self, repository: u64, id: u64) -> Option<api::Release> {
        self.served_releases(repository)
            .into_iter()
            .find(|release| release.id == id)
    }

    fn create_release(
        &mut self,
        repository: u64,
        author: api::User,
        create: api::CreateRelease,
        now: Timestamp,
    ) -> api::Release {
        let id = self.next_id();
        let release = api::Release {
            id,
            tag: create.tag,
            name: create.name.filter(|text| !text.is_empty()),
            body: create.body.filter(|text| !text.is_empty()),
            author: Some(author),
            draft: create.draft,
            prerelease: create.prerelease,
            latest: false,
            published_at: create.published_at.or(Some(now)).filter(|_| !create.draft),
            updated_at: now,
            assets: Vec::new(),
        };
        self.releases
            .entry(repository)
            .or_default()
            .insert(id, release.clone());
        release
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

fn refusal(status: StatusCode, reason: &str) -> Response {
    let refusal = api::Refusal {
        reason: reason.into(),
        scopes: Vec::new(),
    };
    (status, Json(refusal)).into_response()
}

pub(super) async fn list_releases(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let drafts = forge.may_push(&owner, &name);
    let mut releases = forge.state().served_releases(repository);
    releases.retain(|release| drafts || !release.draft);
    Json(releases).into_response()
}

pub(super) async fn create_release(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    headers: HeaderMap,
    Json(create): Json<api::CreateRelease>,
) -> Response {
    let (account, repository) = match issues_of(&forge, &headers, &owner, &name) {
        Ok(found) => found,
        Err(response) => return response,
    };
    if !forge.holds_tag(&owner, &name, &create.tag) {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    let now = forge.now();
    let mut state = forge.state();
    let taken = |releases: &std::collections::BTreeMap<u64, api::Release>| {
        releases.values().any(|release| release.tag == create.tag)
    };
    if state.releases.get(&repository).is_some_and(taken) {
        return StatusCode::CONFLICT.into_response();
    }
    let author = api::User {
        id: account.id,
        login: account.login,
    };
    let id = state.create_release(repository, author, create, now).id;
    let release = state.served_release(repository, id);
    (StatusCode::CREATED, Json(release)).into_response()
}

pub(super) async fn get_release(
    State(forge): State<Forge>,
    Segments((owner, name, id)): Segments<(String, String, u64)>,
    headers: HeaderMap,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let drafts = forge.may_push(&owner, &name);
    let release = forge.state().served_release(repository, id);
    match release.filter(|release| drafts || !release.draft) {
        Some(release) => Json(release).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub(super) async fn edit_release(
    State(forge): State<Forge>,
    Segments((owner, name, id)): Segments<(String, String, u64)>,
    headers: HeaderMap,
    Json(edit): Json<api::EditRelease>,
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
    if let Some(name) = edit.name {
        release.name = Some(name).filter(|text| !text.is_empty());
    }
    if let Some(body) = edit.body {
        release.body = Some(body).filter(|text| !text.is_empty());
    }
    if let Some(prerelease) = edit.prerelease {
        release.prerelease = prerelease;
    }
    if let Some(published_at) = edit.published_at {
        release.published_at = Some(published_at);
    }
    release.updated_at = now;
    Json(state.served_release(repository, id)).into_response()
}

pub(super) async fn delete_release(
    State(forge): State<Forge>,
    Segments((owner, name, id)): Segments<(String, String, u64)>,
    headers: HeaderMap,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let mut state = forge.state();
    let removed = state
        .releases
        .get_mut(&repository)
        .and_then(|releases| releases.remove(&id));
    match removed {
        Some(_) => StatusCode::NO_CONTENT.into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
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
    let signed = format!(
        "{}assets/{asset}?signature={}",
        forge.shared.storage,
        signature(asset)
    );
    (StatusCode::FOUND, [(http::header::LOCATION, signed)]).into_response()
}

/// The storage's one route, `/assets/{id}?signature=…`.
async fn stored(State(forge): State<Forge>, request: Request) -> Response {
    if request.headers().contains_key(http::header::AUTHORIZATION) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let asset = request
        .uri()
        .path()
        .strip_prefix("/assets/")
        .and_then(|id| id.parse::<u64>().ok());
    let Some(asset) = asset else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if request.uri().query() != Some(&format!("signature={}", signature(asset))) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match forge.asset_content(asset) {
        Some(content) => content.into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn signature(asset: u64) -> String {
    hex(&Sha256::digest(format!("fake-forge-asset-{asset}")))
}
