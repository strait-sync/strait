// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Comments: what a test writes, edits and scripts faults for, and the API's comment
//! routes. A comment written or edited moves its issue's update date, as on GitHub, so a
//! source's delta read finds it.

use axum::Json;
use axum::extract::{Path as Segments, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use strait_sdk::model::ObjectKind;

use super::issues::issues_of;
use super::{Disagreement, Forge, ForgeState};
use crate::api;

impl Forge {
    /// Writes a comment on the issue `number` of `owner/name` by the user `author`, dated by
    /// the clock, and returns its id.
    pub fn comment(&self, owner: &str, name: &str, number: u64, author: &str, body: &str) -> u64 {
        let now = self.now();
        let mut state = self.state();
        let author = state
            .namespaces
            .get(author)
            .map(|namespace| api::User {
                id: namespace.id,
                login: namespace.login.clone(),
            })
            .unwrap_or_else(|| panic!("no user {author:?}"));
        let repository = state.repository_id(owner, name);
        state
            .create_comment(
                repository,
                number,
                Some(author),
                body.to_string(),
                (now, now),
            )
            .unwrap_or_else(|| panic!("no issue {owner}/{name}#{number}"))
            .id
    }

    /// Changes the comment `id` of `owner/name`, which moves its update date and its issue's
    /// to the clock's time.
    pub fn edit_comment(
        &self,
        owner: &str,
        name: &str,
        id: u64,
        edit: impl FnOnce(&mut api::Comment),
    ) {
        let now = self.now();
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        let comment = state
            .comments
            .get_mut(&repository)
            .and_then(|comments| comments.get_mut(&id))
            .unwrap_or_else(|| panic!("no comment {id} on {owner}/{name}"));
        edit(comment);
        comment.updated_at = now;
        let number = comment.issue;
        state.touch_issue(repository, number, now);
    }

    /// Sets the reactions on the comment `id` of `owner/name` and moves no date, as GitHub
    /// does: a reaction alone isn't a change a delta read sees (SCOPE-21).
    pub fn react_to_comment(
        &self,
        owner: &str,
        name: &str,
        id: u64,
        reactions: Vec<api::Reaction>,
    ) {
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        state
            .comments
            .get_mut(&repository)
            .and_then(|comments| comments.get_mut(&id))
            .unwrap_or_else(|| panic!("no comment {id} on {owner}/{name}"))
            .reactions = reactions;
    }

    /// Deletes the comment `id` of `owner/name`, which moves no date, as on GitHub.
    pub fn delete_comment(&self, owner: &str, name: &str, id: u64) {
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        let removed = state
            .comments
            .get_mut(&repository)
            .and_then(|comments| comments.remove(&id));
        assert!(removed.is_some(), "no comment {id} on {owner}/{name}");
    }

    /// Serves the comment `id` without its author, in listings and on its own, until set
    /// readable again: a comment a source can't read whole.
    pub fn set_comment_unreadable(&self, id: u64, unreadable: bool) {
        let mut state = self.state();
        if unreadable {
            state.unreadable_comments.insert(id);
        } else {
            state.unreadable_comments.remove(&id);
        }
    }

    /// The comments on the issue `number` of `owner/name`, oldest first.
    pub fn comments(&self, owner: &str, name: &str, number: u64) -> Vec<api::Comment> {
        let state = self.state();
        let repository = state.repository_id(owner, name);
        state.comments_on(repository, number)
    }
}

impl ForgeState {
    /// The comments on one issue, oldest first.
    pub(super) fn comments_on(&self, repository: u64, number: u64) -> Vec<api::Comment> {
        self.comments
            .get(&repository)
            .into_iter()
            .flat_map(|comments| comments.values())
            .filter(|comment| comment.issue == number)
            .cloned()
            .collect()
    }

    /// A comment as the API serves it: without its author when a test made it unreadable.
    fn served_comment(&self, comment: &api::Comment) -> api::Comment {
        let mut served = comment.clone();
        served.author.iter_mut().for_each(|user| self.credit(user));
        if self.unreadable_comments.contains(&comment.id) {
            served.author = None;
        }
        served
    }

    /// Writes a comment on an issue, if there is one at that number.
    fn create_comment(
        &mut self,
        repository: u64,
        number: u64,
        author: Option<api::User>,
        body: String,
        (created_at, now): (Timestamp, Timestamp),
    ) -> Option<api::Comment> {
        if !self
            .issues
            .get(&repository)
            .is_some_and(|issues| issues.contains_key(&number))
        {
            return None;
        }
        let (body, ran_command) = self.stored_text(Some(body), ObjectKind::Comment);
        let comment = api::Comment {
            id: self.next_id(),
            issue: number,
            author,
            body,
            created_at,
            updated_at: now,
            minimized: None,
            reactions: Vec::new(),
            ran_command,
        };
        self.comments
            .entry(repository)
            .or_default()
            .insert(comment.id, comment.clone());
        self.touch_issue(repository, number, now);
        Some(comment)
    }

    /// Moves the comments of an issue that was transferred, each a new one on its successor.
    /// Places are by repository id and number.
    pub(super) fn move_comments(&mut self, from: (u64, u64), to: (u64, u64)) {
        for comment in self.comments_on(from.0, from.1) {
            if let Some(comments) = self.comments.get_mut(&from.0) {
                comments.remove(&comment.id);
            }
            let id = self.next_id();
            let moved = api::Comment {
                id,
                issue: to.1,
                ..comment
            };
            self.comments.entry(to.0).or_default().insert(id, moved);
        }
    }

    /// Moves an issue's update date, as a comment on it does on GitHub.
    fn touch_issue(&mut self, repository: u64, number: u64, now: Timestamp) {
        if self.disagrees(Disagreement::CommentsMoveNoDate) {
            return;
        }
        if let Some(issue) = self
            .issues
            .get_mut(&repository)
            .and_then(|issues| issues.get_mut(&number))
        {
            issue.updated_at = now;
        }
    }
}

pub(super) async fn list_comments(
    State(forge): State<Forge>,
    Segments((owner, name, number)): Segments<(String, String, u64)>,
    headers: HeaderMap,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let state = forge.state();
    if !state
        .issues
        .get(&repository)
        .is_some_and(|issues| issues.contains_key(&number))
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let comments = state.comments_on(repository, number);
    let served: Vec<_> = comments
        .iter()
        .map(|comment| state.served_comment(comment))
        .collect();
    Json(served).into_response()
}

pub(super) async fn create_comment(
    State(forge): State<Forge>,
    Segments((owner, name, number)): Segments<(String, String, u64)>,
    headers: HeaderMap,
    Json(create): Json<api::CreateComment>,
) -> Response {
    let (account, repository) = match issues_of(&forge, &headers, &owner, &name) {
        Ok(found) => found,
        Err(response) => return response,
    };
    let now = forge.now();
    let mut state = forge.state();
    if create.body.contains('\0') {
        return state.nul_refused().into_response();
    }
    let owns = state.owners.contains(&(owner, account.login.clone()));
    let created_at = create.created_at.filter(|_| owns).unwrap_or(now);
    let author = Some(api::User {
        id: account.id,
        login: account.login,
    });
    let dates = (created_at, now);
    match state.create_comment(repository, number, author, create.body, dates) {
        Some(comment) => (StatusCode::CREATED, Json(comment)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub(super) async fn get_comment(
    State(forge): State<Forge>,
    Segments((owner, name, id)): Segments<(String, String, u64)>,
    headers: HeaderMap,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let state = forge.state();
    match state
        .comments
        .get(&repository)
        .and_then(|comments| comments.get(&id))
    {
        Some(comment) => Json(state.served_comment(comment)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub(super) async fn edit_comment(
    State(forge): State<Forge>,
    Segments((owner, name, id)): Segments<(String, String, u64)>,
    headers: HeaderMap,
    Json(edit): Json<api::EditComment>,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let now = forge.now();
    let mut state = forge.state();
    if edit.body.contains('\0') {
        return state.nul_refused().into_response();
    }
    let ignored = state.disagrees(Disagreement::EditsAreIgnored);
    let (body, ran_command) = state.stored_text(Some(edit.body), ObjectKind::Comment);
    let Some(comment) = state
        .comments
        .get_mut(&repository)
        .and_then(|comments| comments.get_mut(&id))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !ignored {
        (comment.body, comment.ran_command) = (body, ran_command);
        comment.updated_at = now;
    }
    let (comment, number) = (comment.clone(), comment.issue);
    state.touch_issue(repository, number, now);
    Json(comment).into_response()
}

/// Deletes a comment, which moves no date, as on GitHub.
pub(super) async fn delete_comment(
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
        .comments
        .get_mut(&repository)
        .and_then(|comments| comments.remove(&id));
    match removed {
        Some(_) => StatusCode::NO_CONTENT.into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}
