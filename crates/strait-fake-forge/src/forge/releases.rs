// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Releases: what a test publishes and edits, and the API's release routes. What is an asset's
//! own is in [`super::assets`].

use axum::Json;
use axum::extract::{Path as Segments, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;

use super::assets::refusal;
use super::issues::issues_of;
use super::{Disagreement, Forge, ForgeState};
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

    /// The releases of `owner/name` with their assets, drafts included, by id.
    pub fn releases(&self, owner: &str, name: &str) -> Vec<api::Release> {
        let state = self.state();
        let mut releases = state.served_releases(state.repository_id(owner, name));
        releases.sort_by_key(|release| release.id);
        releases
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

    /// When the tag `tag` was made, or the commit it is on without a tagger.
    fn tag_date(&self, owner: &str, name: &str, tag: &str) -> Option<Timestamp> {
        let reference = format!("refs/tags/{tag}");
        let format = "--format=%(creatordate:unix)";
        let dated = self.git(owner, name, &["for-each-ref", format, &reference]);
        let dated = String::from_utf8(dated.ok()?.stdout).ok()?;
        Timestamp::from_second(dated.trim().parse().ok()?).ok()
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

impl ForgeState {
    pub(super) fn release(&mut self, repository: u64, id: u64) -> Option<&mut api::Release> {
        self.releases.get_mut(&repository)?.get_mut(&id)
    }

    /// A release's title as the forge keeps it, by the limit an issue's has, or the answer that
    /// refuses it.
    fn release_title(&self, title: Option<String>) -> Result<Option<String>, Response> {
        let limited = !self.disagrees(Disagreement::ReleaseTitlesUnlimited);
        match title {
            Some(title) if limited => match self.kept_title(title) {
                Some(kept) => Ok(Some(kept)),
                None => Err(refusal(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    api::TITLE_TOO_LONG,
                )),
            },
            title => Ok(title),
        }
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
            release.author.iter_mut().for_each(|user| self.credit(user));
        }
        releases
    }

    pub(super) fn served_release(&self, repository: u64, id: u64) -> Option<api::Release> {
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
    Json(mut create): Json<api::CreateRelease>,
) -> Response {
    let (account, repository) = match issues_of(&forge, &headers, &owner, &name) {
        Ok(found) => found,
        Err(response) => return response,
    };
    if !forge.holds_tag(&owner, &name, &create.tag) {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    let now = forge.now();
    if create.published_at.is_none() && forge.state().disagrees(Disagreement::ReleasesDatedByTag) {
        create.published_at = forge.tag_date(&owner, &name, &create.tag);
    }
    let mut state = forge.state();
    create.name = match state.release_title(create.name) {
        Ok(title) => title,
        Err(refused) => return refused,
    };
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
    let title = match state.release_title(edit.name) {
        Ok(title) => title,
        Err(refused) => return refused,
    };
    let Some(release) = state.release(repository, id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(name) = title {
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
