// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a GitLab refusal means: its status, the token scopes it names, and the fields it
//! names. GitLab's own messages are matched, never kept (ADR 0016).

use std::collections::BTreeMap;
use std::fmt;

use http::{HeaderMap, StatusCode};
use serde::Deserialize;
use strait_sdk::protocol::{Outcome, Unreadable};

/// The scopes a personal or a group access token takes, GitLab's closed list
/// (`lib/gitlab/auth.rb`, v19.6.4).
const TOKEN_SCOPES: [&str; 20] = [
    "api",
    "read_api",
    "read_user",
    "create_runner",
    "manage_runner",
    "k8s_proxy",
    "mcp",
    "mcp_orbit",
    "granular",
    "self_rotate",
    "read_repository",
    "write_repository",
    "read_registry",
    "write_registry",
    "read_virtual_registry",
    "write_virtual_registry",
    "read_service_ping",
    "ai_features",
    "sudo",
    "admin_mode",
];

/// What a `403` says the account lacks, when it names no token scope.
const PERMISSION: &str = "a permission";

/// The role GitLab wants for a visibility change, archiving and a deletion (GL-42).
pub(crate) const OWNER: &str = "the Owner role";

/// What GitLab says of a value another object holds: one of the same project's, or a label of
/// its group's.
const TAKEN: [&str; 2] = ["has already been taken", "already exists at group level"];

/// A request GitLab refused, or one that got no answer: what it means, and the fields its
/// answer named, each with whether it was refused as taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub(crate) outcome: Outcome,
    fields: BTreeMap<String, bool>,
    conflict: bool,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.outcome.fmt(f)
    }
}

impl std::error::Error for Refusal {}

impl From<Outcome> for Refusal {
    fn from(outcome: Outcome) -> Self {
        Refusal {
            outcome,
            fields: BTreeMap::new(),
            conflict: false,
        }
    }
}

impl From<Refusal> for Outcome {
    fn from(refusal: Refusal) -> Self {
        refusal.outcome
    }
}

/// GitLab's error bodies: `message` holds a text, or the errors of each field; `scope`
/// comes with `insufficient_scope` and lists the scopes that would do.
#[derive(Deserialize)]
struct Answer {
    message: Option<serde_json::Value>,
    error: Option<serde_json::Value>,
    scope: Option<String>,
}

impl Refusal {
    /// Reads a non-2xx answer. A `5xx` never reaches the connector: no route of GitLab's is
    /// pinned as answering one for a refused body, the engine assigns `unavailable` to it, and
    /// a `500` to a write is told by the read after it (GL-42).
    pub(crate) fn read(status: StatusCode, headers: &HeaderMap, body: &[u8]) -> Self {
        let answer = serde_json::from_slice::<Answer>(body).ok();
        let outcome = match status {
            StatusCode::BAD_REQUEST | StatusCode::CONFLICT | StatusCode::UNPROCESSABLE_ENTITY => {
                Outcome::Validation { field: None }
            }
            StatusCode::UNAUTHORIZED => Outcome::NoAccess,
            StatusCode::FORBIDDEN => Outcome::Refused {
                lacking: PERMISSION.into(),
                token_scopes: answer.as_ref().map(lacking_scopes).unwrap_or_default(),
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
        };
        let fields = match answer.and_then(|answer| answer.message) {
            Some(serde_json::Value::Object(message)) => message
                .into_iter()
                .map(|(field, errors)| {
                    let mut errors = errors.as_array().into_iter().flatten();
                    let taken = errors.any(|error| {
                        let error = error.as_str().unwrap_or_default();
                        TAKEN.iter().any(|taken| error.contains(taken))
                    });
                    (field, taken)
                })
                .collect(),
            Some(serde_json::Value::String(message)) => shown_fields(&message),
            Some(serde_json::Value::Array(messages)) => full_messages(&messages),
            _ => BTreeMap::new(),
        };
        Refusal {
            outcome,
            fields,
            conflict: status == StatusCode::CONFLICT,
        }
    }

    /// Whether GitLab answered `409`, as it does for an `iid` another issue holds (GL-21), and
    /// to a label's create for a name another label holds.
    pub(crate) fn conflict(&self) -> bool {
        self.conflict
    }

    /// Whether GitLab refused the value of `field`.
    pub(crate) fn names(&self, field: &str) -> bool {
        self.fields.contains_key(field)
    }

    /// The outcome of a refused write: the first of GitLab's fields it names, under the
    /// protocol's name for it, each pair being the two.
    pub(crate) fn of_named(self, fields: &[(&str, &str)]) -> Outcome {
        match fields.iter().find(|(named, _)| self.names(named)) {
            Some((_, field)) => self.of_field(field),
            None => self.outcome,
        }
    }

    /// Whether GitLab refused the value of `field` because another object holds it: known
    /// only of an answer that lists the errors of each field, not of one that is a text.
    pub(crate) fn taken(&self, field: &str) -> bool {
        self.fields.get(field) == Some(&true)
    }

    /// Whether GitLab refused a project's name or path because another project of the
    /// group, or a group in it, holds it (GL-19). It names the project's own fields and
    /// those of what stands behind it, `project_namespace.name` or `route.path`.
    pub(crate) fn path_taken(&self) -> bool {
        self.fields.iter().any(|(field, taken)| {
            let field = field.rsplit('.').next().unwrap_or(field);
            *taken && matches!(field, "name" | "path")
        })
    }

    /// The outcome, a `validation` naming `field`, as the protocol does.
    pub(crate) fn of_field(self, field: &str) -> Outcome {
        match self.outcome {
            Outcome::Validation { field: None } => Outcome::Validation {
                field: Some(field.into()),
            },
            outcome => outcome,
        }
    }

    /// The outcome, a refusal that names no token scope naming the role it takes instead
    /// (GL-42).
    pub(crate) fn needing(self, role: &str) -> Outcome {
        match self.outcome {
            Outcome::Refused { token_scopes, .. } if token_scopes.is_empty() => {
                Outcome::refused(role)
            }
            outcome => outcome,
        }
    }
}

/// The fields named in a text that shows the errors of each as Ruby shows a hash, as a refused
/// milestone's does: `{title: ["…"]}`, or `{:title=>["…"]}` before Ruby 3.4.
fn shown_fields(message: &str) -> BTreeMap<String, bool> {
    let named = message.split('[').filter_map(|before| {
        let key = before
            .strip_suffix(": ")
            .or_else(|| before.strip_suffix("=>"))?;
        let field = key
            .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .next()?;
        (!field.is_empty()).then(|| (field.to_string(), false))
    });
    named.collect()
}

/// The fields named in a list of whole sentences, each opening with its field, as a refused
/// release link's does: `["Name has already been taken"]`.
fn full_messages(messages: &[serde_json::Value]) -> BTreeMap<String, bool> {
    let named = messages.iter().filter_map(|message| {
        let message = message.as_str()?;
        let field = message.split(' ').next()?.to_ascii_lowercase();
        let taken = TAKEN.iter().any(|taken| message.contains(taken));
        (!field.is_empty()).then_some((field, taken))
    });
    named.collect()
}

/// The token scopes a refusal names as lacking, those of the closed list, in its order.
fn lacking_scopes(answer: &Answer) -> Vec<String> {
    let insufficient = answer
        .error
        .as_ref()
        .is_some_and(|error| error == "insufficient_scope");
    let Some(listed) = answer.scope.as_deref().filter(|_| insufficient) else {
        return Vec::new();
    };
    let listed: Vec<&str> = listed.split([' ', ',']).collect();
    TOKEN_SCOPES
        .iter()
        .filter(|scope| listed.contains(scope))
        .map(|scope| scope.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn read(status: StatusCode, body: serde_json::Value) -> Refusal {
        Refusal::read(status, &HeaderMap::new(), body.to_string().as_bytes())
    }

    #[test]
    fn a_status_says_what_a_refusal_means() {
        let cases = [
            (400, Outcome::Validation { field: None }),
            (401, Outcome::NoAccess),
            (403, Outcome::refused("a permission")),
            (404, Outcome::NotFound),
            (409, Outcome::Validation { field: None }),
            (422, Outcome::Validation { field: None }),
            (429, Outcome::RateLimited { retry_after: None }),
            (418, Outcome::from(Unreadable::Status { status: 418 })),
        ];
        for (status, expected) in cases {
            let status = StatusCode::from_u16(status).unwrap();
            let refusal = read(status, json!({}));
            assert_eq!(refusal.outcome, expected, "{status}");
            assert_eq!(refusal.conflict(), status == StatusCode::CONFLICT);
        }
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", "86400".parse().unwrap());
        assert_eq!(
            Refusal::read(StatusCode::TOO_MANY_REQUESTS, &headers, b"").outcome,
            Outcome::RateLimited {
                retry_after: Some(86_400)
            }
        );
    }

    #[test]
    fn a_refusal_names_only_the_scopes_on_gitlabs_list() {
        let refused = read(
            StatusCode::FORBIDDEN,
            json!({
                "error": "insufficient_scope",
                "error_description": "The request requires higher privileges.",
                "scope": "api read_api SENTINEL",
            }),
        );
        assert_eq!(
            refused.outcome,
            Outcome::Refused {
                lacking: "a permission".into(),
                token_scopes: vec!["api".into(), "read_api".into()],
            }
        );
        // A scope is what lacks, then, whatever role the call takes.
        assert_eq!(refused.clone().needing(OWNER), refused.outcome);
        let role = read(StatusCode::FORBIDDEN, json!({ "message": "403 Forbidden" }));
        assert_eq!(role.needing(OWNER), Outcome::refused("the Owner role"));
    }

    #[test]
    fn a_refusal_in_whole_sentences_names_the_field_each_opens_with() {
        let refused = read(
            StatusCode::BAD_REQUEST,
            json!({ "message": [
                "Name has already been taken",
                "Filepath is in an invalid format",
            ] }),
        );
        assert!(refused.taken("name"));
        assert!(refused.names("filepath") && !refused.taken("filepath"));
    }

    #[test]
    fn only_a_projects_own_name_or_path_is_a_taken_path() {
        let taken = |field: &str| {
            read(
                StatusCode::BAD_REQUEST,
                json!({ "message": { field: ["has already been taken"] } }),
            )
        };
        for field in ["name", "path", "project_namespace.name", "route.path"] {
            assert!(taken(field).path_taken(), "{field}");
        }
        assert!(!taken("title").path_taken());
        let reserved = read(
            StatusCode::BAD_REQUEST,
            json!({ "message": { "path": ["is a reserved name"] } }),
        );
        assert!(!reserved.path_taken());
        assert!(reserved.names("path"));
        assert_eq!(
            reserved.of_field("name"),
            Outcome::Validation {
                field: Some("name".into())
            }
        );
    }
}
