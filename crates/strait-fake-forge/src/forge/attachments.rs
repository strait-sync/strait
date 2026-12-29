// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Attachments: what a test uploads for a body to embed and limits, and the API's attachment
//! routes. Their bytes are on the storage, as those of assets are, at a URL signed for the
//! object that embeds them (GH-37).

use axum::Json;
use axum::extract::{Path as Segments, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use jiff::Timestamp;
use strait_sdk::request::url_with_segments;

use super::assets::{refusal, signed};
use super::issues::issues_of;
use super::{Disagreement, Forge, ForgeState};
use crate::api;

/// What the forge takes for its own address, which isn't the one it answers at.
const ROOT_URL: &str = "http://root-url.invalid/";

/// A file the forge holds, and its bytes until a test loses them. One a person uploads to embed
/// it is in no list, and in no repository the forge says.
pub(super) struct Held {
    repository: Option<u64>,
    /// Where its repository was when it was uploaded.
    path: Option<(String, String)>,
    attachment: api::Attachment,
    content: Option<Bytes>,
}

impl Held {
    fn list(&self) -> List {
        match (self.attachment.issue, self.attachment.comment) {
            (Some(number), _) => List::Issue(number),
            (None, Some(comment)) => List::Comment(comment),
            (None, None) => List::Own,
        }
    }
}

/// The list an attachment is in.
#[derive(Clone, Copy, PartialEq)]
enum List {
    /// None but the forge's, or its repository's.
    Own,
    Issue(u64),
    Comment(u64),
}

impl Forge {
    /// Uploads a file as a person writing a body does, and returns the URL to embed it by.
    pub fn attach(&self, file: &str, content: &[u8]) -> String {
        let content = Bytes::copy_from_slice(content);
        let now = self.now();
        let mut state = self.state();
        let attachment = state.hold(None, file, List::Own, (content, now));
        let id = attachment.id.to_string();
        url_with_segments(self.url(), ["attachments", &id]).into()
    }

    /// Loses the bytes of the attachment `url` embeds: its object still says where they are,
    /// and the storage answers `404`.
    pub fn lose_attachment(&self, url: &str) {
        self.set_content(url, None);
    }

    /// Puts the bytes of an attachment it lost back.
    pub fn restore_attachment(&self, url: &str, content: &[u8]) {
        self.set_content(url, Some(Bytes::copy_from_slice(content)));
    }

    fn set_content(&self, url: &str, content: Option<Bytes>) {
        let id = crate::attachments::key(url, self.url()).and_then(|id| id.parse().ok());
        let mut state = self.state();
        let held = id.and_then(|id: u64| state.attachments.get_mut(&id));
        held.unwrap_or_else(|| panic!("no attachment at {url}"))
            .content = content;
    }

    /// The attachments `owner/name` holds, in its issues' lists, its comments' or its own,
    /// oldest first, each with its bytes.
    pub fn attachments(&self, owner: &str, name: &str) -> Vec<(api::Attachment, Bytes)> {
        let state = self.state();
        let repository = Some(state.repository_id(owner, name));
        let held = state.attachments.values();
        held.filter(|held| held.repository == repository)
            .map(|held| {
                let content = held.content.clone().unwrap_or_default();
                (held.attachment.clone(), content)
            })
            .collect()
    }

    /// Sets the largest attachment the forge takes, in bytes; a bigger one is refused with
    /// `413`.
    pub fn set_attachment_size_limit(&self, bytes: Option<u64>) {
        self.state().limits.attachment_size = bytes;
    }

    /// Makes the forge take no attachment at all, or take them again.
    pub fn disable_attachments(&self, disabled: bool) {
        self.state().limits.attachments_disabled = disabled;
    }

    /// Makes the forge one whose attachments' URLs a rename breaks, or one whose URLs last.
    pub fn set_attachments_unwritable(&self, unwritable: bool) {
        self.state().limits.attachments_unwritable = unwritable;
    }

    /// Refuses the attachments whose file name ends in each of these, and no other.
    pub fn refuse_attachment_types(&self, endings: &[&str]) {
        self.state().refused_attachment_types =
            endings.iter().map(|ending| ending.to_string()).collect();
    }

    /// The repository that holds the attachment `id`, and whether it moved since.
    pub(super) fn attachment_holder(&self, id: u64) -> Option<(u64, bool)> {
        let state = self.state();
        let held = state.attachments.get(&id)?;
        let repository = held.repository?;
        let path = held.path.as_ref();
        let now = path.and_then(|path| state.repositories.get(path));
        Some((repository, now.is_none_or(|now| now.id != repository)))
    }

    /// The bytes of the attachment `id`, wherever it is held.
    pub(super) fn attachment_content(&self, id: u64) -> Option<Bytes> {
        self.state().attachments.get(&id)?.content.clone()
    }
}

impl ForgeState {
    fn hold(
        &mut self,
        repository: Option<u64>,
        name: &str,
        list: List,
        (content, now): (Bytes, Timestamp),
    ) -> api::Attachment {
        let id = self.next_id();
        let attachment = api::Attachment {
            id,
            name: name.to_string(),
            size: content.len() as u64,
            created_at: now,
            issue: match list {
                List::Issue(number) => Some(number),
                _ => None,
            },
            comment: match list {
                List::Comment(id) => Some(id),
                _ => None,
            },
            url: format!("{ROOT_URL}attachments/{id}"),
        };
        let mut repositories = self.repositories.iter();
        let at = repositories.find(|(_, held)| Some(held.id) == repository);
        let held = Held {
            repository,
            path: at.map(|(path, _)| path.clone()),
            attachment: attachment.clone(),
            content: Some(content),
        };
        self.attachments.insert(id, held);
        attachment
    }
}

pub(super) async fn create_on_repository(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    Query(create): Query<api::CreateAttachment>,
    headers: HeaderMap,
    content: Bytes,
) -> Response {
    match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => create_in(&forge, repository, &create, List::Own, content),
        Err(response) => response,
    }
}

pub(super) async fn create_on_issue(
    State(forge): State<Forge>,
    Segments((owner, name, number)): Segments<(String, String, u64)>,
    Query(create): Query<api::CreateAttachment>,
    headers: HeaderMap,
    content: Bytes,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    if forge.issue_body(repository, number).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    create_in(&forge, repository, &create, List::Issue(number), content)
}

pub(super) async fn create_on_comment(
    State(forge): State<Forge>,
    Segments((owner, name, id)): Segments<(String, String, u64)>,
    Query(create): Query<api::CreateAttachment>,
    headers: HeaderMap,
    content: Bytes,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    if forge.comment_body(repository, id).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    create_in(&forge, repository, &create, List::Comment(id), content)
}

fn create_in(
    forge: &Forge,
    repository: u64,
    create: &api::CreateAttachment,
    list: List,
    content: Bytes,
) -> Response {
    let now = forge.now();
    let mut state = forge.state();
    if state.limits.attachments_disabled {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    let limit = state.limits.attachment_size;
    if limit.is_some_and(|limit| content.len() as u64 > limit) {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let refused = |ending: &String| create.name.ends_with(ending.as_str());
    if state.refused_attachment_types.iter().any(refused) {
        return refusal(StatusCode::UNPROCESSABLE_ENTITY, api::ATTACHMENT_TYPE);
    }
    let attachment = state.hold(Some(repository), &create.name, list, (content, now));
    (StatusCode::CREATED, Json(attachment)).into_response()
}

pub(super) async fn list_on_repository(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let (account, repository) = match issues_of(&forge, &headers, &owner, &name) {
        Ok(found) => found,
        Err(response) => return response,
    };
    let listed_for = {
        let state = forge.state();
        let owns = state
            .owners
            .contains(&(owner.clone(), account.login.clone()));
        owns || owner == account.login || state.disagrees(Disagreement::UploadsListedForAll)
    };
    if !listed_for {
        return StatusCode::FORBIDDEN.into_response();
    }
    listed(&forge, repository, List::Own)
}

pub(super) async fn list_on_issue(
    State(forge): State<Forge>,
    Segments((owner, name, number)): Segments<(String, String, u64)>,
    headers: HeaderMap,
) -> Response {
    match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => listed(&forge, repository, List::Issue(number)),
        Err(response) => response,
    }
}

pub(super) async fn list_on_comment(
    State(forge): State<Forge>,
    Segments((owner, name, id)): Segments<(String, String, u64)>,
    headers: HeaderMap,
) -> Response {
    match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => listed(&forge, repository, List::Comment(id)),
        Err(response) => response,
    }
}

/// The attachments of a list, oldest first, or `404` once what holds it is gone.
fn listed(forge: &Forge, repository: u64, list: List) -> Response {
    if !forge.holds(repository, list) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let state = forge.state();
    let held = state.attachments.values();
    let held = held.filter(|held| held.repository == Some(repository) && held.list() == list);
    let attachments: Vec<&api::Attachment> = held.map(|held| &held.attachment).collect();
    Json(attachments).into_response()
}

pub(super) async fn delete_from_repository(
    State(forge): State<Forge>,
    Segments((owner, name, id)): Segments<(String, String, u64)>,
    headers: HeaderMap,
) -> Response {
    match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => delete_from(&forge, repository, List::Own, id),
        Err(response) => response,
    }
}

pub(super) async fn delete_from_issue(
    State(forge): State<Forge>,
    Segments((owner, name, number, id)): Segments<(String, String, u64, u64)>,
    headers: HeaderMap,
) -> Response {
    match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => delete_from(&forge, repository, List::Issue(number), id),
        Err(response) => response,
    }
}

pub(super) async fn delete_from_comment(
    State(forge): State<Forge>,
    Segments((owner, name, comment, id)): Segments<(String, String, u64, u64)>,
    headers: HeaderMap,
) -> Response {
    match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => delete_from(&forge, repository, List::Comment(comment), id),
        Err(response) => response,
    }
}

/// Deletes the attachment `id` and its bytes, if it is in this list of this repository. One
/// a comment held outlives the comment, as on Forgejo: only its deletion takes it, through a
/// comment that still is.
fn delete_from(forge: &Forge, repository: u64, list: List, id: u64) -> Response {
    let holder = forge.holds(repository, list);
    let mut state = forge.state();
    let held = state.attachments.get(&id);
    let held = held.is_some_and(|held| held.repository == Some(repository) && held.list() == list);
    if !(holder && held) {
        return StatusCode::NOT_FOUND.into_response();
    }
    state.attachments.remove(&id);
    StatusCode::NO_CONTENT.into_response()
}

pub(super) async fn embedded_in_issue(
    State(forge): State<Forge>,
    Segments((owner, name, number, id)): Segments<(String, String, u64, u64)>,
    headers: HeaderMap,
) -> Response {
    match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => embedded(&forge, forge.issue_body(repository, number), id),
        Err(response) => response,
    }
}

pub(super) async fn embedded_in_comment(
    State(forge): State<Forge>,
    Segments((owner, name, comment, id)): Segments<(String, String, u64, u64)>,
    headers: HeaderMap,
) -> Response {
    match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => embedded(&forge, forge.comment_body(repository, comment), id),
        Err(response) => response,
    }
}

/// Where the attachment `id` is, for an object whose body embeds it.
fn embedded(forge: &Forge, body: Option<String>, id: u64) -> Response {
    let url: String = url_with_segments(forge.url(), ["attachments", &id.to_string()]).into();
    if !body.is_some_and(|body| body.contains(&url)) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let state = forge.state();
    let Some(held) = state.attachments.get(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let signed = api::SignedAttachment {
        name: held.attachment.name.clone(),
        url: signed(forge.storage_url(), "attachments", id),
    };
    Json(signed).into_response()
}

impl Forge {
    /// Whether what holds a list is there.
    fn holds(&self, repository: u64, list: List) -> bool {
        match list {
            List::Comment(comment) => self.comment_body(repository, comment).is_some(),
            List::Issue(number) => self.issue_body(repository, number).is_some(),
            List::Own => true,
        }
    }

    /// The body of an issue, empty for one without any, or none with no such issue.
    fn issue_body(&self, repository: u64, number: u64) -> Option<String> {
        let state = self.state();
        let issue = state.issues.get(&repository)?.get(&number)?;
        Some(issue.body.clone().unwrap_or_default())
    }

    /// The body of a comment, empty for one without any, or none with no such comment.
    fn comment_body(&self, repository: u64, id: u64) -> Option<String> {
        let state = self.state();
        let comment = state.comments.get(&repository)?.get(&id)?;
        Some(comment.body.clone().unwrap_or_default())
    }
}
