// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Requests and answers as `http.request` carries them (PROTO-22): text as text, any other
//! bytes in base64, and an upload around a handle to bytes that never cross (PROTO-24).

use bytes::Bytes;
use data_encoding::BASE64;
use http::{HeaderMap, HeaderName, HeaderValue};

use crate::blob::BlobBody;
use crate::protocol::{HttpBody, HttpCost, HttpHeader};
use crate::transport::Cost;

/// Headers on the wire. A value that isn't UTF-8 keeps what can be read of it.
pub(crate) fn headers_to_wire(headers: &HeaderMap) -> Vec<HttpHeader> {
    headers
        .iter()
        .map(|(name, value)| HttpHeader {
            name: name.to_string(),
            value: String::from_utf8_lossy(value.as_bytes()).into_owned(),
        })
        .collect()
}

/// Headers off the wire; none when one can't be a header.
pub(crate) fn headers_from_wire(headers: Vec<HttpHeader>) -> Option<HeaderMap> {
    headers
        .into_iter()
        .map(|header| {
            let name = HeaderName::try_from(header.name).ok()?;
            let value = HeaderValue::from_bytes(header.value.as_bytes()).ok()?;
            Some((name, value))
        })
        .collect()
}

/// A body on the wire; none for an empty one.
pub(crate) fn body_to_wire(body: &Bytes) -> Option<HttpBody> {
    if body.is_empty() {
        return None;
    }
    Some(match std::str::from_utf8(body) {
        Ok(text) => HttpBody::Text { text: text.into() },
        Err(_) => HttpBody::Base64 {
            base64: BASE64.encode(body),
        },
    })
}

pub(crate) fn upload_to_wire(upload: BlobBody) -> HttpBody {
    HttpBody::Blob {
        before: BASE64.encode(&upload.before),
        blob: upload.blob,
        after: BASE64.encode(&upload.after),
    }
}

/// A body off the wire: bytes, or the upload that stands for them.
#[cfg_attr(
    not(feature = "client"),
    allow(dead_code, reason = "a connector is never sent an upload")
)]
pub(crate) enum Body {
    Bytes(Bytes),
    Upload(BlobBody),
}

/// A body off the wire, or the field of it that isn't base64.
pub(crate) fn body_from_wire(body: Option<HttpBody>) -> Result<Body, &'static str> {
    let decoded = |text: String, field| match BASE64.decode(text.as_bytes()) {
        Ok(bytes) => Ok(Bytes::from(bytes)),
        Err(_) => Err(field),
    };
    Ok(match body {
        None => Body::Bytes(Bytes::new()),
        Some(HttpBody::Text { text }) => Body::Bytes(text.into()),
        Some(HttpBody::Base64 { base64 }) => Body::Bytes(decoded(base64, "body.base64")?),
        Some(HttpBody::Blob {
            before,
            blob,
            after,
        }) => Body::Upload(BlobBody {
            before: decoded(before, "body.before")?,
            blob,
            after: decoded(after, "body.after")?,
        }),
    })
}

/// What the answer of `exchange`, a request of `call`, says about its cost.
pub(crate) fn cost_to_wire(call: u64, exchange: u64, cost: Cost) -> HttpCost {
    HttpCost {
        call,
        exchange,
        spent: cost.spent,
        limit: cost.limit,
        remaining: cost.remaining,
        reset: cost.reset,
        secondary_limit: cost.secondary_limit.then_some(true),
    }
}

#[cfg(feature = "client")]
pub(crate) fn cost_from_wire(cost: HttpCost) -> Cost {
    Cost {
        spent: cost.spent,
        limit: cost.limit,
        remaining: cost.remaining,
        reset: cost.reset,
        secondary_limit: cost.secondary_limit.unwrap_or(false),
    }
}
