// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a Forgejo response's status means. Any 2xx is success, since Forgejo answers some
//! `PATCH`es with `201` (FJ-5).

use http::{HeaderMap, StatusCode};
use strait_sdk::protocol::{Outcome, Unreadable};

/// Whether a refused repository create says its namespace holds as many repositories as
/// it may (FJ-42): Forgejo's `ErrReachLimitOfRepo`, "user has reached maximum limit of
/// repositories [limit: N]", for an organization as for a user. The kit pins its status
/// (KIT-C24); until then a `403` and a `422` with that message are both read so. A `5xx`
/// never reaches the connector (PROTO-27). The message is only matched, never kept.
pub(crate) fn namespace_full(status: StatusCode, body: &[u8]) -> bool {
    #[derive(serde::Deserialize)]
    struct Answer {
        message: Option<String>,
    }
    matches!(
        status,
        StatusCode::FORBIDDEN | StatusCode::UNPROCESSABLE_ENTITY
    ) && serde_json::from_slice::<Answer>(body).is_ok_and(|answer| {
        answer
            .message
            .is_some_and(|message| message.contains("maximum limit of repositories"))
    })
}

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
