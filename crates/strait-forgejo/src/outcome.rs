// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a Forgejo response's status means. Any 2xx is success, since Forgejo answers some
//! `PATCH`es with `201` (FJ-5).

use std::time::Duration;

use http::{HeaderMap, StatusCode};
use strait_sdk::protocol::Outcome;

/// The outcome a non-2xx response stands for. A `5xx` is `unavailable`, which the engine
/// assigns (PROTO-25).
pub(crate) fn from_status(status: StatusCode, headers: &HeaderMap) -> Outcome {
    match status {
        StatusCode::CONFLICT => Outcome::PathTaken,
        StatusCode::UNPROCESSABLE_ENTITY => Outcome::Validation { field: None },
        StatusCode::UNAUTHORIZED => Outcome::NoAccess,
        StatusCode::FORBIDDEN => Outcome::Refused {
            lacking: "a permission".into(),
        },
        StatusCode::NOT_FOUND => Outcome::NotFound,
        StatusCode::TOO_MANY_REQUESTS => Outcome::RateLimited {
            retry_after: headers
                .get(http::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<u64>().ok())
                .map(Duration::from_secs),
        },
        status if status.is_server_error() => Outcome::Unavailable,
        status => Outcome::ProtocolError {
            detail: format!("unexpected status {}", status.as_u16()),
        },
    }
}
