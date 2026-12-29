// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a Forgejo response's status means. Any 2xx is success, since Forgejo answers some
//! `PATCH`es with `201` (FJ-5).

use http::{HeaderMap, StatusCode};
use strait_sdk::protocol::{Outcome, Unreadable};

/// Whether a refused repository create says its namespace holds as many repositories as
/// it may (FJ-42): Forgejo's `ErrReachLimitOfRepo`, "user has reached maximum limit of
/// repositories [limit: N]", for an organization as for a user. A `403` and a `422` with that
/// message are both read so. Forgejo 17.0 answers a bare `500` instead, which the create tells
/// by the read after it (KIT-C24). The message is only matched, never kept.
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

/// Forgejo's token scopes, its closed list (`models/auth/access_token_scope.go`, v17.0.3).
const TOKEN_SCOPES: [&str; 20] = [
    "all",
    "public-only",
    "read:activitypub",
    "write:activitypub",
    "read:admin",
    "write:admin",
    "read:issue",
    "write:issue",
    "read:misc",
    "write:misc",
    "read:notification",
    "write:notification",
    "read:organization",
    "write:organization",
    "read:package",
    "write:package",
    "read:repository",
    "write:repository",
    "read:user",
    "write:user",
];

/// The token scopes a refusal names as lacking. Forgejo checks a route's scopes before
/// anything else and answers "token does not have at least one of required scope(s):
/// [read:organization]" (`routers/api/v1/api.go`, `tokenRequiresScopes`). Only values from
/// the closed list are kept, in the order named: the message itself is never kept, so a
/// report can name what the token lacks without any of the forge's text (FJ-6, CLI-31).
pub(crate) fn lacking_scopes(body: &[u8]) -> Vec<String> {
    #[derive(serde::Deserialize)]
    struct Answer {
        message: Option<String>,
    }
    let Some(message) = serde_json::from_slice::<Answer>(body)
        .ok()
        .and_then(|answer| answer.message)
    else {
        return Vec::new();
    };
    let Some(listed) = message
        .split_once("required scope(s):")
        .and_then(|(_, rest)| rest.split_once('['))
        .and_then(|(_, rest)| rest.split_once(']'))
        .map(|(listed, _)| listed)
    else {
        return Vec::new();
    };
    let mut scopes: Vec<String> = Vec::new();
    for named in listed.split([' ', ',']).filter(|named| !named.is_empty()) {
        if let Some(scope) = TOKEN_SCOPES.iter().find(|scope| **scope == named)
            && !scopes.iter().any(|kept| kept == scope)
        {
            scopes.push(scope.to_string());
        }
    }
    scopes
}

/// The outcome a non-2xx response stands for, its body read only for the token scopes a
/// refusal names (FJ-6). A `5xx` reaches the connector only where its route pins it (FJ-37):
/// the engine assigns `unavailable` to any other.
pub(crate) fn from_response(status: StatusCode, headers: &HeaderMap, body: &[u8]) -> Outcome {
    match from_status(status, headers) {
        Outcome::Refused { lacking, .. } if status == StatusCode::FORBIDDEN => Outcome::Refused {
            lacking,
            token_scopes: lacking_scopes(body),
        },
        outcome => outcome,
    }
}

/// What a `403` says the account lacks, when it names no token scope.
pub(crate) const PERMISSION: &str = "a permission";

/// The outcome a non-2xx response's status stands for.
pub(crate) fn from_status(status: StatusCode, headers: &HeaderMap) -> Outcome {
    match status {
        StatusCode::CONFLICT => Outcome::PathTaken,
        StatusCode::UNPROCESSABLE_ENTITY => Outcome::Validation { field: None },
        StatusCode::UNAUTHORIZED => Outcome::NoAccess,
        StatusCode::FORBIDDEN => Outcome::refused(PERMISSION),
        // A write inside an archived repository, which the engine unarchives first
        // (FJ-18, ENG-25).
        StatusCode::LOCKED => Outcome::refused("an unarchived repository"),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(message: &str) -> Vec<u8> {
        serde_json::json!({ "message": message, "url": "https://forgejo.example/api/swagger" })
            .to_string()
            .into_bytes()
    }

    /// FJ-A2 (part): a `403` naming a missing token scope names it, from the closed list.
    #[test]
    fn a_refusal_names_only_the_scopes_on_forgejos_list() {
        let named = |message: &str| lacking_scopes(&answer(message));
        assert_eq!(
            named("token does not have at least one of required scope(s): [read:organization]"),
            ["read:organization"]
        );
        assert_eq!(
            named(
                "token does not have at least one of required scope(s): [write:issue write:repository]"
            ),
            ["write:issue", "write:repository"]
        );
        // Words off the list are never kept, whatever the message holds.
        assert_eq!(
            named("token does not have at least one of required scope(s): [SENTINEL write:issue]"),
            ["write:issue"]
        );
        assert!(named("user does not have permission").is_empty());
        assert!(lacking_scopes(b"<html>a proxy's page</html>").is_empty());
    }

    #[test]
    fn only_a_403_reads_its_body() {
        let body = answer("token does not have at least one of required scope(s): [write:issue]");
        let refused = from_response(StatusCode::FORBIDDEN, &HeaderMap::new(), &body);
        assert_eq!(
            refused,
            Outcome::Refused {
                lacking: "a permission".into(),
                token_scopes: vec!["write:issue".into()],
            }
        );
        assert_eq!(
            refused.to_string(),
            "refused: the token scope write:issue lacking"
        );
        let locked = from_response(StatusCode::LOCKED, &HeaderMap::new(), &body);
        assert_eq!(locked, Outcome::refused("an unarchived repository"));
    }
}
