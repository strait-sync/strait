// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The attachments of issues and comments (FJ-30), each in the list of the copy whose body
//! embeds it, which exists before it.
//!
//! A body links to `/attachments/<uuid>`, which survives renames and transfers, on the
//! instance's configured origin: the URL Forgejo answers is built on its `ROOT_URL`, which may
//! be another. An attachment has no date and nothing a person's edit is told from, so what its
//! upload answers is the result: no re-read says more.

use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{
    BlobUpload, CopyKey, Outcome, ReplicaAttachment, ReplicaKey, ReplicaObject, Written,
};
use strait_sdk::transport::HttpService;

use crate::endpoints::{Endpoints, Route};
use crate::releases::key;
use crate::write::{answer, index, named};
use crate::{call, missing, uploads};

/// The copy whose list holds an attachment: an issue's by its number, a comment's by its id.
enum Holder {
    Issue(u64),
    Comment(u64),
}

fn holder(attachment: &ReplicaAttachment, parent: Option<CopyKey>) -> Result<Holder, Outcome> {
    match attachment.held_by {
        Some(ObjectKind::Issue) => {
            let number = parent.and_then(|parent| parent.number);
            let number = number.ok_or_else(|| Outcome::ProtocolError {
                detail: "an attachment's issue is named by no copy number".into(),
            })?;
            Ok(Holder::Issue(number))
        }
        Some(ObjectKind::Comment) => Ok(Holder::Comment(named(parent.as_ref())?)),
        _ => Err(Outcome::ProtocolError {
            detail: "an attachment that neither an issue nor a comment holds".into(),
        }),
    }
}

/// Uploads one attachment into its issue's or its comment's copy, unless an earlier upload of
/// it landed there: of its name and its size, and no older than when that one was sent (FJ-31).
pub(crate) async fn upload(
    transport: &HttpService,
    endpoints: &Endpoints,
    arguments: BlobUpload,
) -> Result<Written, Outcome> {
    let BlobUpload {
        replica,
        parent,
        object: ReplicaObject::Attachment(attachment),
        mask,
        blob,
        resume,
    } = arguments
    else {
        return Err(Outcome::ProtocolError {
            detail: "an upload of something that isn't an attachment".into(),
        });
    };
    let path = &replica.path;
    let (list, create, holder) = match holder(&attachment, parent)? {
        Holder::Issue(number) => (
            Route::IssueAttachments(path, number),
            Route::CreateIssueAttachment(path, number),
            Route::Issue(path, number),
        ),
        Holder::Comment(id) => (
            Route::CommentAttachments(path, id),
            Route::CreateCommentAttachment(path, id),
            Route::Comment(path, id),
        ),
    };
    let name = &attachment.name;
    let mut landed = None;
    if let Some(pending) = &resume {
        for held in uploads::named(transport, endpoints, (list, holder), name, pending).await? {
            if uploads::is_of_size(&held, blob.size)? && uploads::is_no_older(&held, pending)? {
                landed = Some(held);
                break;
            }
        }
    }
    let stored = match landed {
        Some(landed) => landed,
        None => uploads::file(transport, endpoints, (create, holder), name, blob).await?,
    };
    let uuid = stored.uuid.ok_or_else(|| missing("uuid"))?;
    Ok(Written {
        copy: Some(key(index(stored.id, "id")?)),
        url: Some(endpoints.attachment(&uuid.to_string()).into()),
        fingerprint: Some(FieldMask::new(&mask).fingerprint(&attachment)),
        ..answer(replica)
    })
}

/// Deletes an attachment from the list of the copy that holds it, by its own id.
pub(crate) async fn delete(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    (attachment, copy, parent): (ReplicaAttachment, Option<CopyKey>, Option<CopyKey>),
) -> Result<Written, Outcome> {
    let id = named(copy.as_ref())?;
    let path = &replica.path;
    let route = match holder(&attachment, parent)? {
        Holder::Issue(number) => Route::DeleteIssueAttachment(path, number, id),
        Holder::Comment(comment) => Route::DeleteCommentAttachment(path, comment, id),
    };
    call(transport, endpoints.request(&route, None)).await?;
    Ok(answer(replica))
}
