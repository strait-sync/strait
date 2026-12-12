// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a GitHub response's status means, as an outcome.

use std::time::Duration;

use http::{HeaderMap, StatusCode};
use strait_sdk::protocol::Outcome;

/// The outcome a non-success response stands for. A `5xx` is `unavailable`, which the
/// engine assigns (PROTO-25).
pub(crate) fn from_status(status: StatusCode, headers: &HeaderMap) -> Outcome {
    let retry_after = headers
        .get(http::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(Duration::from_secs);
    let exhausted = headers
        .get("x-ratelimit-remaining")
        .is_some_and(|value| value.as_bytes() == b"0");
    match status {
        StatusCode::TOO_MANY_REQUESTS => Outcome::RateLimited { retry_after },
        StatusCode::FORBIDDEN if retry_after.is_some() || exhausted => {
            Outcome::RateLimited { retry_after }
        }
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Outcome::NoAccess,
        StatusCode::NOT_FOUND | StatusCode::GONE => Outcome::NotFound,
        status if status.is_server_error() => Outcome::Unavailable,
        status => Outcome::ProtocolError {
            detail: format!("unexpected status {}", status.as_u16()),
        },
    }
}
