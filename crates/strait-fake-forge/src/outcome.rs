// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What the forge's answers mean: their JSON, or the outcome their status stands for.

use bytes::Bytes;
use http::StatusCode;
use serde::de::DeserializeOwned;
use strait_sdk::protocol::{Outcome, Unreadable};

use crate::api;

/// An answer's body, or the outcome its status stands for; any 2xx is success.
pub(crate) fn answered<T: DeserializeOwned>(
    response: &http::Response<Bytes>,
) -> Result<T, Outcome> {
    let status = response.status();
    if status.is_success() {
        decode(response.body())
    } else {
        Err(outcome_of(status, response.headers(), response.body()))
    }
}

/// A JSON answer, decoded.
pub(crate) fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, Outcome> {
    serde_json::from_slice(body).map_err(|error| {
        // Where decoding stopped, never serde's message, which quotes the forge's values.
        Outcome::from(Unreadable::Body {
            line: error.line() as u64,
            column: error.column() as u64,
        })
    })
}

/// The outcome a non-2xx status stands for. The engine assigns a `5xx` `unavailable` before
/// a connector sees it, but for one the connector pinned as an answer about the item. A `429` is
/// `rate_limited`, the engine waiting for its `Retry-After` itself. A `403` for a missing token
/// scope names the scopes, each from the forge's closed list, never anything else of its answer.
pub(crate) fn outcome_of(status: StatusCode, headers: &http::HeaderMap, body: &[u8]) -> Outcome {
    match status {
        StatusCode::UNAUTHORIZED => Outcome::NoAccess,
        StatusCode::FORBIDDEN => Outcome::Refused {
            lacking: "a permission".into(),
            token_scopes: serde_json::from_slice::<api::Refusal>(body)
                .ok()
                .filter(|refusal| refusal.reason == api::MISSING_SCOPE)
                .map(|refusal| {
                    refusal
                        .scopes
                        .into_iter()
                        .filter(|scope| api::TOKEN_SCOPES.contains(&scope.as_str()))
                        .collect()
                })
                .unwrap_or_default(),
        },
        StatusCode::NOT_FOUND => Outcome::NotFound,
        StatusCode::CONFLICT => Outcome::PathTaken,
        // Forgejo's answer to a write inside an archived repository.
        StatusCode::LOCKED => Outcome::refused("an unarchived repository"),
        StatusCode::UNPROCESSABLE_ENTITY => Outcome::Validation { field: None },
        StatusCode::TOO_MANY_REQUESTS => Outcome::RateLimited {
            retry_after: headers
                .get(http::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse().ok()),
        },
        status => Outcome::from(Unreadable::Status {
            status: status.as_u16(),
        }),
    }
}
