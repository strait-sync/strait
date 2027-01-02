// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Comments: read with their issue's delta read, recorded by their source fingerprint, and
//! rendered and written to each replica under their issue's copy, in the order the source
//! created them (GH-18, ENG-17, ENG-22, FJ-24). A comment whose issue has no copy yet waits
//! for it (ENG-80). The copy of one the source no longer has is deleted (ENG-73).

use std::collections::{BTreeMap, BTreeSet};

use strait_sdk::fingerprint;
use strait_sdk::model::{Comment, Issue, ObjectKind, Origin, Snapshot};
use strait_sdk::protocol::{
    EmbeddedIn, IncompleteObject, ObjectPath, Outcome, Read, ReplicaComment, ReplicaObject,
    RepositoryPath, Swept,
};

use super::attachments::{Embedding, Left};
use super::copies::{CopyWrite, Fetched, Rendered, Wrote, degraded_body};
use super::headers::{HeaderOf, Rewrite};
use super::issues::IssuesRead;
use super::removals::{Removal, Withdrawal};
use super::{Connected, Destination, Run, outcome_error, path_of, second};
use crate::render::{self, Resolved};
use crate::store::{
    DeletionStore, ObjectRecord, ObjectStore, RejectionStore, Replica, RepositoryStore, Work,
};
use crate::{ConnectorOperation, Error};

/// The fields of a replica comment, each with the source field it is written from.
const COMMENT_FIELDS: [(&str, &str); 1] = [("body", "body")];

impl Run<'_> {
    /// Records a comment as read, with its issue's number, if its source fingerprint changed
    /// (ENG-17, ST-6).
    pub(super) fn record_comment(
        &mut self,
        comment: &Comment,
        number: u64,
    ) -> Result<String, Error> {
        let fingerprint = source_fingerprint(comment);
        if self.store.fingerprint(&comment.origin)?.as_deref() == Some(fingerprint.as_str()) {
            return Ok(fingerprint);
        }
        let record = ObjectRecord {
            origin: &comment.origin,
            repository: &comment.repository,
            number: Some(number),
            parent: Some(&comment.issue),
            tag: None,
            created_at: Some(comment.created_at),
            fingerprint: &fingerprint,
            actors: vec![(&comment.author, "author")],
        };
        self.store.record_object(&record, self.clock.now())?;
        self.report.comments_read += 1;
        Ok(fingerprint)
    }

    /// Removes the copies of a repository's comments that their source no longer has: deleted
    /// there, or gone with their issue, whatever became of the issue's own copy; native comments
    /// stay (ENG-69, ENG-71, ENG-73). Returns whether each is gone, or set aside, and none once
    /// the replica takes no more writes.
    pub(super) async fn remove_withdrawn_comments(
        &mut self,
        destination: &Destination,
        repository: &Origin,
        replica: &Replica,
    ) -> Result<Option<bool>, Error> {
        let mut done = true;
        let kind = ObjectKind::Comment;
        for withdrawn in self.store.withdrawn(repository, kind, &destination.id)? {
            if self.stopping() {
                return Ok(Some(false));
            }
            let (origin, copy) = (&withdrawn.origin, &withdrawn.copy);
            if self.removal_set_aside(destination, (origin, repository, replica))? {
                continue;
            }
            // While its copy is there to name them by: a forge that keeps them on it would leave
            // them behind (FJ-30).
            let held = self.store.attachments_held(origin, &destination.id)?;
            let within = (repository, replica);
            match self.remove_attachments(destination, within, held).await? {
                Some(Left::Gone) => {}
                Some(Left::Waits) => {
                    done = false;
                    continue;
                }
                Some(Left::SetAside) => continue,
                None => return Ok(None),
            }
            let removal = Removal {
                origin,
                repository,
                replica,
                copy,
                parent: None,
                holder: None,
            };
            match self.remove_withdrawn(destination, removal).await? {
                Withdrawal::Gone => self.report.count_removed(kind),
                Withdrawal::Waits => done = false,
                Withdrawal::Stays => {}
                Withdrawal::ReplicaLost => return Ok(None),
            }
        }
        Ok(Some(done))
    }

    /// Withdraws the comments the state holds on each of `issues`, just listed, that weren't
    /// listed with it: a listing holds every comment of an issue it reads, but for those in
    /// `incomplete`, so that the others are deleted at the source (ENG-73).
    pub(super) fn withdraw_unlisted_comments(
        &mut self,
        issues: &BTreeMap<String, Issue>,
        comments: &BTreeMap<String, Comment>,
        incomplete: &[IncompleteObject],
    ) -> Result<(), Error> {
        let mut listed: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for comment in comments.values() {
            let of = listed.entry(&comment.issue.key).or_default();
            of.insert(&comment.origin.key);
        }
        let unread = incomplete.iter().map(|incomplete| &incomplete.origin);
        let unread: Vec<&str> = unread
            .filter(|origin| origin.kind == ObjectKind::Comment)
            .map(|origin| origin.key.as_str())
            .collect();
        for issue in issues.values() {
            let mut present = listed.remove(issue.origin.key.as_str()).unwrap_or_default();
            present.extend(&unread);
            let withdrawn = self.store.withdraw_comments(&issue.origin, &present)?;
            if withdrawn > 0 {
                tracing::info!(
                    issue = %issue.origin.key,
                    comments = withdrawn,
                    "comments were deleted at the source: their copies are removed"
                );
            }
        }
        Ok(())
    }

    /// Brings a replica's comments on one destination up to date: each comment whose copy is
    /// missing or behind, by its issue's number then in the order the source created them,
    /// rendered and written under its issue's copy, its copy recorded from the write's
    /// re-read (ENG-22, FJ-24, FJ-35). Only once the replica exists.
    ///
    /// Copies keep the source's order: when this pass's listing left an object of the
    /// repository unrecorded, nothing is created; and a comment that can't be read or
    /// created yet stops the creates after it on its issue; one the destination refuses is
    /// set aside, and they go on. A comment whose issue has no copy, or a stub in its place,
    /// waits for it (ENG-80). Updates go on either way.
    ///
    /// The copies of the comments the source no longer has are removed first (ENG-73).
    ///
    /// Returns whether every comment's copy is up to date, or set aside, itself or its
    /// issue: provisioning completes only then (GIT-28).
    pub(super) async fn drain_comments(
        &mut self,
        source: &Connected,
        destination: &Destination,
        swept: &Swept,
        read: &IssuesRead,
        work: Work,
    ) -> Result<bool, Error> {
        let repository = &swept.repository.origin;
        let Some(replica) = self
            .store
            .replica(repository, &destination.id)?
            .filter(|replica| replica.authority.writes())
        else {
            return Ok(false);
        };
        let creating = !read.held.contains(&repository.key);
        let mut complete = creating;
        if work == Work::Changes {
            let removing = self.remove_withdrawn_comments(destination, repository, &replica);
            match removing.await? {
                Some(removed) => complete &= removed,
                None => return Ok(false),
            }
        }
        let due = self.due(
            destination,
            repository,
            &replica,
            (ObjectKind::Comment, work),
        )?;
        let mask = comment_mask(&read.comment_readable);
        // The issues whose comment creates stopped, so that copies keep the source's order.
        let mut stopped: BTreeSet<String> = BTreeSet::new();
        // Whether a comment with a copy was found gone.
        let mut withdrawn = false;
        // Each issue's copy, looked up once.
        let mut issue_copies = BTreeMap::new();
        for queued in due.queued {
            // Stopping: what is left stays queued in the state.
            if self.stopping() {
                complete = false;
                break;
            }
            let copy = queued.copy.as_ref();
            let (Some(issue_key), Some(number)) = (queued.parent.clone(), queued.number) else {
                return Err(outcome_error(
                    ConnectorOperation::List,
                    Outcome::ProtocolError {
                        detail: "a comment recorded without its issue".into(),
                    },
                ));
            };
            if copy.is_none() && (!creating || stopped.contains(&issue_key)) {
                continue;
            }
            let issue = Origin {
                instance: queued.origin.instance.clone(),
                kind: ObjectKind::Issue,
                key: issue_key.clone(),
            };
            if !issue_copies.contains_key(&issue_key) {
                let found = self.store.copy(&issue, &destination.id)?;
                let rejected = self.store.rejection(&issue, &destination.id)?.is_some();
                issue_copies.insert(issue_key.clone(), (found, rejected));
            }
            let (issue_copy, rejected) = &issue_copies[&issue_key];
            let Some(issue_copy) = issue_copy.clone().filter(|copy| !copy.rejection_stub) else {
                // Its issue has no copy yet, or a stub in its place: it waits. Behind a
                // rejected issue it isn't pending work, and isn't rejected itself (ENG-80).
                complete &= rejected;
                continue;
            };
            let path = path_of(&swept.repository);
            let of = HeaderOf {
                source,
                repository,
                path: &path,
                replica: &replica,
                queued: &queued,
            };
            let already_read = match self.rewrite_header(destination, of).await? {
                Rewrite::Done(up_to_date) => {
                    complete &= up_to_date;
                    continue;
                }
                Rewrite::Stopped => return Ok(false),
                Rewrite::Whole(read) => read,
            };
            let fetched = match read.comments.get(&queued.origin.key) {
                Some(comment) => Fetched::Found(comment.clone()),
                None => {
                    let comment = (&queued.origin, queued.number);
                    let reading = self.read_comment(source, swept, comment, &issue);
                    read.comments_reread
                        .take(&destination.id.destination, &queued.origin.key, reading)
                        .await?
                }
            };
            let comment = match fetched {
                Fetched::Found(comment) => comment,
                Fetched::Gone => {
                    // Gone before any copy, there is nothing to write or remove, and the
                    // creates after it go on (ENG-92). A copy goes once the others are written.
                    self.store.withdraw(&queued.origin)?;
                    withdrawn |= copy.is_some();
                    continue;
                }
                Fetched::Unread => {
                    if copy.is_none() {
                        stopped.insert(issue_key);
                    }
                    complete = false;
                    continue;
                }
            };
            let source_fingerprint = self.record_comment(&comment, number)?;
            let texts = render::comment_parse_texts(&comment);
            let object = EmbeddedIn {
                origin: comment.origin.clone(),
                number,
            };
            let embedding = Embedding {
                source,
                destination,
                repository,
                path: &path,
                replica: &replica,
                object: &object,
                copy,
            };
            let Some(attached) = self.attach(embedding, texts).await? else {
                return Ok(false);
            };
            let (copy, mut resolver) = (attached.copy, attached.resolver);
            let resolved = resolver.texts(attached.parsed).await?;
            let mut uses = resolver.uses;
            uses.actors = vec![(&comment.author).into()];
            let render = async |run: &Run<'_>, command_ran| {
                let read = (&comment, number, &*resolved);
                run.render_comment(source, destination, &path, read, command_ran)
                    .await
            };
            let rendered = render(self, false).await?;
            let wrote = self
                .write_copy(
                    destination,
                    CopyWrite {
                        origin: &comment.origin,
                        repository,
                        replica: &replica,
                        number: None,
                        copy: copy.as_ref(),
                        parent: Some(&issue_copy.key),
                        rendered: &rendered.object,
                        object: ReplicaObject::Comment,
                        mask: &mask,
                        source_fingerprint: &source_fingerprint,
                        degraded: rendered.degraded,
                        render_restore: Some(&async |run: &Run<'_>| render(run, true).await),
                        uses,
                        stands_in: false,
                        file: None,
                        read: already_read,
                        header_alone: false,
                        to_close: false,
                    },
                )
                .await?;
            match wrote {
                Wrote::Unchanged => {}
                Wrote::Written { created } => {
                    self.report.count_written(ObjectKind::Comment, created)
                }
                Wrote::Unfinished { created, rejected } => {
                    self.report.count_written(ObjectKind::Comment, created);
                    complete &= rejected;
                }
                // Set aside, and the comments after it go on (ENG-78).
                Wrote::Rejected { .. } => {}
                Wrote::Failed => {
                    if copy.is_none() {
                        stopped.insert(issue_key);
                    }
                    complete = false;
                }
                Wrote::Halted { created } => {
                    self.report.count_written(ObjectKind::Comment, created);
                    return Ok(false);
                }
                Wrote::ReplicaLost => return Ok(false),
            }
        }
        if withdrawn {
            let removing = self.remove_withdrawn_comments(destination, repository, &replica);
            complete &= removing.await?.unwrap_or(false);
        }
        Ok(complete)
    }

    /// Reads one queued comment that this pass's listing didn't cover, on the issue the state
    /// records it on. One the source can't read whole keeps its copy where it was.
    pub(super) async fn read_comment(
        &mut self,
        source: &Connected,
        swept: &Swept,
        (comment, number): (&Origin, Option<u64>),
        issue: &Origin,
    ) -> Result<Fetched<Comment>, Error> {
        let read = source
            .connector
            .read(Read {
                comments: None,
                origin: comment.clone(),
                repository: Some(swept.repository.origin.clone()),
                path: path_of(&swept.repository),
                number,
                parent: Some(issue.clone()),
            })
            .await;
        match self.settle(source, read)?.map(|read| read.snapshot) {
            Ok(Snapshot::Comment(found)) => Ok(Fetched::Found(found)),
            Ok(_) => Err(outcome_error(
                ConnectorOperation::Read,
                Outcome::ProtocolError {
                    detail: "a comment's read answered another kind".into(),
                },
            )),
            Err(Outcome::NotFound) => {
                tracing::info!(
                    comment = %comment.key,
                    "the source no longer has the comment"
                );
                Ok(Fetched::Gone)
            }
            Err(outcome @ Outcome::Incomplete { .. }) => {
                tracing::warn!(
                    comment = %comment.key,
                    "the comment wasn't read, and its copy stays where it was: {outcome}"
                );
                Ok(Fetched::Unread)
            }
            Err(outcome) => Err(outcome_error(ConnectorOperation::Read, outcome)),
        }
    }

    /// A comment's copy as the destination gets it, from its resolved text: one `compose` on
    /// the destination (ENG-42). `command_ran` renders its restore, once the
    /// destination ran a command in it (ENG-57). Its rendering degrades the body for a
    /// `compose` fallback, `minimized` for a collapse that holds the text fenced (ENG-46).
    async fn render_comment(
        &self,
        source: &Connected,
        destination: &Destination,
        path: &RepositoryPath,
        (comment, number, resolved): (&Comment, u64, &[Resolved]),
        command_ran: bool,
    ) -> Result<Rendered<ReplicaComment>, Error> {
        let (forge, url) = source
            .page_of(&ObjectPath::Comment {
                repository: path.clone(),
                number,
                key: comment.origin.key.clone(),
            })
            .await?;
        let (body, fenced) = render::comment(
            comment,
            &render::Source {
                forge: &forge,
                url: &url,
            },
            resolved,
        );
        let [body] = self.compose(destination, [body], command_ran).await?;
        let mut degraded = degraded_body(&body);
        if fenced {
            degraded.push("minimized".to_string());
        }
        Ok(Rendered {
            object: ReplicaComment {
                body: body.text,
                created_at: Some(second(comment.created_at)),
            },
            degraded,
        })
    }
}

/// A comment's source fingerprint: its canonical snapshot with times truncated to seconds
/// (ENG-17, ST-6).
fn source_fingerprint(comment: &Comment) -> String {
    let mut comment = comment.clone();
    comment.created_at = second(comment.created_at);
    comment.updated_at = second(comment.updated_at);
    fingerprint::of(&Snapshot::Comment(comment))
}

/// A comment copy's field mask (ENG-26): each field the engine writes whose source field the
/// source connector declares readable.
fn comment_mask(readable: &BTreeSet<String>) -> Vec<String> {
    COMMENT_FIELDS
        .iter()
        .filter(|(_, source)| readable.contains(*source))
        .map(|(field, _)| field.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_comment_body_the_source_doesnt_read_is_never_in_the_mask() {
        let readable = |fields: &[&str]| fields.iter().map(|f| f.to_string()).collect();
        assert_eq!(comment_mask(&readable(&["body", "author"])), ["body"]);
        assert!(comment_mask(&readable(&["author"])).is_empty());
    }
}
