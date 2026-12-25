// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The upload of one file into a list of attachments: a release's (FJ-29), an issue's or a
//! comment's (FJ-30). Its bytes are the engine's (PROTO-24).

use bytes::Bytes;
use forgejo_api::structs::Attachment;
use http::{Request, StatusCode};
use strait_sdk::blob::BlobBody;
use strait_sdk::protocol::{Blob, Outcome};
use strait_sdk::request::with_query;
use strait_sdk::transport::{HttpService, send};

use crate::endpoints::{Endpoints, Route};
use crate::{call, decode, outcome};

/// Uploads a file to the list `into`, of the object `holder` reads, and says which of its size
/// and its type a refusal is for.
pub(crate) async fn file(
    transport: &HttpService,
    endpoints: &Endpoints,
    (into, holder): (Route<'_>, Route<'_>),
    name: &str,
    blob: Blob,
) -> Result<Attachment, Outcome> {
    let request = request(endpoints, &into, name, blob)?;
    let response = send(transport, request).await?;
    match response.status() {
        status if status.is_success() => decode(response.into_body()),
        // A proxy's limit under the one Forgejo states, or an account's quota.
        StatusCode::PAYLOAD_TOO_LARGE => Err(Outcome::Validation {
            field: Some("size".into()),
        }),
        // Its type isn't one the instance takes: for a release's, one of `[repository.release]
        // ALLOWED_TYPES`, which no endpoint tells (FJ-10). The request itself is always whole.
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => Err(Outcome::Validation {
            field: Some("content_type".into()),
        }),
        // Its holder is gone, or the instance takes no attachment at all (FJ-10): then no file
        // is ever taken, and this one is left out rather than uploaded again.
        StatusCode::NOT_FOUND => {
            call(transport, endpoints.request(&holder, None)).await?;
            Err(Outcome::Validation { field: None })
        }
        status => Err(outcome::from_response(
            status,
            response.headers(),
            response.body(),
        )),
    }
}

/// One file part, `attachment`, around the engine's bytes. Its name is in the query too, which
/// the API takes as the attachment's.
fn request(
    endpoints: &Endpoints,
    into: &Route<'_>,
    name: &str,
    blob: Blob,
) -> Result<Request<Bytes>, Outcome> {
    let url = with_query(endpoints.url(into), "name", name);
    let mut request = endpoints.request(into, None);
    *request.uri_mut() = url.as_str().parse().map_err(|_| Outcome::Validation {
        field: Some("name".into()),
    })?;
    let (content_type, body) =
        BlobBody::multipart("attachment", name, "application/octet-stream", blob);
    request
        .headers_mut()
        .insert(http::header::CONTENT_TYPE, content_type);
    request.extensions_mut().insert(body);
    Ok(request)
}
