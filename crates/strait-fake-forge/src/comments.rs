// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Comments: read from the fake forge as a source, each issue's in one call with its
//! issue's listing, and written to it as a destination under their issue's copy, by the
//! token's account.

use http::Method;
use strait_sdk::emoji;
use strait_sdk::field_mask::{FieldMask, SET_AT_CREATE};
use strait_sdk::model::{Comment, Dialect, Markdown, ObjectKind, Origin, Reaction, Snapshot};
use strait_sdk::protocol::{
    CopyKey, IncompleteObject, Outcome, Read, ReplicaComment, ReplicaKey, RepositoryPath, Written,
};
use url::Url;

use crate::issues::{failed_escapes, unfinished, updated};
use crate::releases::deleted;
use crate::{FakeForge, answered, api, pins};

impl FakeForge {
    /// Every comment on one issue, oldest first, and those the forge served in part. Comments
    /// that couldn't be listed make their issue `incomplete`, unless the whole read is to be
    /// tried again.
    pub(crate) async fn issue_comments(
        &self,
        repository: &Origin,
        path: &RepositoryPath,
        issue: &Origin,
        number: u64,
    ) -> Result<(Vec<Comment>, Vec<IncompleteObject>), Outcome> {
        let listed = self.get(self.issue_comments_url(path, number)).await;
        let comments: Vec<api::Comment> = listed.map_err(|outcome| match outcome {
            Outcome::RateLimited { .. } | Outcome::Unavailable => outcome,
            outcome => Outcome::Incomplete {
                reason: outcome.to_string(),
                fields: vec!["comments".into()],
            },
        })?;
        let (mut whole, mut incomplete) = (Vec::new(), Vec::new());
        for comment in comments {
            match self.comment(repository, issue, comment) {
                Ok(comment) => whole.push(comment),
                Err(unread) => incomplete.push(unread),
            }
        }
        Ok((whole, incomplete))
    }

    /// One comment, by its id, on the issue the engine records it on; on another issue it
    /// is `not_found`.
    pub(crate) async fn read_comment(&self, arguments: Read) -> Result<Snapshot, Outcome> {
        let (Some(repository), Some(number), Some(issue)) =
            (&arguments.repository, arguments.number, &arguments.parent)
        else {
            return Err(Outcome::refused("a read of a comment without its issue"));
        };
        let comment: api::Comment = self
            .get(self.comment_url(&arguments.path, &arguments.origin.key))
            .await?;
        if comment.id.to_string() != arguments.origin.key || comment.issue != number {
            return Err(Outcome::NotFound);
        }
        match self.comment(repository, issue, comment) {
            Ok(comment) => Ok(Snapshot::Comment(comment)),
            Err(incomplete) => Err(Outcome::Incomplete {
                reason: incomplete.reason,
                fields: incomplete.fields,
            }),
        }
    }

    /// Creates a comment on its issue's copy, by the token's account, then re-reads it for
    /// the result. Once the forge took the create, a re-read that fails leaves the item
    /// unfinished, the copy named, so that it is never created again.
    pub(crate) async fn create_comment(
        &self,
        replica: ReplicaKey,
        parent: Option<CopyKey>,
        comment: ReplicaComment,
        mask: FieldMask<'_>,
    ) -> Result<Written, Outcome> {
        let Some(number) = parent.and_then(|parent| parent.number) else {
            return Err(Outcome::ProtocolError {
                detail: "a comment create names no issue copy".into(),
            });
        };
        let create = api::CreateComment {
            body: if mask.has("body") {
                comment.body.clone()
            } else {
                String::new()
            },
            created_at: comment.created_at.filter(|_| mask.has("created_at")),
        };
        let url = self.issue_comments_url(&replica.path, number);
        let refused = &pins::TEXT_REFUSED;
        let answer = self.exchange_pinned(Method::POST, url, Some(&create), refused);
        let answer = answer.await?;
        if refused.contains(&answer.status()) {
            return Err(crate::releases::refused("body"));
        }
        let created: api::Comment = answered(&answer)?;
        let id = created.id.to_string();
        Ok(self
            .reread_comment(replica.clone(), &id, &comment, mask)
            .await
            .unwrap_or_else(|outcome| {
                let copy = CopyKey {
                    key: id,
                    number: None,
                };
                let answered = ReplicaComment {
                    created_at: Some(created.created_at),
                    ..comment.clone()
                };
                Written {
                    dropped: mask.differing(&comment, &answered),
                    failed_escapes: failed_escapes(created.ran_command, mask),
                    ..unfinished(replica, copy, outcome)
                }
            }))
    }

    /// Updates a comment by its copy's key, the body if the mask holds it, then re-reads it
    /// for the result.
    pub(crate) async fn update_comment(
        &self,
        replica: ReplicaKey,
        copy: Option<CopyKey>,
        comment: ReplicaComment,
        mask: FieldMask<'_>,
    ) -> Result<Written, Outcome> {
        let Some(copy) = copy else {
            return Err(Outcome::ProtocolError {
                detail: "a comment update names no copy".into(),
            });
        };
        let mut ran = Vec::new();
        if mask.has("body") {
            let edit = api::EditComment {
                body: comment.body.clone(),
            };
            let url = self.comment_url(&replica.path, &copy.key);
            let edited: api::Comment = self.call(Method::PATCH, url, Some(&edit)).await?;
            ran = failed_escapes(edited.ran_command, mask);
        }
        let reread = self.reread_comment(replica.clone(), &copy.key, &comment, mask);
        updated(reread.await, replica, copy, ran)
    }

    /// Deletes a comment by its copy's key; one already gone is `not_found`.
    pub(crate) async fn delete_comment(
        &self,
        replica: ReplicaKey,
        copy: Option<CopyKey>,
    ) -> Result<Written, Outcome> {
        let Some(copy) = copy else {
            return Err(Outcome::ProtocolError {
                detail: "a comment deletion names no copy".into(),
            });
        };
        let url = self.comment_url(&replica.path, &copy.key);
        self.send(Method::DELETE, url, None::<&()>).await?;
        Ok(deleted(replica))
    }

    /// A written comment's result, from a re-read: its key, the fingerprint of the fields
    /// in the mask as the forge stored them, and each of those it didn't store as sent.
    async fn reread_comment(
        &self,
        replica: ReplicaKey,
        id: &str,
        sent: &ReplicaComment,
        mask: FieldMask<'_>,
    ) -> Result<Written, Outcome> {
        let stored: api::Comment = self.get(self.comment_url(&replica.path, id)).await?;
        let failed_escapes = failed_escapes(stored.ran_command, mask);
        let written = stored_comment(stored);
        let (dropped, degraded) = mask
            .differing(sent, &written)
            .into_iter()
            .filter(|field| !failed_escapes.contains(field))
            .partition(|field| SET_AT_CREATE.contains(&field.as_str()));
        Ok(Written {
            dropped,
            unfinished: None,
            key: replica,
            degraded,
            copy: Some(CopyKey {
                key: id.to_string(),
                number: None,
            }),
            url: None,
            fingerprint: Some(mask.fingerprint(&written)),
            failed_escapes,
        })
    }

    /// A comment's copy as the forge stores it, by its id: the re-read after a write, and
    /// the read before one.
    pub(crate) async fn read_comment_copy(
        &self,
        replica: &ReplicaKey,
        id: &str,
    ) -> Result<ReplicaComment, Outcome> {
        let stored: api::Comment = self.get(self.comment_url(&replica.path, id)).await?;
        Ok(stored_comment(stored))
    }

    /// `/api/repositories/{owner}/{name}/issues/{number}/comments`.
    fn issue_comments_url(&self, repository: &RepositoryPath, number: u64) -> Url {
        self.api([
            "repositories",
            &repository.owner,
            &repository.name,
            "issues",
            &number.to_string(),
            "comments",
        ])
    }

    /// `/api/repositories/{owner}/{name}/comments/{id}`.
    fn comment_url(&self, repository: &RepositoryPath, id: &str) -> Url {
        self.api([
            "repositories",
            &repository.owner,
            &repository.name,
            "comments",
            id,
        ])
    }

    /// A forge comment as a canonical one, its origin on this instance, or what keeps it
    /// from being one: a comment whose author the forge didn't say is incomplete.
    fn comment(
        &self,
        repository: &Origin,
        issue: &Origin,
        comment: api::Comment,
    ) -> Result<Comment, IncompleteObject> {
        let instance = self.instance.clone();
        let origin = Origin {
            instance: instance.clone(),
            kind: ObjectKind::Comment,
            key: comment.id.to_string(),
        };
        let Some(author) = comment.author else {
            return Err(IncompleteObject {
                origin,
                fields: vec!["author".into()],
                reason: "the forge served the comment without its author".into(),
            });
        };
        Ok(Comment {
            origin,
            repository: repository.clone(),
            issue: issue.clone(),
            body: comment
                .body
                .filter(|text| !text.is_empty())
                .map(|text| Markdown {
                    dialect: Dialect::Gfm,
                    text,
                }),
            author: self.actor(author),
            created_at: comment.created_at,
            updated_at: comment.updated_at,
            minimized: comment.minimized,
            reactions: reactions(comment.reactions),
        })
    }
}

/// A comment as the forge stores it, as a written fingerprint and a read before write take it.
fn stored_comment(stored: api::Comment) -> ReplicaComment {
    ReplicaComment {
        body: stored.body.unwrap_or_default(),
        created_at: Some(stored.created_at),
    }
}

/// The forge's reactions as counts per emoji key, those with none left out.
pub(crate) fn reactions(reactions: Vec<api::Reaction>) -> Vec<Reaction> {
    reactions
        .into_iter()
        .filter_map(|reaction| {
            Some(Reaction {
                emoji: emoji::key(&reaction.emoji),
                count: reaction.count.try_into().ok()?,
            })
        })
        .collect()
}
