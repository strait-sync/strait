// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a GitHub response's status means, as an outcome.

use http::{HeaderMap, StatusCode};
use strait_sdk::protocol::{Outcome, Unreadable};

use crate::cost;

/// The outcome a non-success response stands for. A `5xx` never reaches the connector:
/// the engine assigns it `unavailable` (PROTO-27). A secondary-limit hit is a `403` whose
/// message says so, with or without `Retry-After` (GH-6).
pub(crate) fn from_response(status: StatusCode, headers: &HeaderMap, body: &[u8]) -> Outcome {
    let retry_after = headers
        .get(http::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok());
    let exhausted = headers
        .get("x-ratelimit-remaining")
        .is_some_and(|value| value.as_bytes() == b"0");
    match status {
        StatusCode::TOO_MANY_REQUESTS => Outcome::RateLimited { retry_after },
        StatusCode::FORBIDDEN
            if retry_after.is_some() || exhausted || cost::is_secondary_limit(status, body) =>
        {
            Outcome::RateLimited { retry_after }
        }
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Outcome::NoAccess,
        StatusCode::NOT_FOUND | StatusCode::GONE => Outcome::NotFound,
        status => Outcome::from(Unreadable::Status {
            status: status.as_u16(),
        }),
    }
}
