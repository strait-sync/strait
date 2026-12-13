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

use super::issues::issues_of;
use super::{Forge, ForgeState};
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
            .create_comment(repository, number, Some(author), body.to_string(), now)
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

    /// The comments on the issue `number` of `owner/name`, oldest first.
    pub fn comments(&self, owner: &str, name: &str, number: u64) -> Vec<api::Comment> {
        let state = self.state();
        let repository = state.repository_id(owner, name);
        state.comments_on(repository, number)
    }

    /// Refuses the next `count` comment creates on `owner/name` with `422`.
    pub fn refuse_comment_creates(&self, owner: &str, name: &str, count: usize) {
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        *state.refused_comments.entry(repository).or_default() += count;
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

    /// Writes a comment on an issue, if there is one at that number.
    fn create_comment(
        &mut self,
        repository: u64,
        number: u64,
        author: Option<api::User>,
        body: String,
        now: Timestamp,
    ) -> Option<api::Comment> {
        if !self
            .issues
            .get(&repository)
            .is_some_and(|issues| issues.contains_key(&number))
        {
            return None;
        }
        let comment = api::Comment {
            id: self.next_id(),
            issue: number,
            author,
            body: Some(body),
            created_at: now,
            updated_at: now,
            minimized: None,
            reactions: Vec::new(),
        };
        self.comments
            .entry(repository)
            .or_default()
            .insert(comment.id, comment.clone());
        self.touch_issue(repository, number, now);
        Some(comment)
    }

    /// Moves an issue's update date, as a comment on it does on GitHub.
    fn touch_issue(&mut self, repository: u64, number: u64, now: Timestamp) {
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
    Json(state.comments_on(repository, number)).into_response()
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
    if let Some(refused) = state.refused_comments.get_mut(&repository)
        && *refused > 0
    {
        *refused -= 1;
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    let author = Some(api::User {
        id: account.id,
        login: account.login,
    });
    match state.create_comment(repository, number, author, create.body, now) {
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
        Some(comment) => Json(comment.clone()).into_response(),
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
    let Some(comment) = state
        .comments
        .get_mut(&repository)
        .and_then(|comments| comments.get_mut(&id))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    comment.body = Some(edit.body);
    comment.updated_at = now;
    let (comment, number) = (comment.clone(), comment.issue);
    state.touch_issue(repository, number, now);
    Json(comment).into_response()
}
