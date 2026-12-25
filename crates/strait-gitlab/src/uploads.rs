// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The project upload endpoints the `gitlab` crate lists as "Todo" (GL-1). An upload is the
//! one request that draws on the `uploads` bucket (GL-5), and its bytes are the engine's
//! (PROTO-24). #37 writes a body's attachments through them too.

use bytes::Bytes;
use gitlab::api::endpoint_prelude::*;
use http::{Request, StatusCode, header};
use serde::Deserialize;
use strait_sdk::blob::BlobBody;
use strait_sdk::protocol::{Blob, Outcome, Unreadable};

use crate::UPLOADS;
use crate::assets::file_name;
use crate::client::{Client, REST, decode};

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
    pub(crate) url: Option<String>,
}

/// A project's upload, as its listing holds one.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct ListedUpload {
    pub(crate) id: u64,
    pub(crate) size: u64,
    pub(crate) filename: String,
}

/// `POST /projects/:id/uploads`: uploads one file, on the `uploads` bucket. One over the
/// instance's limit, which its administrator sets and no endpoint tells, is a `validation` of
/// its size (GL-10).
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
    let id = match answer.id {
        Some(id) => Some(id),
        None => match &url {
            Some(url) => listed(client, project, &file_name(url), size).await,
            None => None,
        },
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
/// id, and doesn't answer it. An older one lists none, and nothing deletes its bytes.
async fn listed(client: &Client, project: u64, file: &str, size: u64) -> Option<u64> {
    let list = ListUploads {
        project,
        page: 1,
        per_page: NEWEST,
    };
    let newest: Vec<ListedUpload> = client.get(&list).await.ok()?;
    let mut newest = newest.iter();
    let upload = newest.find(|upload| upload.filename == file && upload.size == size)?;
    Some(upload.id)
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
