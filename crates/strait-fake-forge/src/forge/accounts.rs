// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Accounts: what a test renames, deletes and suspends, whom the forge credits what they wrote
//! to then, and the API's account routes.

use std::collections::{BTreeMap, BTreeSet};

use axum::Json;
use axum::extract::{Path as Segments, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use strait_sdk::protocol::NamespaceKind;

use super::routes::authenticated;
use super::{Forge, ForgeState};
use crate::api;

/// The accounts that aren't what they were.
#[derive(Debug, Default)]
pub(super) struct Accounts {
    /// Those deleted, whose objects are credited to the ghost.
    deleted: BTreeSet<u64>,
    /// Those the API doesn't find, whose objects still credit them.
    suspended: BTreeSet<u64>,
    /// When each was last renamed.
    renamed: BTreeMap<u64, Timestamp>,
    /// Whether the forge lists no accounts, and finds one by its id alone.
    unlisted: bool,
}

impl Forge {
    /// The user `login`, as an issue credits it.
    pub fn who(&self, login: &str) -> api::User {
        self.state().who(login)
    }

    /// Renames the user `login`, as GitHub does: its id and its tokens stay, and everything it
    /// wrote is credited to its new login at once. A user that owns repositories isn't one a
    /// test renames.
    pub fn rename_user(&self, login: &str, to: &str) {
        let now = self.now();
        let mut state = self.state();
        let id = state.who(login).id;
        state.accounts.renamed.insert(id, now);
        assert!(
            !state.repositories.keys().any(|(owner, _)| owner == login),
            "{login:?} owns repositories"
        );
        assert!(!state.namespaces.contains_key(to), "{to:?} is taken");
        let mut namespace = state.namespaces.remove(login).expect("a user's namespace");
        debug_assert_eq!(namespace.id, id);
        namespace.login = to.to_string();
        state.namespaces.insert(to.to_string(), namespace);
        for held in state.tokens.values_mut().filter(|held| *held == login) {
            *held = to.to_string();
        }
        let owned: Vec<_> = state.owners.iter().cloned().collect();
        state.owners = owned
            .into_iter()
            .map(|(organization, owner)| match owner == login {
                true => (organization, to.to_string()),
                false => (organization, owner),
            })
            .collect();
    }

    /// Renames the organization `login`: its id, its owners and its repositories stay, and
    /// nothing answers by its old login but a redirect for each repository.
    pub fn rename_organization(&self, login: &str, to: &str) {
        let mut state = self.state();
        assert!(!state.namespaces.contains_key(to), "{to:?} is taken");
        let mut namespace = state.namespaces.remove(login).expect("an organization");
        assert_eq!(namespace.kind, NamespaceKind::Organization);
        namespace.login = to.to_string();
        state.namespaces.insert(to.to_string(), namespace);
        let owned = std::mem::take(&mut state.owners);
        state.owners = owned
            .into_iter()
            .map(|(organization, owner)| match organization == login {
                true => (to.to_string(), owner),
                false => (organization, owner),
            })
            .collect();
        let held = state
            .repositories
            .keys()
            .filter(|(owner, _)| owner == login);
        let names: Vec<String> = held.map(|(_, name)| name.clone()).collect();
        drop(state);
        for name in names {
            self.transfer(login, &name, to);
        }
    }

    /// Deletes the user `login`: its tokens go with it, its login is free again, and what it
    /// wrote is credited to the ghost.
    pub fn delete_user(&self, login: &str) {
        let mut state = self.state();
        let id = state.who(login).id;
        state.namespaces.remove(login);
        state.tokens.retain(|_, held| held != login);
        state.owners.retain(|(_, owner)| owner != login);
        state.accounts.deleted.insert(id);
    }

    /// Suspends the user `login`: the API finds no such account, and what it wrote still
    /// credits it.
    pub fn suspend_user(&self, login: &str) {
        let mut state = self.state();
        let id = state.who(login).id;
        state.accounts.suspended.insert(id);
    }

    /// Lifts the suspension of the user `login`.
    pub fn reinstate_user(&self, login: &str) {
        let mut state = self.state();
        let id = state.who(login).id;
        state.accounts.suspended.remove(&id);
    }

    /// Sets whether the forge lists accounts, as it does by default, or finds each by its id
    /// alone.
    pub fn list_users(&self, listed: bool) {
        self.state().accounts.unlisted = !listed;
    }
}

impl ForgeState {
    /// The user `login`.
    pub(super) fn who(&self, login: &str) -> api::User {
        let user = self
            .namespaces
            .get(login)
            .filter(|namespace| namespace.kind == NamespaceKind::User)
            .unwrap_or_else(|| panic!("no user {login:?}"));
        api::User {
            id: user.id,
            login: user.login.clone(),
        }
    }

    /// Credits an object to who `user` is now.
    pub(super) fn credit(&self, user: &mut api::User) {
        if self.accounts.deleted.contains(&user.id) {
            *user = api::User {
                id: api::GHOST,
                login: "ghost".into(),
            };
            return;
        }
        let mut namespaces = self.namespaces.values();
        if let Some(now) = namespaces.find(|namespace| namespace.id == user.id) {
            user.login.clone_from(&now.login);
        }
    }

    /// The accounts the API finds: users and organizations, but those suspended.
    fn found(&self) -> impl Iterator<Item = api::User> {
        self.namespaces
            .values()
            .filter(|namespace| !self.accounts.suspended.contains(&namespace.id))
            .map(|namespace| api::User {
                id: namespace.id,
                login: namespace.login.clone(),
            })
    }
}

#[derive(serde::Deserialize)]
pub(super) struct Ids {
    ids: String,
}

/// The accounts of the ids asked for, separated by commas; one the forge doesn't find is left
/// out.
pub(super) async fn list_users(
    State(forge): State<Forge>,
    Query(Ids { ids }): Query<Ids>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authenticated(&forge, &headers) {
        return response;
    }
    let state = forge.state();
    if state.accounts.unlisted {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let ids: BTreeSet<u64> = ids.split(',').filter_map(|id| id.parse().ok()).collect();
    let users: Vec<_> = state
        .found()
        .filter(|user| ids.contains(&user.id))
        .collect();
    Json(users).into_response()
}

#[derive(serde::Deserialize)]
pub(super) struct Since {
    since: Option<Timestamp>,
}

/// One account, or `304` where it wasn't renamed since the time asked for.
pub(super) async fn get_user(
    State(forge): State<Forge>,
    Segments(id): Segments<u64>,
    Query(Since { since }): Query<Since>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authenticated(&forge, &headers) {
        return response;
    }
    let state = forge.state();
    let renamed = state.accounts.renamed.get(&id);
    let unchanged = since.is_some_and(|since| renamed.is_none_or(|renamed| *renamed < since));
    match state.found().find(|user| user.id == id) {
        Some(_) if unchanged => StatusCode::NOT_MODIFIED.into_response(),
        Some(user) => Json(user).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}
