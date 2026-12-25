// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The attachments of bodies (GL-32): each a project upload, which the project holds and no
//! issue nor comment, so it is there before the body that links to it.
//!
//! A body links to it by the project's id, which outlives renames and transfers. A copy's key
//! is what follows in that URL, `<secret>/<file>`, and its number the upload's id, where GitLab
//! says or lists it, by which the bytes are deleted (GL-33).

use strait_sdk::field_mask::FieldMask;
use strait_sdk::protocol::{BlobUpload, CopyKey, Outcome, ReplicaKey, ReplicaObject, Written};

use crate::client::Client;
use crate::projects::id_of;
use crate::uploads;
use crate::written::written;

/// Uploads one attachment into its project.
pub(crate) async fn upload(client: &Client, arguments: BlobUpload) -> Result<Written, Outcome> {
    let BlobUpload {
        replica,
        object: ReplicaObject::Attachment(attachment),
        mask,
        blob,
        ..
    } = arguments
    else {
        return Err(Outcome::ProtocolError {
            detail: "an upload of something that isn't an attachment".into(),
        });
    };
    let project = id_of(&replica)?;
    let uploaded = uploads::upload(client, project, &attachment.name, blob).await?;
    let url = uploaded.url()?;
    let under = uploads::under(client, project);
    let key = url.strip_prefix(&under).unwrap_or(&url).to_string();
    Ok(Written {
        copy: Some(CopyKey {
            key,
            number: uploaded.id,
        }),
        url: Some(url),
        fingerprint: Some(FieldMask::new(&mask).fingerprint(&attachment)),
        ..written(replica, Vec::new(), Vec::new())
    })
}

/// Deletes an attachment's upload by its id. One whose id an older GitLab never gave stays
/// there, which nothing deletes (GL-33).
pub(crate) async fn delete(
    client: &Client,
    replica: ReplicaKey,
    copy: Option<CopyKey>,
) -> Result<Written, Outcome> {
    let project = id_of(&replica)?;
    let copy = copy.ok_or_else(|| Outcome::ProtocolError {
        detail: "an attachment's deletion names no copy".into(),
    })?;
    if let Some(upload) = copy.number {
        uploads::delete(client, project, upload).await?;
    }
    Ok(written(replica, Vec::new(), Vec::new()))
}
