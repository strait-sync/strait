// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Comments: created on their issue's copy by Strait's account, its attribution header
//! carrying the source's `created_at` (FJ-24), edited by their copy's id, and re-read for
//! the result (FJ-35); deleted by it.

use bytes::Bytes;
use forgejo_api::structs::{Comment, CreateIssueCommentOption, EditIssueCommentOption};
use http::Request;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::protocol::{CopyKey, Outcome, ReplicaComment, ReplicaKey, RepositoryPath, Written};
use strait_sdk::transport::HttpService;

use crate::endpoints::{Endpoints, Route};
use crate::releases::answer;
use crate::write::{index, json_request, unfinished};
use crate::{call, decode};

/// Creates a comment on its issue's copy, by the token's account: no date, which only an
/// administrator may set, since the header carries the source's (FJ-24). Then re-reads it.
/// From the create on, a call that fails leaves the item unfinished, never failed, so that
/// it is never created again (ENG-83).
pub(crate) async fn create(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    parent: Option<CopyKey>,
    comment: ReplicaComment,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let Some(number) = parent.and_then(|parent| parent.number) else {
        return Err(Outcome::ProtocolError {
            detail: "a comment create names no issue copy number".into(),
        });
    };
    if !mask.has("body") {
        // Forgejo creates no comment without a body, and the attribution header is in it.
        return Err(Outcome::Validation {
            field: Some("body".into()),
        });
    }
    let request = create_request(endpoints, &replica.path, number, &comment);
    let created: Comment = decode(call(transport, request).await?)?;
    let id = index(created.id, "id")?;
    let copy = CopyKey {
        key: id.to_string(),
        number: None,
    };
    Ok(
        reread(transport, endpoints, replica.clone(), id, &comment, mask)
            .await
            .unwrap_or_else(|outcome| unfinished(replica, copy, outcome)),
    )
}

/// Edits a comment's body by its copy's id, when the mask holds it, then re-reads it.
pub(crate) async fn update(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    copy: Option<CopyKey>,
    comment: ReplicaComment,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let id = named(copy.as_ref())?;
    if mask.has("body") {
        let request = edit_request(endpoints, &replica.path, id, &comment);
        let _: Comment = decode(call(transport, request).await?)?;
    }
    reread(transport, endpoints, replica, id, &comment, mask).await
}

/// Deletes a comment by its copy's id.
pub(crate) async fn delete(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    copy: Option<CopyKey>,
) -> Result<Written, Outcome> {
    let id = named(copy.as_ref())?;
    let request = endpoints.request(&Route::DeleteComment(&replica.path, id), None);
    call(transport, request).await?;
    Ok(answer(replica))
}

/// The id of a comment's copy.
fn named(copy: Option<&CopyKey>) -> Result<u64, Outcome> {
    copy.and_then(|copy| copy.key.parse().ok())
        .ok_or_else(|| Outcome::ProtocolError {
            detail: "a comment write names no copy id".into(),
        })
}

pub(crate) fn create_request(
    endpoints: &Endpoints,
    replica: &RepositoryPath,
    number: u64,
    comment: &ReplicaComment,
) -> Request<Bytes> {
    let option = CreateIssueCommentOption {
        body: comment.body.clone(),
        updated_at: None,
    };
    json_request(endpoints, &Route::CreateComment(replica, number), &option)
}

pub(crate) fn edit_request(
    endpoints: &Endpoints,
    replica: &RepositoryPath,
    id: u64,
    comment: &ReplicaComment,
) -> Request<Bytes> {
    let option = EditIssueCommentOption {
        body: comment.body.clone(),
        updated_at: None,
    };
    json_request(endpoints, &Route::EditComment(replica, id), &option)
}

/// The written result from a re-read, never the write's response (FJ-35): the fingerprint
/// of the body, as Forgejo stored it, when the mask holds it, and the body named when
/// Forgejo didn't store it as sent.
async fn reread(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    id: u64,
    sent: &ReplicaComment,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let request = endpoints.request(&Route::Comment(&replica.path, id), None);
    let (copy, written) = stored_comment(decode(call(transport, request).await?)?)?;
    Ok(Written {
        dropped: Vec::new(),
        unfinished: None,
        key: replica,
        degraded: mask.differing(sent, &written),
        copy: Some(copy),
        url: None,
        fingerprint: Some(mask.fingerprint(&written)),
        failed_escapes: Vec::new(),
    })
}

/// A comment as Forgejo stores it, with its copy's key: the replica comment a written
/// fingerprint and a read before write take (FJ-35).
pub(crate) fn stored_comment(stored: Comment) -> Result<(CopyKey, ReplicaComment), Outcome> {
    let copy = CopyKey {
        key: index(stored.id, "id")?.to_string(),
        number: None,
    };
    let comment = ReplicaComment {
        body: stored.body.unwrap_or_default(),
        created_at: None,
    };
    Ok((copy, comment))
}
