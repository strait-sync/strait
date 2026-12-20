// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Repositories: what a test adds, renames, deletes and pushes to, and the API's
//! repository routes.

use std::path::PathBuf;

use axum::Json;
use axum::extract::{Path as Segments, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use strait_sdk::model::{ObjectFormat, Visibility};
use strait_sdk::protocol::NamespaceKind;

use super::{Forge, ForgeState, authenticated};
use crate::api;

impl Forge {
    /// Adds an empty public repository of `owner`, never pushed to, with `main` as its
    /// default branch, and returns its bare repository's path, which a test may fill.
    pub fn repository(&self, owner: &str, name: &str) -> PathBuf {
        let create = api::CreateRepository {
            name: name.to_string(),
            private: false,
            object_format: ObjectFormat::Sha1,
            default_branch: Some("main".into()),
        };
        self.create(owner, &create)
            .unwrap_or_else(|status| panic!("{owner}/{name} wasn't created: {status}"));
        self.path(owner, name)
    }

    /// Renames `owner/name` to `owner/new_name`, its bare repository with it. It keeps its
    /// id.
    pub fn rename(&self, owner: &str, name: &str, new_name: &str) {
        let mut state = self.state();
        let mut repository = state
            .repositories
            .remove(&(owner.to_string(), name.to_string()))
            .unwrap_or_else(|| panic!("no repository {owner}/{name}"));
        std::fs::rename(self.path(owner, name), self.path(owner, new_name))
            .expect("the bare repository moves");
        repository.name = new_name.to_string();
        state
            .repositories
            .insert((owner.to_string(), new_name.to_string()), repository);
    }

    /// Deletes `owner/name` and its bare repository.
    pub fn delete(&self, owner: &str, name: &str) {
        self.state()
            .repositories
            .remove(&(owner.to_string(), name.to_string()))
            .unwrap_or_else(|| panic!("no repository {owner}/{name}"));
        std::fs::remove_dir_all(self.path(owner, name)).expect("the bare repository goes");
    }

    /// Records a push to `owner/name` at the clock's time, as a test that changed the bare
    /// repository's refs directly tells the forge.
    pub fn pushed(&self, owner: &str, name: &str) {
        let now = self.now();
        let mut state = self.state();
        let repository = state
            .repositories
            .get_mut(&(owner.to_string(), name.to_string()))
            .unwrap_or_else(|| panic!("no repository {owner}/{name}"));
        repository.pushed_at = Some(now);
    }

    /// Changes `owner/name` as `change` does, as its owner would on the forge: to make it a
    /// fork, a template, or give it topics, archive it or change its visibility.
    pub fn update_repository(
        &self,
        owner: &str,
        name: &str,
        change: impl FnOnce(&mut api::Repository),
    ) {
        let mut state = self.state();
        let repository = state
            .repositories
            .get_mut(&(owner.to_string(), name.to_string()))
            .unwrap_or_else(|| panic!("no repository {owner}/{name}"));
        change(repository);
    }

    /// Keeps every repository private from now on, as an instance with Forgejo's
    /// `FORCE_PRIVATE` does: a public one is created private, and a widening is answered
    /// and not applied. The connector reads back what it got.
    pub fn force_private(&self, force: bool) {
        self.state().force_private = force;
    }

    /// Creates every repository public from now on, whatever was asked: a forge that drops
    /// a private create, which no forge Strait knows does. The connector reads back what it
    /// got.
    pub fn force_public(&self, force: bool) {
        self.state().force_public = force;
    }

    /// Refuses every visibility change with `403`, as for an account without the role it
    /// takes, or lifts the refusal.
    pub fn refuse_visibility_changes(&self, refuse: bool) {
        self.state().refuse_visibility = refuse;
    }

    /// The repository `owner/name`, as the forge holds it.
    pub fn get(&self, owner: &str, name: &str) -> Option<api::Repository> {
        self.state()
            .repositories
            .get(&(owner.to_string(), name.to_string()))
            .cloned()
    }

    /// Creates a repository, its bare repository first.
    fn create(
        &self,
        owner: &str,
        create: &api::CreateRepository,
    ) -> Result<api::Repository, StatusCode> {
        if !valid_name(&create.name) {
            return Err(StatusCode::UNPROCESSABLE_ENTITY);
        }
        let key = (owner.to_string(), create.name.clone());
        let now = self.now();
        let mut state = self.state();
        if !state.namespaces.contains_key(owner) {
            return Err(StatusCode::NOT_FOUND);
        }
        if state.repositories.contains_key(&key) {
            return Err(StatusCode::CONFLICT);
        }
        let path = self.path(owner, &create.name);
        let branch = create.default_branch.as_deref().unwrap_or("main");
        let output = std::process::Command::new("git")
            .args(["init", "--quiet", "--bare"])
            .arg(format!("--object-format={}", create.object_format.as_str()))
            .arg(format!("--initial-branch={branch}"))
            .arg(&path)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        if !output.status.success() {
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
        let repository = api::Repository {
            id: state.next_id(),
            owner: owner.to_string(),
            name: create.name.clone(),
            visibility: if (create.private || state.force_private) && !state.force_public {
                Visibility::Private
            } else {
                Visibility::Public
            },
            archived: false,
            object_format: create.object_format,
            default_branch: Some(branch.to_string()),
            description: None,
            created_at: now,
            pushed_at: None,
            features_off: false,
            website: None,
            fork_of: None,
            template: false,
            topics: Vec::new(),
            issue_count: 0,
            issues_updated_at: None,
            label_count: 0,
            labels_updated_at: None,
            milestone_count: 0,
            milestones_updated_at: None,
        };
        state.repositories.insert(key, repository.clone());
        Ok(repository)
    }
}

impl ForgeState {
    /// A repository as the API answers it: with its issues', labels' and milestones'
    /// counts and newest updates.
    fn listed(&self, repository: &api::Repository) -> api::Repository {
        let issues = self.issues.get(&repository.id);
        let labels = self.labels.get(&repository.id);
        let milestones = self.milestones.get(&repository.id);
        api::Repository {
            label_count: labels.map_or(0, |labels| labels.len() as u64),
            labels_updated_at: labels
                .and_then(|labels| labels.values().map(|label| label.updated_at).max()),
            milestone_count: milestones.map_or(0, |milestones| milestones.len() as u64),
            milestones_updated_at: milestones.and_then(|milestones| {
                milestones
                    .values()
                    .map(|milestone| milestone.updated_at)
                    .max()
            }),
            issue_count: issues.map_or(0, |issues| issues.len() as u64),
            issues_updated_at: issues
                .and_then(|issues| issues.values().map(|issue| issue.updated_at).max()),
            ..repository.clone()
        }
    }
}

/// A name the forge takes: letters, digits, `.`, `-` and `_`, never `.` or `..` alone, and
/// not ending in `.git`.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.ends_with(".git")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

pub(super) async fn repositories(
    State(forge): State<Forge>,
    Segments(login): Segments<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authenticated(&forge, &headers) {
        return response;
    }
    let state = forge.state();
    let Some(namespace) = state.namespace(&login) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let repositories = state
        .repositories
        .values()
        .filter(|repository| repository.owner == login)
        .map(|repository| state.listed(repository))
        .collect();
    Json(api::Repositories {
        namespace,
        repositories,
    })
    .into_response()
}

/// Creates a repository. Any account may create one in an organization; a user's
/// personal namespace takes only that user's own.
pub(super) async fn create(
    State(forge): State<Forge>,
    Segments(login): Segments<String>,
    headers: HeaderMap,
    Json(create): Json<api::CreateRepository>,
) -> Response {
    let account = match authenticated(&forge, &headers) {
        Ok(account) => account,
        Err(response) => return response,
    };
    let Some(namespace) = forge.state().namespace(&login) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if namespace.kind == NamespaceKind::User && namespace.id != account.id {
        return StatusCode::FORBIDDEN.into_response();
    }
    match forge.create(&login, &create) {
        Ok(repository) => (StatusCode::CREATED, Json(repository)).into_response(),
        Err(status) => status.into_response(),
    }
}

pub(super) async fn get_repository(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authenticated(&forge, &headers) {
        return response;
    }
    let state = forge.state();
    match state.repositories.get(&(owner, name)) {
        Some(repository) => Json(state.listed(repository)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub(super) async fn edit(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    headers: HeaderMap,
    Json(edit): Json<api::EditRepository>,
) -> Response {
    if let Err(response) = authenticated(&forge, &headers) {
        return response;
    }
    let mut state = forge.state();
    let (force_private, refuse_visibility) = (state.force_private, state.refuse_visibility);
    let Some(repository) = state.repositories.get_mut(&(owner, name)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if edit.private.is_some() && refuse_visibility {
        return StatusCode::FORBIDDEN.into_response();
    }
    // An archived repository takes nothing but its unarchiving, as GitLab refuses a
    // visibility change on an archived project.
    let unarchives = edit.archived == Some(false);
    let changes = edit.features_off.is_some() || edit.website.is_some() || edit.private.is_some();
    if repository.archived && changes && !unarchives {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    if let Some(archived) = edit.archived {
        repository.archived = archived;
    }
    if let Some(features_off) = edit.features_off {
        repository.features_off = features_off;
    }
    if let Some(website) = edit.website {
        repository.website = (website.chars().count() <= api::WEBSITE_LIMIT).then_some(website);
    }
    match edit.private {
        Some(true) => repository.visibility = Visibility::Private,
        Some(false) if !force_private => repository.visibility = Visibility::Public,
        // Answered as done, and not applied.
        Some(false) | None => {}
    }
    Json(repository.clone()).into_response()
}
