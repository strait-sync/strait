// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a Forgejo response's status means. Any 2xx is success, since Forgejo answers some
//! `PATCH`es with `201` (FJ-5).

use http::{HeaderMap, StatusCode};
use strait_sdk::protocol::{Outcome, Unreadable};

/// The outcome a non-2xx response stands for. A `5xx` never reaches the connector: the
/// engine assigns it `unavailable` (PROTO-27).
pub(crate) fn from_status(status: StatusCode, headers: &HeaderMap) -> Outcome {
    match status {
        StatusCode::CONFLICT => Outcome::PathTaken,
        StatusCode::UNPROCESSABLE_ENTITY => Outcome::Validation { field: None },
        StatusCode::UNAUTHORIZED => Outcome::NoAccess,
        StatusCode::FORBIDDEN => Outcome::Refused {
            lacking: "a permission".into(),
        },
        // A write inside an archived repository, which the engine unarchives first
        // (FJ-18, ENG-25).
        StatusCode::LOCKED => Outcome::Refused {
            lacking: "an unarchived repository".into(),
        },
        StatusCode::NOT_FOUND => Outcome::NotFound,
        StatusCode::TOO_MANY_REQUESTS => Outcome::RateLimited {
            retry_after: headers
                .get(http::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<u64>().ok()),
        },
        status => Outcome::from(Unreadable::Status {
            status: status.as_u16(),
        }),
    }
}
