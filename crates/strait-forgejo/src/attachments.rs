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
use strait_sdk::protocol::{BlobUpload, Outcome, ReplicaObject, Written};
use strait_sdk::transport::HttpService;

use crate::endpoints::{Endpoints, Route};
use crate::releases::key;
use crate::write::{answer, index, named};
use crate::{missing, uploads};

/// Uploads one attachment into its issue's or its comment's copy.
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
    } = arguments
    else {
        return Err(Outcome::ProtocolError {
            detail: "an upload of something that isn't an attachment".into(),
        });
    };
    let path = &replica.path;
    let routes = match attachment.held_by {
        Some(ObjectKind::Issue) => {
            let number = parent.and_then(|parent| parent.number);
            let number = number.ok_or_else(|| Outcome::ProtocolError {
                detail: "an attachment's issue is named by no copy number".into(),
            })?;
            (
                Route::CreateIssueAttachment(path, number),
                Route::Issue(path, number),
            )
        }
        Some(ObjectKind::Comment) => {
            let id = named(parent.as_ref())?;
            (
                Route::CreateCommentAttachment(path, id),
                Route::Comment(path, id),
            )
        }
        _ => {
            return Err(Outcome::ProtocolError {
                detail: "an attachment that neither an issue nor a comment holds".into(),
            });
        }
    };
    let stored = uploads::file(transport, endpoints, routes, &attachment.name, blob).await?;
    let uuid = stored.uuid.ok_or_else(|| missing("uuid"))?;
    Ok(Written {
        copy: Some(key(index(stored.id, "id")?)),
        url: Some(endpoints.attachment(&uuid.to_string()).into()),
        fingerprint: Some(FieldMask::new(&mask).fingerprint(&attachment)),
        ..answer(replica)
    })
}
