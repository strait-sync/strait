// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The upload of one file into a list of attachments: a release's (FJ-29), an issue's or a
//! comment's (FJ-30), or what is there already of an earlier one whose answer never came
//! (FJ-31). Its bytes are the engine's (PROTO-24).

use bytes::Bytes;
use forgejo_api::structs::{Attachment, AttachmentType};
use http::{Request, StatusCode};
use strait_sdk::blob::BlobBody;
use strait_sdk::protocol::{Blob, Outcome, PendingUpload};
use strait_sdk::request::with_query;
use strait_sdk::transport::{HttpService, send};

use crate::endpoints::{Endpoints, Route};
use crate::write::index;
use crate::{call, decode, missing, outcome};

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
        StatusCode::NOT_FOUND => Err(no_list(transport, endpoints, holder).await),
        status => Err(outcome::from_response(
            status,
            response.headers(),
            response.body(),
        )),
    }
}

/// What a list's `404` says: its holder is gone, or it has no list.
async fn no_list(transport: &HttpService, endpoints: &Endpoints, holder: Route<'_>) -> Outcome {
    match call(transport, endpoints.request(&holder, None)).await {
        Ok(_) => Outcome::Validation { field: None },
        Err(outcome) => outcome,
    }
}

/// What a list holds under a file's name, but for the copies the engine holds of other files:
/// what may be the upload `pending` tells of (FJ-31). Forgejo answers a list whole, in no
/// pages. One that can't be read is its outcome: what it holds may be that upload.
pub(crate) async fn named(
    transport: &HttpService,
    endpoints: &Endpoints,
    (list, holder): (Route<'_>, Route<'_>),
    name: &str,
    pending: &PendingUpload,
) -> Result<Vec<Attachment>, Outcome> {
    let mut held: Vec<Attachment> = match call(transport, endpoints.request(&list, None)).await {
        Ok(body) => decode(body)?,
        Err(Outcome::NotFound) => return Err(no_list(transport, endpoints, holder).await),
        Err(outcome) => return Err(outcome),
    };
    held.retain(|one| one.name.as_deref() == Some(name));
    let mut named = Vec::with_capacity(held.len());
    for one in held {
        let id = index(one.id, "id")?.to_string();
        if !pending.taken.iter().any(|copy| copy.key == id) {
            named.push(one);
        }
    }
    Ok(named)
}

/// Whether an attachment is a file of `size` bytes, and no link a person made.
pub(crate) fn is_of_size(held: &Attachment, size: u64) -> Result<bool, Outcome> {
    let stored = index(held.size, "size")?;
    Ok(stored == size && held.r#type != Some(AttachmentType::External))
}

/// Whether an attachment was created once `pending` was first sent. Forgejo's dates are cut
/// down to the second.
pub(crate) fn is_no_older(held: &Attachment, pending: &PendingUpload) -> Result<bool, Outcome> {
    let created_at = held.created_at.ok_or_else(|| missing("created_at"))?;
    Ok(created_at.unix_timestamp() >= pending.since.as_second())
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
