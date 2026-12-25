// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The project upload endpoints the `gitlab` crate lists as "Todo" (GL-1). An upload is the
//! one request that draws on the `uploads` bucket (GL-5), and its bytes are the engine's
//! (PROTO-24). A release's assets go through them, and so do the attachments of bodies.

use bytes::Bytes;
use gitlab::api::endpoint_prelude::*;
use gitlab::api::users::CurrentUser;
use http::{Request, StatusCode, header};
use serde::Deserialize;
use strait_sdk::blob::BlobBody;
use strait_sdk::protocol::{Blob, Outcome, Unreadable};

use crate::UPLOADS;
use crate::assets::file_name;
use crate::client::{Client, REST, decode};
use crate::repositories::built;

/// The refusal of a method no route of a path has.
const NO_SUCH_METHOD: Outcome = Outcome::UnreadableResponse {
    unreadable: Unreadable::Status { status: 405 },
};

/// How many of the newest uploads are looked through for the one just made.
const NEWEST: u64 = 20;

/// A file just uploaded, as GitLab answers it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Answer {
    /// From GitLab 17.3 on.
    pub(crate) id: Option<u64>,
    /// Its path under the instance. By the project's id from GitLab 17.1 on, it outlives a
    /// rename; an older one answers it by the project's path, which doesn't.
    pub(crate) full_path: Option<String>,
}

/// A file just uploaded: the id it is deleted by, where GitLab says or lists it, and its URL
/// by the project's id, where GitLab answers that one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Upload {
    pub(crate) id: Option<u64>,
    url: Option<String>,
}

impl Upload {
    /// Its URL by the project's id. The path-based form, which an older GitLab answers alone,
    /// is never taken for it: a rename breaks that one.
    pub(crate) fn url(&self) -> Result<String, Outcome> {
        self.url.clone().ok_or_else(|| Outcome::ProtocolError {
            detail: "a GitLab upload answered no path by its project's id".into(),
        })
    }
}

/// A project's upload, as its listing holds one.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct ListedUpload {
    pub(crate) id: u64,
    pub(crate) size: u64,
    pub(crate) filename: String,
    pub(crate) uploaded_by: Option<Uploader>,
}

/// The account that made an upload.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Uploader {
    pub(crate) id: u64,
}

/// `POST /projects/:id/uploads`: uploads one file, on the `uploads` bucket. One over the
/// instance's limit, which its administrator sets and no endpoint tells, is a `validation` of
/// its size (GL-10).
///
/// An upload whose id GitLab holds and couldn't say for now is an error, with its bytes there:
/// a link to them could be deleted without them. They are uploaded again with the asset, and
/// the first ones stay, under a secret nobody was given.
pub(crate) async fn upload(
    client: &Client,
    project: u64,
    filename: &str,
    blob: Blob,
) -> Result<Upload, Outcome> {
    let id = project.to_string();
    let url = client.under(REST.into_iter().chain(["projects", &id, "uploads"]));
    let size = blob.size;
    let (content_type, body) =
        BlobBody::multipart("file", filename, "application/octet-stream", blob);
    let mut request = Request::post(url.as_str())
        .header(header::CONTENT_TYPE, content_type)
        .body(Bytes::new())
        .map_err(|_| Outcome::ProtocolError {
            detail: "a GitLab request couldn't be built".into(),
        })?;
    request.extensions_mut().insert(body);
    let answered = client.send(UPLOADS, request).await.map_err(|refusal| {
        let too_large = Outcome::from(Unreadable::Status {
            status: StatusCode::PAYLOAD_TOO_LARGE.as_u16(),
        });
        match refusal.outcome {
            outcome if outcome == too_large => Outcome::Validation {
                field: Some("size".into()),
            },
            outcome => outcome,
        }
    })?;
    let answer: Answer = decode(answered.body())?;
    let path = answer.full_path.as_deref().unwrap_or_default();
    // A relative root is in GitLab's path already.
    let by_id = format!("/-/project/{project}/uploads/");
    let url = path
        .split_once(by_id.as_str())
        .map(|(_, file)| format!("{}{file}", under(client, project)));
    let id = match (answer.id, &url) {
        (None, Some(url)) => listed(client, project, &file_name(url), size).await?,
        (id, _) => id,
    };
    Ok(Upload { id, url })
}

/// What the URL of a project's uploads starts with, by its id.
pub(crate) fn under(client: &Client, project: u64) -> String {
    let project = project.to_string();
    let uploads = ["-", "project", &project, "uploads", ""];
    client.under(uploads).into()
}

/// The id of the `file` just uploaded, from the listing: GitLab 17.2 deletes an upload by its
/// id, and doesn't answer it. It is the newest of that file the token's own account made: a
/// person may have uploaded one of the same name and size since. None where nothing deletes
/// its bytes: an older GitLab lists no uploads, and one an account may not list, it may not
/// delete either.
async fn listed(
    client: &Client,
    project: u64,
    file: &str,
    size: u64,
) -> Result<Option<u64>, Outcome> {
    let list = ListUploads {
        project,
        page: 1,
        per_page: NEWEST,
    };
    let mut newest: Vec<ListedUpload> = match client.get(&list).await {
        Ok(newest) => newest,
        Err(refusal) => {
            return match refusal.outcome {
                Outcome::NotFound | Outcome::Refused { .. } | NO_SUCH_METHOD => Ok(None),
                outcome => Err(outcome),
            };
        }
    };
    newest.retain(|upload| upload.filename == file && upload.size == size);
    if newest.is_empty() {
        return Ok(None);
    }
    let account = Some(account(client).await?);
    let own = newest
        .iter()
        .find(|upload| upload.uploaded_by.as_ref() == account.as_ref());
    Ok(own.map(|upload| upload.id))
}

/// The account the token is.
async fn account(client: &Client) -> Result<Uploader, Outcome> {
    Ok(client.get(&built(CurrentUser::builder().build())?).await?)
}

/// `DELETE /projects/:id/uploads/:upload_id`, done where there is no such upload, for which
/// GitLab answers `400`.
pub(crate) async fn delete(client: &Client, project: u64, upload: u64) -> Result<(), Outcome> {
    match client.call(&DeleteUpload { project, upload }).await {
        Ok(_) => Ok(()),
        Err(refusal) => match refusal.outcome {
            Outcome::NotFound | Outcome::Validation { .. } => Ok(()),
            outcome => Err(outcome),
        },
    }
}

/// `GET /projects/:id/uploads`, one page, the newest first.
#[derive(Debug)]
pub(crate) struct ListUploads {
    pub(crate) project: u64,
    pub(crate) page: u64,
    pub(crate) per_page: u64,
}

impl Endpoint for ListUploads {
    fn method(&self) -> Method {
        Method::GET
    }

    fn endpoint(&self) -> Cow<'static, str> {
        format!("projects/{}/uploads", self.project).into()
    }

    fn parameters(&self) -> QueryParams<'_> {
        let mut parameters = QueryParams::default();
        parameters
            .push("page", self.page)
            .push("per_page", self.per_page);
        parameters
    }
}

/// `DELETE /projects/:id/uploads/:upload_id`.
#[derive(Debug)]
pub(crate) struct DeleteUpload {
    pub(crate) project: u64,
    pub(crate) upload: u64,
}

impl Endpoint for DeleteUpload {
    fn method(&self) -> Method {
        Method::DELETE
    }

    fn endpoint(&self) -> Cow<'static, str> {
        format!("projects/{}/uploads/{}", self.project, self.upload).into()
    }
}
