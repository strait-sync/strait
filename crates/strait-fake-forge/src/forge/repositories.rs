// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Repositories: what a test adds, renames, transfers, deletes, restores and pushes to,
//! and the API's repository routes.

use std::collections::BTreeMap;
use std::path::PathBuf;

use axum::Json;
use axum::extract::{Path as Segments, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use strait_sdk::model::{ObjectFormat, Visibility};
use strait_sdk::protocol::NamespaceKind;

use super::{Disagreement, Forge, ForgeState, authenticated};
use crate::api;

/// How many of a repository's labels, from its oldest, a listing of the namespace reads the
/// updates of together: those past them are apart.
const FIRST_LABELS: usize = 100;

impl Forge {
    /// Adds an empty public repository of `owner`, never pushed to, with `main` as its
    /// default branch, and returns its bare repository's path, which a test may fill. Its
    /// name may be one the API refuses, such as `docs.git`, standing for a source on a forge
    /// whose names follow other rules.
    pub fn repository(&self, owner: &str, name: &str) -> PathBuf {
        self.repository_in(owner, name, ObjectFormat::Sha1)
    }

    /// The same repository, in `object_format`.
    pub fn repository_in(&self, owner: &str, name: &str, object_format: ObjectFormat) -> PathBuf {
        let create = api::CreateRepository {
            name: name.to_string(),
            private: false,
            object_format,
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
        self.move_repository(&mut state, owner, name, new_name)
            .unwrap_or_else(|status| panic!("{owner}/{name} wasn't renamed: {status}"));
    }

    /// Moves `owner/name` to `owner/new_name`, its bare repository with it, keeping its id:
    /// `404` for no such repository, `409` when another holds the new name, `422` for a
    /// name the forge refuses.
    fn move_repository(
        &self,
        state: &mut ForgeState,
        owner: &str,
        name: &str,
        new_name: &str,
    ) -> Result<(), StatusCode> {
        if name == new_name {
            return Ok(());
        }
        if !api::valid_name(new_name) {
            return Err(StatusCode::UNPROCESSABLE_ENTITY);
        }
        let new_key = (owner.to_string(), new_name.to_string());
        if state.repositories.contains_key(&new_key) {
            return Err(StatusCode::CONFLICT);
        }
        let old_key = (owner.to_string(), name.to_string());
        if !state.repositories.contains_key(&old_key) {
            return Err(StatusCode::NOT_FOUND);
        }
        // The bare repository first: a move that fails leaves the repository as it was.
        std::fs::rename(self.path(owner, name), self.path(owner, new_name))
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let mut repository = state
            .repositories
            .remove(&old_key)
            .expect("checked above, under the lock");
        repository.name = new_name.to_string();
        state.redirects.remove(&new_key);
        state.capabilities.moved(&old_key, &new_key);
        state.repositories.insert(new_key, repository);
        Ok(())
    }

    /// Runs `git` on `owner/name`'s bare repository.
    pub(super) fn git(
        &self,
        owner: &str,
        name: &str,
        args: &[&str],
    ) -> Result<std::process::Output, StatusCode> {
        std::process::Command::new("git")
            .args(args)
            .env("GIT_DIR", self.path(owner, name))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
    }

    /// Whether `owner/name`'s bare repository holds `branch`.
    fn holds_branch(&self, owner: &str, name: &str, branch: &str) -> bool {
        let reference = format!("refs/heads/{branch}");
        self.git(
            owner,
            name,
            &["rev-parse", "--verify", "--quiet", &reference],
        )
        .is_ok_and(|held| held.status.success())
    }

    /// Makes `branch` the default of `owner/name`'s bare repository: `422` for a branch it
    /// doesn't hold.
    fn set_default_branch(&self, owner: &str, name: &str, branch: &str) -> Result<(), StatusCode> {
        if !self.holds_branch(owner, name, branch) {
            return Err(StatusCode::UNPROCESSABLE_ENTITY);
        }
        let reference = format!("refs/heads/{branch}");
        if !self
            .git(owner, name, &["symbolic-ref", "HEAD", &reference])?
            .status
            .success()
        {
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
        Ok(())
    }

    /// Deletes `owner/name`. The forge keeps it aside, with its id, its issues and its bare
    /// repository, for [`Forge::restore`], as GitHub keeps a deleted repository for 90 days.
    pub fn delete(&self, owner: &str, name: &str) {
        let mut state = self.state();
        self.remove(&mut state, owner, name)
            .unwrap_or_else(|status| panic!("{owner}/{name} wasn't deleted: {status}"));
    }

    /// Brings back the repository last deleted from `owner/name`, at that path, with its id,
    /// its issues and its bare repository.
    pub fn restore(&self, owner: &str, name: &str) {
        let mut state = self.state();
        let id = state
            .deleted
            .values()
            .filter(|repository| repository.owner == owner && repository.name == name)
            .map(|repository| repository.id)
            .max()
            .unwrap_or_else(|| panic!("nothing was deleted from {owner}/{name}"));
        let key = (owner.to_string(), name.to_string());
        assert!(
            !state.repositories.contains_key(&key),
            "{owner}/{name} is taken"
        );
        std::fs::rename(self.deleted_path(id), self.path(owner, name))
            .expect("the bare repository comes back");
        let repository = state.deleted.remove(&id).expect("found above");
        state.redirects.remove(&key);
        state.repositories.insert(key, repository);
    }

    /// Transfers `owner/name` to the namespace `new_owner`, its bare repository with it,
    /// keeping its id and its issues. The old path answers a redirect to the repository's
    /// id, as GitHub's does, until a repository takes the path.
    pub fn transfer(&self, owner: &str, name: &str, new_owner: &str) {
        let mut state = self.state();
        assert!(
            state.namespaces.contains_key(new_owner),
            "no namespace {new_owner:?}"
        );
        let (old_key, new_key) = (
            (owner.to_string(), name.to_string()),
            (new_owner.to_string(), name.to_string()),
        );
        assert!(
            !state.repositories.contains_key(&new_key),
            "{new_owner}/{name} is taken"
        );
        assert!(
            state.repositories.contains_key(&old_key),
            "no repository {owner}/{name}"
        );
        std::fs::create_dir_all(self.shared.root.join(new_owner))
            .expect("the new namespace's directory is made");
        std::fs::rename(self.path(owner, name), self.path(new_owner, name))
            .expect("the bare repository moves");
        let mut repository = state.repositories.remove(&old_key).expect("checked above");
        repository.owner = new_owner.to_string();
        state.redirects.remove(&new_key);
        state.capabilities.moved(&old_key, &new_key);
        state.redirects.insert(old_key, repository.id);
        state.repositories.insert(new_key, repository);
    }

    /// Deletes `owner/name`, its bare repository set aside for a restore: `404` for no such
    /// repository.
    fn remove(&self, state: &mut ForgeState, owner: &str, name: &str) -> Result<(), StatusCode> {
        let key = (owner.to_string(), name.to_string());
        let Some(repository) = state.repositories.get(&key) else {
            return Err(StatusCode::NOT_FOUND);
        };
        let aside = self.deleted_path(repository.id);
        std::fs::create_dir_all(aside.parent().expect("a deleted path has a parent"))
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        std::fs::rename(self.path(owner, name), &aside)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let repository = state.repositories.remove(&key).expect("checked above");
        state.deleted.insert(repository.id, repository);
        Ok(())
    }

    /// Where a deleted repository's bare repository waits for a restore: under a directory
    /// no namespace can be named, since a login never starts with a dot.
    fn deleted_path(&self, id: u64) -> PathBuf {
        self.shared.root.join(".deleted").join(format!("{id}.git"))
    }

    /// Records a push to `owner/name` at the clock's time, as a test that changed the bare
    /// repository's refs directly tells the forge, and runs its workflows.
    pub fn pushed(&self, owner: &str, name: &str) {
        let now = self.now();
        self.update_repository(owner, name, |repository| {
            repository.pushed_at = Some(now);
        });
        self.run_pushed(owner, name);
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

    /// Has the user `login` collaborate on `owner/name`, which another owns: no listing of what
    /// the user owns holds it.
    pub fn collaborate(&self, login: &str, owner: &str, name: &str) {
        let mut state = self.state();
        state.repository_id(owner, name);
        let repository = (owner.to_string(), name.to_string());
        state.collaborations.insert((login.to_string(), repository));
    }

    /// Sets how many repositories the namespace `login` may hold, of its own.
    pub fn set_repository_limit(&self, login: &str, limit: Option<u64>) {
        let mut state = self.state();
        match limit {
            Some(limit) => state.repository_limits.insert(login.to_string(), limit),
            None => state.repository_limits.remove(login),
        };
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

    /// The names of the repositories the namespace `owner` holds.
    pub fn repositories_of(&self, owner: &str) -> Vec<String> {
        let state = self.state();
        let held = state.repositories.keys().filter(|(held, _)| held == owner);
        held.map(|(_, name)| name.clone()).collect()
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
        let key = (owner.to_string(), create.name.clone());
        let now = self.now();
        let mut state = self.state();
        if !state.namespaces.contains_key(owner) {
            return Err(StatusCode::NOT_FOUND);
        }
        if state.repositories.contains_key(&key) {
            return Err(StatusCode::CONFLICT);
        }
        if state.limits.sha1_only && create.object_format != ObjectFormat::Sha1 {
            return Err(StatusCode::UNPROCESSABLE_ENTITY);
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
            creator: None,
            pushed_at: None,
            size: None,
            features_off: false,
            website: None,
            lfs_off: false,
            fork_of: None,
            template: false,
            topics: Vec::new(),
            issue_count: 0,
            issues_updated_at: None,
            label_count: 0,
            labels_updated_at: None,
            labels_updated_beyond: None,
            milestone_count: 0,
            milestones_updated_at: None,
            release_count: 0,
            releases_updated_at: None,
            relation_change: 0,
        };
        state.redirects.remove(&key);
        state.repositories.insert(key, repository.clone());
        Ok(repository)
    }
}

impl ForgeState {
    /// A repository as the API answers it: with its issues', labels' and milestones'
    /// counts and newest updates.
    fn listed(&self, repository: &api::Repository) -> api::Repository {
        let issues = self.issue_signals(repository.id);
        let labels = self.labels.get(&repository.id);
        let milestones = self.milestones.get(&repository.id);
        let releases = self.releases.get(&repository.id);
        let label_updates = || {
            let labels = labels.into_iter().flat_map(BTreeMap::values);
            labels.map(|label| label.updated_at)
        };
        api::Repository {
            release_count: releases.map_or(0, |releases| releases.len() as u64),
            releases_updated_at: releases
                .and_then(|releases| releases.values().map(|release| release.updated_at).max()),
            label_count: labels.map_or(0, |labels| labels.len() as u64),
            labels_updated_at: label_updates().take(FIRST_LABELS).max(),
            labels_updated_beyond: label_updates().skip(FIRST_LABELS).max(),
            milestone_count: milestones.map_or(0, |milestones| milestones.len() as u64),
            milestones_updated_at: milestones.and_then(|milestones| {
                milestones
                    .values()
                    .map(|milestone| milestone.updated_at)
                    .max()
            }),
            issue_count: issues.count,
            issues_updated_at: issues.updated_at,
            relation_change: issues.relation_change,
            ..repository.clone()
        }
    }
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
    let collaborates = |repository: &api::Repository| {
        let key = (repository.owner.clone(), repository.name.clone());
        state.disagrees(Disagreement::CollaborationsListed)
            && state.collaborations.contains(&(login.clone(), key))
    };
    let repositories = state
        .repositories
        .values()
        .filter(|repository| repository.owner == login || collaborates(repository))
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
    // An organization takes a repository from an Owner or an account it lets create one.
    if namespace.kind == NamespaceKind::Organization
        && !forge.state().role(&namespace, &account.login).can_create
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let taken_anyway = forge.state().disagrees(Disagreement::TakesRefusedNames);
    let refuses_dotted = forge.state().disagrees(Disagreement::RefusesDottedNames);
    if refuses_dotted && create.name.starts_with('.') {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    if !api::valid_name(&create.name) && !(taken_anyway && create.name.ends_with(".git")) {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    let (full, unsaid, fails) = {
        let state = forge.state();
        let held = state
            .repositories
            .keys()
            .filter(|(owner, _)| *owner == login);
        let held = held.count() as u64;
        let limits = [
            state.limits.repositories,
            state.repository_limits.get(&login).copied(),
        ];
        (
            limits.into_iter().flatten().any(|limit| held >= limit),
            state.disagrees(Disagreement::FullIs422),
            state.limits.fail_past_repositories,
        )
    };
    if full && fails {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    if full && unsaid {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    if full {
        let refusal = api::Refusal {
            scopes: Vec::new(),
            reason: api::NAMESPACE_FULL.into(),
        };
        return (StatusCode::FORBIDDEN, Json(refusal)).into_response();
    }
    match forge.create(&login, &create) {
        Ok(mut repository) => {
            repository.creator = Some(account.id);
            let key = (login, repository.name.clone());
            if let Some(held) = forge.state().repositories.get_mut(&key) {
                held.creator = repository.creator;
            }
            (StatusCode::CREATED, Json(repository)).into_response()
        }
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
    let key = (owner, name);
    match (state.repositories.get(&key), state.redirects.get(&key)) {
        (Some(repository), _) => Json(state.listed(repository)).into_response(),
        (None, Some(id)) if state.disagrees(Disagreement::MovesAreSilent) => {
            let mut held = state.repositories.values();
            match held.find(|repository| repository.id == *id) {
                Some(repository) => Json(state.listed(repository)).into_response(),
                None => StatusCode::NOT_FOUND.into_response(),
            }
        }
        // The old path of a transferred repository, as GitHub answers it.
        (None, Some(id)) => {
            let location = forge
                .url()
                .join(&format!("api/repository-ids/{id}"))
                .expect("an id makes a path");
            (
                StatusCode::MOVED_PERMANENTLY,
                [(http::header::LOCATION, location.to_string())],
            )
                .into_response()
        }
        (None, None) => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Deletes a repository, which only an owner of its namespace may: `403` for anyone else,
/// as Forgejo refuses an account without `is_owner`.
pub(super) async fn delete_repository(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let account = match authenticated(&forge, &headers) {
        Ok(account) => account,
        Err(response) => return response,
    };
    let mut state = forge.state();
    let Some(namespace) = state.namespace(&owner) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !state
        .repositories
        .contains_key(&(owner.clone(), name.clone()))
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let owns = match namespace.kind {
        NamespaceKind::User => namespace.login == account.login,
        NamespaceKind::Organization => state.owners.contains(&(owner.clone(), account.login)),
    };
    if !owns {
        let status = match state.disagrees(Disagreement::LesserRoleIs404) {
            true => StatusCode::NOT_FOUND,
            false => StatusCode::FORBIDDEN,
        };
        return status.into_response();
    }
    match forge.remove(&mut state, &owner, &name) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(status) => status.into_response(),
    }
}

/// The repository with an id, wherever its path is now: `401` for one whose access was taken
/// away, as at its path.
pub(super) async fn by_id(
    State(forge): State<Forge>,
    Segments(id): Segments<u64>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authenticated(&forge, &headers) {
        return response;
    }
    let state = forge.state();
    match state
        .repositories
        .values()
        .find(|repository| repository.id == id)
    {
        Some(repository) => {
            let key = (repository.owner.clone(), repository.name.clone());
            if state.revoked.contains(&key) {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            Json(state.listed(repository)).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Edits a repository: everything the edit names is checked before anything changes, so a
/// refused edit changes nothing.
pub(super) async fn edit(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    headers: HeaderMap,
    Json(edit): Json<api::EditRepository>,
) -> Response {
    let account = match authenticated(&forge, &headers) {
        Ok(account) => account,
        Err(response) => return response,
    };
    let mut state = forge.state();
    let cannot_change_visibility = state.namespace(&owner).is_some_and(|namespace| {
        state
            .role(&namespace, &account.login)
            .cannot_change_visibility
    });
    let force_private = state.force_private;
    let refuse_visibility = state.refuse_visibility || cannot_change_visibility;
    let Some(repository) = state.repositories.get(&(owner.clone(), name.clone())) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if edit.private.is_some() && refuse_visibility {
        return StatusCode::FORBIDDEN.into_response();
    }
    // An archived repository takes nothing but its unarchiving, as GitLab refuses a
    // visibility change on an archived project.
    let unarchives = edit.archived == Some(false);
    let changes = edit.features_off.is_some()
        || edit.website.is_some()
        || edit.lfs_off.is_some()
        || edit.private.is_some()
        || edit.name.is_some()
        || edit.description.is_some()
        || edit.topics.is_some()
        || edit.default_branch.is_some();
    if repository.archived && changes && !unarchives {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    if let Some(new_name) = &edit.name
        && new_name != &name
        && (!api::valid_name(new_name)
            || state
                .repositories
                .contains_key(&(owner.clone(), new_name.clone())))
    {
        return if api::valid_name(new_name) {
            StatusCode::CONFLICT
        } else {
            StatusCode::UNPROCESSABLE_ENTITY
        }
        .into_response();
    }
    if let Some(branch) = &edit.default_branch
        && !forge.holds_branch(&owner, &name, branch)
    {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    // The move first, which can fail: the default branch is set at the path it moved to.
    let name = match &edit.name {
        Some(new_name) => match forge.move_repository(&mut state, &owner, &name, new_name) {
            Ok(()) => new_name.clone(),
            Err(status) => return status.into_response(),
        },
        None => name,
    };
    if let Some(branch) = &edit.default_branch
        && let Err(status) = forge.set_default_branch(&owner, &name, branch)
    {
        return status.into_response();
    }
    let longest = match state.disagrees(Disagreement::ShorterTopics) {
        true => api::TOPIC_LIMIT - 1,
        false => api::TOPIC_LIMIT,
    };
    let repository = state
        .repositories
        .get_mut(&(owner, name))
        .expect("checked above, and moved under the lock");
    if let Some(branch) = edit.default_branch {
        repository.default_branch = Some(branch);
    }
    if let Some(description) = edit.description {
        repository.description = (!description.is_empty()).then_some(description);
    }
    if let Some(topics) = edit.topics {
        repository.topics = topics
            .into_iter()
            .filter(|topic| api::valid_topic(topic) && topic.len() <= longest)
            .collect();
    }
    if let Some(archived) = edit.archived {
        repository.archived = archived;
    }
    if let Some(features_off) = edit.features_off {
        repository.features_off = features_off;
    }
    if let Some(lfs_off) = edit.lfs_off {
        repository.lfs_off = lfs_off;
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
