// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reading comments (GH-18, GH-31, GH-32).
//!
//! A changed issue's comments are read in one paginated call,
//! `GET /repos/{o}/{r}/issues/{n}/comments`, in the order GitHub created them; an issue
//! with none takes no call. A minimized comment carries its reason in either of GitHub's
//! spellings, mapped to the model's; one the model doesn't know is kept as it arrives.

use jiff::Timestamp;
use serde::Deserialize;
use strait_sdk::model::{Comment, Dialect, Markdown, ObjectKind, Origin, Snapshot};
use strait_sdk::protocol::{IncompleteObject, Outcome, Read, RepositoryPath};
use strait_sdk::request::{url_with_segments, with_query};

use crate::actor::RestUser;
use crate::client::Client;
use crate::endpoints::Endpoints;
use crate::missing;
use crate::reactions::RestReactions;
use crate::rest;

/// Comments per page, GitHub's most.
const PER_PAGE: &str = "100";

/// The issue whose comments are read: its origin, and its number on the source.
pub(crate) struct OfIssue<'a> {
    pub(crate) repository: &'a Origin,
    pub(crate) path: &'a RepositoryPath,
    pub(crate) issue: &'a Origin,
    pub(crate) number: u64,
}

/// Every comment of one issue, in the order GitHub created them, and those with fields that
/// keep them from being read whole.
/// A listing that isn't whole is `incomplete`, naming `comments`, never a shorter list
/// (GH-36): so is one answered `404`, which says nothing of the issue, just read. An answer
/// the whole read fails on stays what it is.
pub(crate) async fn of_issue(
    client: &Client,
    endpoints: &Endpoints,
    instance: &str,
    of: OfIssue<'_>,
) -> Result<(Vec<Comment>, Vec<IncompleteObject>), Outcome> {
    let mut url = url_with_segments(
        &endpoints.api,
        [
            "repos",
            of.path.owner.as_str(),
            &of.path.name,
            "issues",
            &of.number.to_string(),
            "comments",
        ],
    );
    url = with_query(url, "per_page", PER_PAGE);
    let listing: rest::Listing<RestComment> = rest::all_pages(client, url.as_str(), "comments")
        .await
        .map_err(|outcome| match outcome {
            Outcome::RateLimited { .. }
            | Outcome::Unavailable
            | Outcome::UnreadableResponse { .. } => outcome,
            outcome => Outcome::Incomplete {
                reason: outcome.to_string(),
                fields: vec!["comments".into()],
            },
        })?;
    let (mut comments, mut incomplete) = (Vec::new(), Vec::new());
    for item in listing.items {
        match item.into_comment(client, instance, of.repository, of.issue) {
            Ok(comment) => comments.push(comment),
            Err(unread) => incomplete.push(unread),
        }
    }
    Ok((comments, incomplete))
}

/// One comment, by its key, on the issue the sync state records it on. A comment that
/// answers on another issue is `not_found`: transfers are confirmed apart (GH-22). So is one
/// that answers nowhere, once its repository reads (ENG-73).
pub(crate) async fn read(
    client: &Client,
    endpoints: &Endpoints,
    instance: &str,
    arguments: Read,
) -> Result<Snapshot, Outcome> {
    let (Some(repository), Some(number), Some(issue)) = (
        arguments.repository.as_ref(),
        arguments.number,
        arguments.parent.as_ref(),
    ) else {
        return Err(Outcome::refused("a read of a comment without its issue"));
    };
    let url = url_with_segments(
        &endpoints.api,
        [
            "repos",
            arguments.path.owner.as_str(),
            &arguments.path.name,
            "issues",
            "comments",
            &arguments.origin.key,
        ],
    );
    let answer = match rest::get(client, url.as_str()).await {
        // Deleted, or its repository no longer reads: only the first is a deletion.
        Err(Outcome::NotFound) => {
            return Err(missing::gone(client, endpoints, repository, &arguments.path).await);
        }
        answer => answer?,
    };
    let item: RestComment = rest::decode(&answer.body)?;
    let on_issue = item
        .issue_url
        .rsplit_once('/')
        .is_some_and(|(_, tail)| tail == number.to_string());
    if item.id.to_string() != arguments.origin.key || !on_issue {
        return Err(Outcome::NotFound);
    }
    match item.into_comment(client, instance, repository, issue) {
        Ok(comment) => Ok(Snapshot::Comment(comment)),
        Err(incomplete) => Err(Outcome::Incomplete {
            reason: incomplete.reason,
            fields: incomplete.fields,
        }),
    }
}

/// A comment's origin: its `id` (GH-28).
pub(crate) fn origin(instance: &str, id: u64) -> Origin {
    Origin {
        instance: instance.to_string(),
        kind: ObjectKind::Comment,
        key: id.to_string(),
    }
}

/// A minimized comment's reason in the model's words (GH-31): REST's kebab case and
/// GraphQL's enum both map to the model's snake case. A reason the model doesn't know is
/// kept as it arrives, since the enum is open (ADR 0012); one GitHub doesn't give is empty.
pub(crate) fn minimized_reason(reason: Option<&str>) -> String {
    let Some(reason) = reason else {
        return String::new();
    };
    let known = match reason {
        "spam" | "SPAM" => "spam",
        "abuse" | "ABUSE" => "abuse",
        "off-topic" | "OFF_TOPIC" => "off_topic",
        "outdated" | "OUTDATED" => "outdated",
        "resolved" | "RESOLVED" => "resolved",
        "duplicate" | "DUPLICATE" => "duplicate",
        "low-quality" | "LOW_QUALITY" => "low_quality",
        unknown => return unknown.to_string(),
    };
    known.to_string()
}

/// A comment as GitHub's REST API answers it, with only the fields the model reads.
#[derive(Debug, Clone, Deserialize)]
struct RestComment {
    id: u64,
    body: Option<String>,
    user: Option<RestUser>,
    created_at: Timestamp,
    updated_at: Timestamp,
    issue_url: String,
    #[serde(default)]
    reactions: Option<RestReactions>,
    /// `null` when the comment isn't minimized.
    #[serde(default)]
    minimized: Option<RestMinimized>,
}

#[derive(Debug, Clone, Deserialize)]
struct RestMinimized {
    reason: Option<String>,
}

impl RestComment {
    /// The comment's snapshot, or the fields that keep it from being one (GH-36).
    fn into_comment(
        self,
        client: &Client,
        instance: &str,
        repository: &Origin,
        issue: &Origin,
    ) -> Result<Comment, IncompleteObject> {
        let author = self
            .user
            .as_ref()
            .and_then(|user| user.actor(client, instance).ok());
        // A missing rollup is never read as no reactions (GH-36).
        let reactions = self.reactions.as_ref().map(RestReactions::counts);
        let (author, reactions) = match (author, reactions) {
            (Some(author), Some(reactions)) => (author, reactions),
            (author, reactions) => {
                let fields = [
                    ("author", author.is_none()),
                    ("reactions", reactions.is_none()),
                ]
                .into_iter()
                .filter(|(_, unread)| *unread)
                .map(|(field, _)| field.to_string())
                .collect();
                return Err(IncompleteObject {
                    origin: origin(instance, self.id),
                    fields,
                    reason: "GitHub answered values the model can't read".into(),
                });
            }
        };
        Ok(Comment {
            origin: origin(instance, self.id),
            repository: repository.clone(),
            issue: issue.clone(),
            body: self
                .body
                .filter(|text| !text.is_empty())
                .map(|text| Markdown {
                    dialect: Dialect::Gfm,
                    text,
                }),
            author,
            created_at: self.created_at,
            updated_at: self.updated_at,
            minimized: self
                .minimized
                .map(|minimized| minimized_reason(minimized.reason.as_deref())),
            reactions,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_of_githubs_spellings_map_to_the_models_reasons() {
        for (kebab, enumerated, model) in [
            ("spam", "SPAM", "spam"),
            ("abuse", "ABUSE", "abuse"),
            ("off-topic", "OFF_TOPIC", "off_topic"),
            ("outdated", "OUTDATED", "outdated"),
            ("resolved", "RESOLVED", "resolved"),
            ("duplicate", "DUPLICATE", "duplicate"),
            ("low-quality", "LOW_QUALITY", "low_quality"),
        ] {
            assert_eq!(minimized_reason(Some(kebab)), model);
            assert_eq!(minimized_reason(Some(enumerated)), model);
        }
    }

    #[test]
    fn an_unknown_reason_is_kept_as_it_arrives_and_none_is_empty() {
        assert_eq!(minimized_reason(Some("sock-puppetry")), "sock-puppetry");
        assert_eq!(minimized_reason(None), "");
    }
}
