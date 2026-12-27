// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Attachments: the files a body embeds, each by its URL. As a source, the download of one at
//! the URL the forge signs for it, which takes no credential, as GitHub's. As a destination,
//! its upload into the list of the issue or the comment that embeds it, as on Forgejo, or into
//! its repository, as on GitLab (see [`FakeForge::numbering`]).

use http::{Method, StatusCode};
use jiff::Timestamp;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{
    BlobRequest, BlobSource, BlobUpload, CopyKey, Outcome, PendingUpload, ReplicaAttachment,
    ReplicaKey, Written,
};
use strait_sdk::request::{url_with_segments, with_query};
use url::Url;

use crate::assets::refused_for;
use crate::releases::{deleted, named, refused, written};
use crate::{API, FakeForge, answered, api};

/// The key of the attachment `url` leads to on the forge at `web`, if it does to one.
pub(crate) fn key<'a>(url: &'a str, web: &Url) -> Option<&'a str> {
    let id = url
        .strip_prefix(web.as_str())?
        .strip_prefix("attachments/")?;
    let digits = !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit());
    digits.then_some(id)
}

/// Whether the upload `id`, made at `created_at`, may be the one `pending`: made since, and no
/// other file's, which the engine holds.
pub(crate) fn may_be(pending: &PendingUpload, id: u64, created_at: Timestamp) -> bool {
    let id = id.to_string();
    created_at >= pending.since && !pending.taken.iter().any(|copy| copy.key == id)
}

impl FakeForge {
    /// The download of an attachment's bytes, at the URL the forge signs for it in the object
    /// that embeds it, which is read for it.
    pub(crate) async fn attachment_source(
        &self,
        arguments: BlobSource,
    ) -> Result<BlobRequest, Outcome> {
        let Some(embedded_in) = arguments.embedded_in else {
            return Err(Outcome::refused(
                "an attachment's download without the object that embeds it",
            ));
        };
        let path = &arguments.path;
        let mut segments = vec!["repositories", &path.owner, &path.name];
        let number = embedded_in.number.to_string();
        match embedded_in.origin.kind {
            ObjectKind::Comment => segments.extend(["comments", &embedded_in.origin.key]),
            _ => segments.extend(["issues", &number]),
        }
        segments.extend(["attachments", &arguments.origin.key]);
        let signed: api::SignedAttachment = self.get(self.api(segments)).await?;
        Ok(BlobRequest {
            url: signed.url,
            headers: Vec::new(),
            bucket: API.0.to_string(),
            anonymous: Some(true),
            name: Some(signed.name),
        })
    }

    /// Uploads an attachment into the copy that holds it, or into its repository, and answers
    /// with the URL a body links it by. One to resume that landed before is there already, by its
    /// name and its size, and isn't uploaded twice (ENG-85).
    pub(crate) async fn upload_attachment(
        &self,
        arguments: BlobUpload,
        attachment: ReplicaAttachment,
    ) -> Result<Written, Outcome> {
        let url = self.attachments_url(
            &arguments.replica,
            &attachment,
            arguments.parent.as_ref(),
            None,
        )?;
        let landed = match &arguments.resume {
            Some(pending) => {
                let held: Vec<api::Attachment> = self.get(url.clone()).await?;
                held.into_iter().find(|one| {
                    let same = one.name == attachment.name && one.size == arguments.blob.size;
                    same && may_be(pending, one.id, one.created_at)
                })
            }
            None => None,
        };
        let created = match landed {
            Some(landed) => landed,
            None => {
                let url = with_query(url, "name", &attachment.name);
                let answer = self.send_blob(url, arguments.blob).await?;
                match answer.status() {
                    StatusCode::PAYLOAD_TOO_LARGE => return Err(refused("size")),
                    StatusCode::UNPROCESSABLE_ENTITY
                        if refused_for(&answer, api::ATTACHMENT_TYPE) =>
                    {
                        return Err(refused("content_type"));
                    }
                    _ => {}
                }
                answered(&answer)?
            }
        };
        let id = created.id.to_string();
        let mask = FieldMask::new(&arguments.mask);
        // Its link is on the URL the instance is configured with, never the one the forge
        // takes for its own.
        let url = url_with_segments(&self.url, ["attachments", &id]);
        Ok(Written {
            url: Some(url.into()),
            ..written(
                arguments.replica,
                created.id,
                &attachment,
                &attachment,
                mask,
            )
        })
    }
    /// Deletes an attachment and its bytes, from the list of the copy that holds it or from its
    /// repository.
    pub(crate) async fn delete_attachment(
        &self,
        replica: ReplicaKey,
        parent: Option<CopyKey>,
        copy: Option<CopyKey>,
        attachment: ReplicaAttachment,
    ) -> Result<Written, Outcome> {
        let copy = named(copy.as_ref())?;
        let url = self.attachments_url(&replica, &attachment, parent.as_ref(), Some(copy))?;
        self.send(Method::DELETE, url, None::<&()>).await?;
        Ok(deleted(replica))
    }

    /// The list that holds an attachment, a copy's or its repository's, or the attachment
    /// `copy` in it.
    fn attachments_url(
        &self,
        replica: &ReplicaKey,
        attachment: &ReplicaAttachment,
        parent: Option<&CopyKey>,
        copy: Option<u64>,
    ) -> Result<Url, Outcome> {
        let holder = match attachment.held_by {
            _ if self.numbering => None,
            Some(ObjectKind::Comment) => Some(("comments", named(parent)?)),
            _ => {
                let number = parent.and_then(|parent| parent.number);
                let number = number.ok_or_else(|| Outcome::ProtocolError {
                    detail: "an attachment's issue is named by no copy number".into(),
                })?;
                Some(("issues", number))
            }
        };
        let holder = holder.map(|(list, id)| (list, id.to_string()));
        let copy = copy.map(|copy| copy.to_string());
        let mut segments = vec!["repositories", &replica.path.owner, &replica.path.name];
        if let Some((list, id)) = &holder {
            segments.extend([*list, id]);
        }
        segments.push("attachments");
        segments.extend(copy.as_deref());
        Ok(self.api(segments))
    }
}
