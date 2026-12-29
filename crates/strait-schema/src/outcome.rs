// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Outcomes as errors. None of them carries a forge's text, so each can be shown and
//! logged (ADR 0016).

use std::fmt;

use crate::protocol::{Outcome, Unreadable};

impl Outcome {
    /// The outcome's name, as the protocol writes it: what a rejection record and a
    /// sync-log entry keep of one (ST-8).
    pub fn name(&self) -> &'static str {
        match self {
            Outcome::NotFound => "not_found",
            Outcome::NoAccess => "no_access",
            Outcome::Moved { .. } => "moved",
            Outcome::Deleted => "deleted",
            Outcome::Incomplete { .. } => "incomplete",
            Outcome::Validation { .. } => "validation",
            Outcome::RateLimited { .. } => "rate_limited",
            Outcome::CursorUnusable => "cursor_unusable",
            Outcome::PathTaken => "path_taken",
            Outcome::NamespaceFull => "namespace_full",
            Outcome::FailedAlone => "failed_alone",
            Outcome::Refused { .. } => "refused",
            Outcome::UnreadableResponse { .. } => "unreadable_response",
            Outcome::ProtocolError { .. } => "protocol_error",
            Outcome::Unavailable => "unavailable",
        }
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Outcome::NotFound => f.write_str("not found"),
            Outcome::NoAccess => f.write_str("no access"),
            Outcome::Moved { .. } => f.write_str("moved"),
            Outcome::Deleted => f.write_str("deleted"),
            Outcome::Incomplete { reason, fields } if fields.is_empty() => {
                write!(f, "incomplete: {reason}")
            }
            Outcome::Incomplete { reason, fields } => {
                write!(f, "incomplete ({}): {reason}", fields.join(", "))
            }
            Outcome::Validation { field: None } => f.write_str("validation failed"),
            Outcome::Validation { field: Some(field) } => {
                write!(f, "validation failed on {field}")
            }
            Outcome::RateLimited { .. } => f.write_str("rate limited"),
            Outcome::CursorUnusable => f.write_str("cursor unusable"),
            Outcome::PathTaken => f.write_str("path taken"),
            Outcome::NamespaceFull => f.write_str("namespace full"),
            Outcome::FailedAlone => f.write_str(
                "the destination probably can't take it: it failed on this request, and answers \
                 others",
            ),
            // The scopes come from the forge's closed list, never its message (CLI-31).
            Outcome::Refused { token_scopes, .. } if token_scopes.len() == 1 => {
                write!(f, "refused: the token scope {} lacking", token_scopes[0])
            }
            Outcome::Refused { token_scopes, .. } if !token_scopes.is_empty() => write!(
                f,
                "refused: one of the token scopes {} lacking",
                token_scopes.join(", ")
            ),
            Outcome::Refused { lacking, .. } => write!(f, "refused: {lacking} lacking"),
            Outcome::UnreadableResponse { unreadable } => {
                write!(f, "unreadable response: {unreadable}")
            }
            Outcome::ProtocolError { detail } => write!(f, "protocol error: {detail}"),
            Outcome::Unavailable => f.write_str("unavailable"),
        }
    }
}

impl std::error::Error for Outcome {}

impl fmt::Display for Unreadable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unreadable::Body { line, column } => {
                write!(f, "the body doesn't decode (line {line}, column {column})")
            }
            Unreadable::Truncated => f.write_str("the body couldn't be read whole"),
            Unreadable::MissingField { field } => write!(f, "the field {field} is missing"),
            Unreadable::Status { status } => {
                write!(f, "the status {status} means nothing to the connector")
            }
        }
    }
}

impl std::error::Error for Unreadable {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{RepositoryPath, Successor};

    #[test]
    fn an_outcomes_name_is_its_schema_value() {
        for outcome in [
            Outcome::NotFound,
            Outcome::NoAccess,
            Outcome::Moved {
                successor: Box::new(Successor {
                    key: "900010".into(),
                    repository: "4243".into(),
                    path: RepositoryPath {
                        owner: "acme".into(),
                        name: "gadgets".into(),
                    },
                    number: 7,
                }),
            },
            Outcome::Deleted,
            Outcome::Incomplete {
                fields: Vec::new(),
                reason: "a page".into(),
            },
            Outcome::Validation { field: None },
            Outcome::RateLimited { retry_after: None },
            Outcome::CursorUnusable,
            Outcome::PathTaken,
            Outcome::NamespaceFull,
            Outcome::FailedAlone,
            Outcome::refused("a permission"),
            Outcome::from(Unreadable::Truncated),
            Outcome::ProtocolError {
                detail: "a detail".into(),
            },
            Outcome::Unavailable,
        ] {
            let written = serde_json::to_value(&outcome).unwrap();
            assert_eq!(written["kind"], outcome.name());
        }
    }

    #[test]
    fn a_refusal_names_the_token_scopes_the_forge_named() {
        assert_eq!(
            Outcome::refused("a permission").to_string(),
            "refused: a permission lacking"
        );
        let one = Outcome::Refused {
            lacking: "a permission".into(),
            token_scopes: vec!["read:organization".into()],
        };
        assert_eq!(
            one.to_string(),
            "refused: the token scope read:organization lacking"
        );
        let either = Outcome::Refused {
            lacking: "a permission".into(),
            token_scopes: vec!["read:repository".into(), "write:repository".into()],
        };
        assert_eq!(
            either.to_string(),
            "refused: one of the token scopes read:repository, write:repository lacking"
        );
    }
}
