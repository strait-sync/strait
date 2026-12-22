// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The project upload endpoints the `gitlab` crate lists as "Todo" (GL-1). An upload is the
//! one request that draws on the `uploads` bucket (GL-5), and is built whole here: the
//! crate's endpoints can't name a multipart body's boundary. #36 and #37 write release
//! assets and attachments through them.

#![cfg_attr(
    not(test),
    expect(dead_code, reason = "uploads are written by #36 and #37")
)]

use bytes::Bytes;
use gitlab::api::endpoint_prelude::*;
use http::{Request, header};
use serde::Deserialize;
use strait_sdk::protocol::Outcome;

use crate::UPLOADS;
use crate::client::{Client, REST, decode};
use crate::outcome::Refusal;

/// A file just uploaded.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Upload {
    pub(crate) id: Option<u64>,
    /// Its path under the instance. By the project's id from GitLab 17.1 on, it outlives a
    /// rename; an older one answers it by the project's path, which doesn't: whoever writes
    /// it in a link goes by the capability the probe reports (SCOPE-11).
    pub(crate) full_path: Option<String>,
}

/// A project's upload, as its listing holds one.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct ListedUpload {
    pub(crate) id: u64,
    pub(crate) size: u64,
    pub(crate) filename: String,
    pub(crate) created_at: jiff::Timestamp,
}

/// `POST /projects/:id/uploads`: uploads one file, on the `uploads` bucket.
pub(crate) async fn upload(
    client: &Client,
    project: u64,
    filename: &str,
    content: &[u8],
) -> Result<Upload, Refusal> {
    let project = project.to_string();
    let url = client.under(REST.into_iter().chain(["projects", &project, "uploads"]));
    let (boundary, body) = multipart(filename, content);
    let request = Request::post(url.as_str())
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Bytes::from(body))
        .map_err(|_| Outcome::ProtocolError {
            detail: "a GitLab request couldn't be built".into(),
        })?;
    let answered = client.send(UPLOADS, request).await?;
    Ok(decode(answered.body())?)
}

/// One `file` part, with a boundary its content doesn't hold. The name is the source's: what
/// would end its header or its quotes is encoded, as a browser encodes it (GL-3).
fn multipart(filename: &str, content: &[u8]) -> (String, Vec<u8>) {
    let holds = |boundary: &str| {
        content
            .windows(boundary.len())
            .any(|window| window == boundary.as_bytes())
    };
    let boundary = (0u64..)
        .map(|n| format!("strait-upload-{n:016x}"))
        .find(|boundary| !holds(boundary))
        .expect("a content holds a finite number of boundaries");
    let filename: String = filename
        .chars()
        .map(|c| match c {
            '"' => "%22".to_string(),
            '\r' => "%0D".to_string(),
            '\n' => "%0A".to_string(),
            c => c.to_string(),
        })
        .collect();
    let head = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
         filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    );
    let mut body = head.into_bytes();
    body.extend_from_slice(content);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (boundary, body)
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
