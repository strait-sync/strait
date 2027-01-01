// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Issues: what a test opens, edits, deletes and scripts faults for, and the API's issue
//! routes.

use axum::Json;
use axum::extract::{Path as Segments, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use strait_sdk::model::{IssueState, ObjectKind};
use strait_sdk::protocol::TextUnit;

use super::{Disagreement, Forge, ForgeState, authenticated};
use crate::api;

impl Forge {
    /// Opens an issue on `owner/name` by the user `author`, dated by the clock, and returns
    /// its number.
    pub fn open_issue(
        &self,
        owner: &str,
        name: &str,
        author: &str,
        title: &str,
        body: Option<&str>,
    ) -> u64 {
        let now = self.now();
        let mut state = self.state();
        let author = Some(state.who(author));
        let repository = state.repository_id(owner, name);
        let create = api::CreateIssue {
            title: title.to_string(),
            body: body.map(str::to_string),
            state: IssueState::Open,
            labels: Vec::new(),
            milestone: None,
            number: None,
            created_at: None,
        };
        state.create_issue(repository, author, create, now).number
    }

    /// Changes the issue `number` of `owner/name`, which moves its update date to the clock's
    /// time.
    pub fn edit_issue(
        &self,
        owner: &str,
        name: &str,
        number: u64,
        edit: impl FnOnce(&mut api::Issue),
    ) {
        let now = self.now();
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        let issue = state
            .issues
            .get_mut(&repository)
            .and_then(|issues| issues.get_mut(&number))
            .unwrap_or_else(|| panic!("no issue {owner}/{name}#{number}"));
        edit(issue);
        issue.updated_at = now;
    }

    /// Sets how many issues a listing serves per page.
    pub fn set_issue_page_size(&self, issues: usize) {
        assert!(issues > 0, "a page holds at least one issue");
        self.state().issue_page_size = issues;
    }

    /// Cuts off the next `count` listings of `owner/name`'s issues after their first page:
    /// the next page answers `404`, as a page gone mid-pagination does.
    pub fn cut_off_issue_listings(&self, owner: &str, name: &str, count: usize) {
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        *state.cut_off_listings.entry(repository).or_default() += count;
    }

    /// Serves the issue `number` of `owner/name` without its author, in listings and on its
    /// own, until set readable again: an issue a source can't read whole.
    pub fn set_issue_unreadable(&self, owner: &str, name: &str, number: u64, unreadable: bool) {
        let mut state = self.state();
        let key = (state.repository_id(owner, name), number);
        if unreadable {
            state.unreadable_issues.insert(key);
        } else {
            state.unreadable_issues.remove(&key);
        }
    }

    /// Deletes the issue `number` of `owner/name` with its comments and relations; its number is
    /// never given again.
    pub fn delete_issue(&self, owner: &str, name: &str, number: u64) {
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        let removed = state
            .issues
            .get_mut(&repository)
            .and_then(|issues| issues.remove(&number));
        let removed = removed.unwrap_or_else(|| panic!("no issue {owner}/{name}#{number}"));
        state.drop_relations(removed.id);
        if let Some(comments) = state.comments.get_mut(&repository) {
            comments.retain(|_, comment| comment.issue != number);
        }
        let next = state.next_numbers.entry(repository).or_default();
        *next = (*next).max(number + 1);
    }

    /// Transfers the issue `number` of `owner/name` to `owner/to` with its comments and
    /// relations, as GitHub does: a new issue there, under the next number, keeping its author
    /// and creation date and losing its labels and milestone, whose old place redirects to it.
    /// Returns its new number.
    pub fn transfer_issue(&self, owner: &str, name: &str, number: u64, to: &str) -> u64 {
        let now = self.now();
        let mut state = self.state();
        let from = state.repository_id(owner, name);
        let to = state.repository_id(owner, to);
        let issue = state
            .issues
            .get_mut(&from)
            .and_then(|issues| issues.remove(&number))
            .unwrap_or_else(|| panic!("no issue {owner}/{name}#{number}"));
        let next = state.next_numbers.entry(from).or_default();
        *next = (*next).max(number + 1);
        let create = api::CreateIssue {
            title: issue.title.clone(),
            body: None,
            state: issue.state,
            labels: Vec::new(),
            milestone: None,
            number: None,
            created_at: Some(issue.created_at),
        };
        let created = state.create_issue(to, None, create, now);
        let successor = api::Issue {
            id: created.id,
            number: created.number,
            labels: Vec::new(),
            milestone: None,
            updated_at: now,
            ..issue.clone()
        };
        let issues = state.issues.entry(to).or_default();
        issues.insert(created.number, successor);
        state.move_comments((from, number), (to, created.number));
        state.move_relations(issue.id, created.id);
        state.issue_redirects.insert((from, number), created.id);
        created.number
    }

    /// The issues of `owner/name`, by number.
    pub fn issues(&self, owner: &str, name: &str) -> Vec<api::Issue> {
        let state = self.state();
        let repository = state.repository_id(owner, name);
        state
            .issues
            .get(&repository)
            .map(|issues| issues.values().cloned().collect())
            .unwrap_or_default()
    }
}

impl ForgeState {
    /// An issue as the API serves it: with its milestone's title, and without its author
    /// when a test made it unreadable. A label or milestone deleted since is left out.
    fn served(&self, repository: u64, issue: &api::Issue) -> api::Issue {
        let mut served = issue.clone();
        let labels = self.labels.get(&repository);
        served
            .labels
            .retain(|id| labels.is_some_and(|labels| labels.contains_key(id)));
        let milestone = issue
            .milestone
            .and_then(|id| self.milestones.get(&repository)?.get(&id));
        served.milestone = milestone.map(|milestone| milestone.id);
        served.milestone_title = milestone.map(|milestone| milestone.title.clone());
        served.relations = self.relations_of(issue.id);
        served.comments = self.comments_on(repository, issue.number).len() as u64;
        let people = served.author.iter_mut().chain(&mut served.assignees);
        for user in people.chain(&mut served.closed_by) {
            self.credit(user);
        }
        if self.unreadable_issues.contains(&(repository, issue.number)) {
            served.author = None;
        }
        served
    }

    /// Where the issue transferred from this place is now, on the API.
    fn transferred(&self, repository: u64, number: u64) -> Option<String> {
        let successor = self.issue_redirects.get(&(repository, number))?;
        let (there, number) = self.issues.iter().find_map(|(repository, issues)| {
            let issue = issues.values().find(|issue| issue.id == *successor)?;
            Some((repository, issue.number))
        })?;
        let there = self
            .repositories
            .values()
            .find(|found| found.id == *there)?;
        Some(format!(
            "/api/repositories/{}/{}/issues/{number}",
            there.owner, there.name
        ))
    }

    /// The number a repository's next issue or change request takes. An issue created with its
    /// number leaves a gap before it, which no later one fills, as on GitLab.
    pub(super) fn next_number(&self, repository: u64) -> u64 {
        let next = self.next_numbers.get(&repository).copied().unwrap_or(1);
        let issues = self.issues.get(&repository);
        if self.disagrees(Disagreement::GapsAreFilled) {
            let free = |number: &u64| {
                !self.issue_redirects.contains_key(&(repository, *number))
                    && issues.is_none_or(|issues| !issues.contains_key(number))
            };
            return (1..).find(free).unwrap_or(next);
        }
        let last = issues.and_then(|issues| issues.keys().next_back());
        last.map_or(1, |last| last + 1).max(next)
    }

    fn create_issue(
        &mut self,
        repository: u64,
        author: Option<api::User>,
        create: api::CreateIssue,
        now: Timestamp,
    ) -> api::Issue {
        let id = self.next_id();
        let (body, ran_command) = self.stored_text(create.body, ObjectKind::Issue);
        let labels = self.kept_labels(repository, create.labels);
        let next = self.next_number(repository);
        let issues = self.issues.entry(repository).or_default();
        let number = create.number.unwrap_or(next);
        let issue = api::Issue {
            id,
            number,
            title: create.title,
            body,
            author,
            assignees: Vec::new(),
            state: create.state,
            created_at: create.created_at.unwrap_or(now),
            updated_at: now,
            closed_at: (create.state == IssueState::Closed).then_some(now),
            closed_by: None,
            locked: false,
            lock_reason: None,
            reactions: Vec::new(),
            comments: 0,
            labels,
            milestone: create.milestone,
            milestone_title: None,
            ran_command,
            relations: Vec::new(),
        };
        issues.insert(number, issue.clone());
        self.next_numbers.insert(repository, next.max(number + 1));
        issue
    }
}

#[derive(serde::Deserialize)]
pub(super) struct Since {
    since: Option<Timestamp>,
    page: Option<u32>,
}

/// The repository id of `owner/name` for an authenticated request, or the response.
pub(super) fn issues_of(
    forge: &Forge,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
) -> Result<(api::Account, u64), Response> {
    let account = authenticated(forge, headers)?;
    let state = forge.state();
    let repository = state
        .repositories
        .get(&(owner.to_string(), name.to_string()))
        .ok_or_else(|| StatusCode::NOT_FOUND.into_response())?;
    Ok((account, repository.id))
}

pub(super) async fn list_issues(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    Query(since): Query<Since>,
    headers: HeaderMap,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let mut state = forge.state();
    let page = since.page.unwrap_or(1).max(1);
    if page > 1
        && let Some(cut_offs) = state.cut_off_listings.get_mut(&repository)
        && *cut_offs > 0
    {
        *cut_offs -= 1;
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut issues: Vec<api::Issue> = state
        .issues
        .get(&repository)
        .into_iter()
        .flat_map(|issues| issues.values())
        .filter(|issue| since.since.is_none_or(|since| issue.updated_at >= since))
        .map(|issue| state.served(repository, issue))
        .collect();
    issues.sort_by_key(|issue| (issue.updated_at, issue.number));
    let size = state.issue_page_size;
    let start = (page as usize - 1) * size;
    let next_page = (issues.len() > start + size).then_some(page + 1);
    let issues = issues.into_iter().skip(start).take(size).collect();
    Json(api::IssuePage { issues, next_page }).into_response()
}

pub(super) async fn create_issue(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    headers: HeaderMap,
    Json(mut create): Json<api::CreateIssue>,
) -> Response {
    let (account, repository) = match issues_of(&forge, &headers, &owner, &name) {
        Ok(found) => found,
        Err(response) => return response,
    };
    if forge.drops_milestones(&owner, &name) {
        create.milestone = None;
    }
    let now = forge.now();
    let mut state = forge.state();
    let ignored = |id: &u64| state.ignores_milestone(repository, *id);
    create.milestone = create.milestone.filter(|id| !ignored(id));
    match state.kept_title(create.title) {
        Some(title) => create.title = title,
        None => return StatusCode::UNPROCESSABLE_ENTITY.into_response(),
    }
    if state.capabilities.fails_new_issue(create.body.as_deref()) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    if !state.owners.contains(&(owner, account.login.clone())) {
        (create.number, create.created_at) = (None, None);
    }
    let issues = state.issues.get(&repository);
    if create
        .number
        .is_some_and(|number| issues.is_some_and(|issues| issues.contains_key(&number)))
    {
        return StatusCode::CONFLICT.into_response();
    }
    let author = Some(api::User {
        id: account.id,
        login: account.login,
    });
    let issue = state.create_issue(repository, author, create, now);
    let served = state.served(repository, &issue);
    (StatusCode::CREATED, Json(served)).into_response()
}

pub(super) async fn get_issue(
    State(forge): State<Forge>,
    Segments((owner, name, number)): Segments<(String, String, u64)>,
    headers: HeaderMap,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let state = forge.state();
    match state
        .issues
        .get(&repository)
        .and_then(|issues| issues.get(&number))
    {
        Some(issue) => Json(state.served(repository, issue)).into_response(),
        None => match state.transferred(repository, number) {
            Some(there) => (
                StatusCode::MOVED_PERMANENTLY,
                [(http::header::LOCATION, there)],
            )
                .into_response(),
            // One that never was, not one deleted.
            None if state.next_numbers.get(&repository).copied().unwrap_or(1) <= number
                && state.disagrees(Disagreement::MissingIs410) =>
            {
                StatusCode::GONE.into_response()
            }
            None => StatusCode::NOT_FOUND.into_response(),
        },
    }
}

/// The ids of a repository's issues, and nothing else of them.
pub(super) async fn list_issue_ids(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let state = forge.state();
    let issues = state.issues.get(&repository);
    let ids: Vec<u64> = issues
        .into_iter()
        .flat_map(|issues| issues.values())
        .map(|issue| issue.id)
        .collect();
    Json(ids).into_response()
}

pub(super) async fn edit_issue(
    State(forge): State<Forge>,
    Segments((owner, name, number)): Segments<(String, String, u64)>,
    headers: HeaderMap,
    Json(mut edit): Json<api::EditIssue>,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    // An edit setting a milestone leaves the issue without one, whatever it held.
    if forge.drops_milestones(&owner, &name) && edit.milestone.is_some() {
        edit.milestone = Some(0);
    }
    let now = forge.now();
    let mut state = forge.state();
    let ignored = |id: &u64| state.ignores_milestone(repository, *id);
    edit.milestone = edit.milestone.filter(|id| !ignored(id));
    if let Some(title) = edit.title.take() {
        edit.title = state.kept_title(title);
        if edit.title.is_none() {
            return StatusCode::UNPROCESSABLE_ENTITY.into_response();
        }
    }
    let edited = edit
        .body
        .map(|body| state.stored_text(Some(body), ObjectKind::Issue));
    let labels = edit
        .labels
        .map(|labels| state.kept_labels(repository, labels));
    let Some(issue) = state
        .issues
        .get_mut(&repository)
        .and_then(|issues| issues.get_mut(&number))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(title) = edit.title {
        issue.title = title;
    }
    if let Some((body, ran_command)) = edited {
        (issue.body, issue.ran_command) = (body, ran_command);
    }
    if let Some(state) = edit.state {
        if state != issue.state {
            issue.closed_at = (state == IssueState::Closed).then_some(now);
        }
        issue.state = state;
    }
    if let Some(labels) = labels {
        issue.labels = labels;
    }
    if let Some(milestone) = edit.milestone {
        issue.milestone = (milestone != 0).then_some(milestone);
    }
    issue.updated_at = now;
    let issue = issue.clone();
    Json(state.served(repository, &issue)).into_response()
}

impl ForgeState {
    /// An issue's or a release's title as the forge keeps it, and none for one it refuses.
    pub(super) fn kept_title(&self, title: String) -> Option<String> {
        if self.fits(&title) {
            return Some(title);
        }
        if !self.limits.titles_cut {
            return None;
        }
        let mut kept = title;
        loop {
            kept.pop()?;
            let cut = format!("{kept}…");
            if self.fits(&cut) {
                return Some(cut);
            }
        }
    }

    /// Whether a title is within the forge's limit.
    fn fits(&self, title: &str) -> bool {
        let less = u64::from(self.disagrees(Disagreement::ShorterTitles));
        self.limits.title.is_none_or(|limit| {
            let unit = match self.disagrees(Disagreement::TitlesInBytes) {
                true => TextUnit::Bytes,
                false => limit.unit,
            };
            unit.length(title) <= limit.max.get() - less
        })
    }

    /// The labels an issue keeps of those given: of two that exclude each other, sharing what is
    /// before their last `::`, the later alone, on a tier that has them, as GitLab's.
    fn kept_labels(&self, repository: u64, labels: Vec<u64>) -> Vec<u64> {
        if !self.scopes_labels() {
            return labels;
        }
        let held = self.labels.get(&repository);
        let scope = |id: &u64| {
            let name = &held?.get(id)?.name;
            let zero_width = name.rsplit_once(":\u{200b}:");
            let zero_width = zero_width.filter(|_| self.disagrees(Disagreement::ZeroWidthScopes));
            let (scope, _) = name.rsplit_once("::").or(zero_width)?;
            Some(scope.to_string())
        };
        let mut kept: Vec<u64> = Vec::new();
        for label in labels {
            if let Some(scoped) = scope(&label) {
                kept.retain(|other| scope(other).as_ref() != Some(&scoped));
            }
            kept.push(label);
        }
        kept
    }
}

/// Locks an issue with the reason given, which the forge requires: `422` without one, as
/// Forgejo answers whatever its API description says.
pub(super) async fn lock_issue(
    State(forge): State<Forge>,
    Segments((owner, name, number)): Segments<(String, String, u64)>,
    headers: HeaderMap,
    Json(lock): Json<api::Lock>,
) -> Response {
    let reason = lock.reason.unwrap_or_default();
    if reason.is_empty() && !forge.state().disagrees(Disagreement::LocksWithoutReason) {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    set_lock(&forge, &headers, &owner, &name, number, Some(reason))
}

pub(super) async fn unlock_issue(
    State(forge): State<Forge>,
    Segments((owner, name, number)): Segments<(String, String, u64)>,
    headers: HeaderMap,
) -> Response {
    set_lock(&forge, &headers, &owner, &name, number, None)
}

/// Locks an issue with `reason`, or unlocks it with none: `204`.
fn set_lock(
    forge: &Forge,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
    number: u64,
    reason: Option<String>,
) -> Response {
    let repository = match issues_of(forge, headers, owner, name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let mut state = forge.state();
    let Some(issue) = state
        .issues
        .get_mut(&repository)
        .and_then(|issues| issues.get_mut(&number))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    issue.locked = reason.is_some();
    issue.lock_reason = reason;
    StatusCode::NO_CONTENT.into_response()
}
