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
use strait_sdk::request::uri;
use url::Url;

use crate::client::Client;
use crate::projects::id_of;
use crate::uploads;
use crate::written::written;

/// Uploads one attachment into its project. One sent before, whose answer never came, may be
/// there: nothing says its secret, so it is deleted first, where GitLab deletes one, and a body
/// links to the new one (GL-34).
pub(crate) async fn upload(client: &Client, arguments: BlobUpload) -> Result<Written, Outcome> {
    let BlobUpload {
        replica,
        object: ReplicaObject::Attachment(attachment),
        mask,
        blob,
        resume,
        ..
    } = arguments
    else {
        return Err(Outcome::ProtocolError {
            detail: "an upload of something that isn't an attachment".into(),
        });
    };
    let project = id_of(&replica)?;
    if let Some(pending) = &resume {
        let file = (attachment.name.as_str(), blob.size);
        let left = uploads::left(client, project, file, pending).await?;
        for upload in left.unwrap_or_default() {
            uploads::delete(client, project, upload).await?;
        }
    }
    let uploaded = uploads::upload(client, project, &attachment.name, blob).await?;
    let url = uploaded.url()?;
    let under = uploads::under(client, project);
    let key = url.strip_prefix(&under).unwrap_or(&url).to_string();
    Ok(Written {
        copy: Some(CopyKey {
            key,
            number: uploaded.id,
        }),
        url: Url::parse(&url).ok().map(|url| uri(&url)),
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
