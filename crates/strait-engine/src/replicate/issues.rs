// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Issues: read from a source by delta, recorded by their source fingerprint, and rendered
//! and written to each replica in source-number order (ENG-17, ENG-22, FJ-20), locked as
//! the destination's protection says, each write setting the fields of its mask alone
//! (ENG-26, ENG-68).

use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use strait_sdk::fingerprint;
use strait_sdk::model::{Issue, LockReason, ObjectKind, Snapshot};
use strait_sdk::protocol::{
    Action, Compose, CopyKey, Cursor, CursorNow, List, ObjectPath, Outcome, Parse, Read,
    ReplicaIssue, ReplicaObject, Swept, WriteItem,
};

use super::{Connected, Destination, Run, outcome_error, path_of, write_one};
use crate::render::{self, RENDERING_VERSION};
use crate::store::{CopyRecord, ObjectRecord, ObjectStore, Queued, Replica, RepositoryStore};
use crate::sync_log::CopyOf;
use crate::{ConnectorOperation, Error};

/// The reason a lock gives under the lock protection (FJ-22, ADR 0014).
pub(crate) const LOCK_SIGNPOST: &str = "Replica: comment on the source";

/// The fields of a replica issue, each with the source field it is written from.
const ISSUE_FIELDS: [(&str, &str); 4] = [
    ("title", "title"),
    ("body", "body"),
    ("state", "state"),
    ("locked", "locked"),
];

/// The issues a pass read from its source, by key, and the repositories with an issue that
/// may be missing from the state: their creates wait, so that copies keep the source's
/// order (FJ-20). With them, the issue fields the source's probe declared readable.
pub(super) struct IssuesRead {
    issues: BTreeMap<String, Issue>,
    held: BTreeSet<String>,
    readable: BTreeSet<String>,
}

impl IssuesRead {
    /// Nothing read yet, from a source that reads `readable` of each issue.
    pub(super) fn new(readable: BTreeSet<String>) -> Self {
        IssuesRead {
            issues: BTreeMap::new(),
            held: BTreeSet::new(),
            readable,
        }
    }
}

impl Run<'_> {
    /// Reads one repository's changed issues into `read`. Returns whether every one was
    /// recorded: the detection cursor advances only then (ENG-19).
    pub(super) async fn read_issues(
        &mut self,
        source: &Connected,
        swept: &Swept,
        read: &mut IssuesRead,
    ) -> bool {
        let repository = &swept.repository.origin.key;
        match self.list_issues(source, swept).await {
            Ok((issues, complete)) => {
                if !complete {
                    read.held.insert(repository.clone());
                }
                read.issues.extend(issues);
                complete
            }
            Err(error) => {
                tracing::warn!(
                    repository = %repository,
                    "the repository's issues weren't read: {error}"
                );
                self.report.failures += 1;
                read.held.insert(repository.clone());
                false
            }
        }
    }

    /// Reads a repository's issues changed since its cursor, and records each one whose
    /// source fingerprint changed; an unchanged one writes nothing (ENG-17). Returns them by
    /// key, and whether the listing was complete: the repository's cursor advances only
    /// then, once every issue it covers is recorded, and an issue the source couldn't read
    /// whole keeps its copy and the cursor where they were (GH-36, ENG-18, ENG-19).
    ///
    /// A first read, with no cursor yet, is the provisioning read: a cursor at the present
    /// is taken before it, and kept in place of the listing's, so that what changes while
    /// the replica is provisioned is read afterwards (GIT-28, GH-27).
    async fn list_issues(
        &mut self,
        source: &Connected,
        swept: &Swept,
    ) -> Result<(BTreeMap<String, Issue>, bool), Error> {
        let repository = &swept.repository.origin;
        let cursor = self
            .store
            .cursor(&source.instance, &repository.key, ObjectKind::Issue)?;
        let taken = match cursor {
            Some(_) => None,
            None => self.cursor_now(source, swept).await?,
        };
        let listed = source
            .connector
            .list(List {
                kind: ObjectKind::Issue,
                repository: repository.clone(),
                path: path_of(&swept.repository),
                cursor,
            })
            .await;
        let listed = self
            .settle(source, listed)?
            .map_err(|outcome| outcome_error(ConnectorOperation::List, outcome))?;
        let mut issues = BTreeMap::new();
        for Snapshot::Issue(issue) in listed.snapshots {
            if issue.repository != *repository {
                return Err(outcome_error(
                    ConnectorOperation::List,
                    Outcome::ProtocolError {
                        detail: "an issue listed under another repository".into(),
                    },
                ));
            }
            self.record_issue(&issue)?;
            issues.insert(issue.origin.key.clone(), issue);
        }
        for incomplete in &listed.incomplete {
            tracing::warn!(
                issue = %incomplete.origin.key,
                fields = %incomplete.fields.join(", "),
                "an issue the source couldn't read whole isn't synced: {}",
                incomplete.reason
            );
        }
        let complete = listed.incomplete.is_empty();
        if complete {
            self.store.set_cursor(
                &source.instance,
                &repository.key,
                ObjectKind::Issue,
                taken.as_ref().unwrap_or(&listed.cursor),
            )?;
        }
        Ok((issues, complete))
    }

    /// A cursor of a repository's issues at the present, by the source's clock (GH-27); none
    /// from a source that takes none, whose listing's own cursor is kept.
    async fn cursor_now(
        &mut self,
        source: &Connected,
        swept: &Swept,
    ) -> Result<Option<Cursor>, Error> {
        let taken = source
            .connector
            .cursor_now(CursorNow {
                kind: ObjectKind::Issue,
                repository: swept.repository.origin.clone(),
                path: path_of(&swept.repository),
            })
            .await;
        match self.settle(source, taken)? {
            Ok(cursor) => Ok(Some(cursor)),
            Err(Outcome::Refused { .. }) => Ok(None),
            Err(outcome) => Err(outcome_error(ConnectorOperation::CursorNow, outcome)),
        }
    }

    /// Records an issue as read, if its source fingerprint changed (ENG-17, ST-6).
    fn record_issue(&mut self, issue: &Issue) -> Result<String, Error> {
        let fingerprint = source_fingerprint(issue);
        if self.store.fingerprint(&issue.origin)?.as_deref() == Some(fingerprint.as_str()) {
            return Ok(fingerprint);
        }
        let mut actors = vec![(&issue.author, "author")];
        actors.extend(issue.assignees.iter().map(|actor| (actor, "assignee")));
        actors.extend(issue.closed_by.iter().map(|actor| (actor, "closed_by")));
        let record = ObjectRecord {
            origin: &issue.origin,
            repository: &issue.repository,
            number: issue.number,
            fingerprint: &fingerprint,
            actors,
        };
        self.store.record_object(&record, self.clock.now())?;
        self.report.issues_read += 1;
        Ok(fingerprint)
    }

    /// Brings a replica's issues on one destination up to date: each issue whose copy is
    /// missing or behind, in source-number order, rendered and written, its copy recorded
    /// from the write's re-read (ENG-22, FJ-20, FJ-35). Only once the replica exists.
    ///
    /// Copies keep the source's order (FJ-20): when this pass's listing left an issue of the
    /// repository unrecorded, nothing is created; and an issue that can't be read or
    /// created stops the creates after it. Updates go on either way.
    ///
    /// Returns whether every issue's copy is up to date: provisioning completes only then
    /// (GIT-28).
    pub(super) async fn drain_issues(
        &mut self,
        source: &Connected,
        destination: &Destination,
        swept: &Swept,
        read: &IssuesRead,
    ) -> Result<bool, Error> {
        let repository = &swept.repository.origin;
        let Some(replica) = self.store.replica(repository, &destination.id)? else {
            return Ok(false);
        };
        let queue = self.store.queue(
            repository,
            ObjectKind::Issue,
            &destination.id,
            RENDERING_VERSION,
        )?;
        let mask = issue_mask(&read.readable, destination.protections.lock_issues);
        let mut creating = !read.held.contains(&repository.key);
        let mut complete = creating;
        for queued in queue {
            let copy = queued.copy.as_ref();
            if copy.is_none() && !creating {
                continue;
            }
            let issue = match read.issues.get(&queued.origin.key) {
                Some(issue) => issue.clone(),
                None => match self.read_issue(source, swept, &queued).await? {
                    Some(issue) => issue,
                    None => {
                        creating &= copy.is_some();
                        complete = false;
                        continue;
                    }
                },
            };
            let source_fingerprint = self.record_issue(&issue)?;
            let (object, fallbacks) = self.render_issue(source, destination, swept, &issue)?;
            let expected = fingerprint::of_fields(&object, &mask);
            if let Some(copy) = copy
                && copy.written_fingerprint.as_deref() == Some(expected.as_str())
            {
                // The rendering is what Strait last wrote, and nothing else wrote since as far
                // as the state knows: no write. Read before write is #23 (ENG-29).
                self.store.record_copy(
                    &issue.origin,
                    &destination.id,
                    &issue_copy(
                        destination,
                        &replica,
                        &copy.key,
                        Some(&expected),
                        &mask,
                        &source_fingerprint,
                    ),
                )?;
                continue;
            }
            let item = WriteItem {
                action: if copy.is_some() {
                    Action::Update
                } else {
                    Action::Create
                },
                replica: Some(replica.key.clone()),
                copy: copy.map(|copy| copy.key.clone()),
                object: ReplicaObject::Issue(object),
                mask: mask.clone(),
            };
            let written = write_one(&destination.connected, item).await;
            let written = match self.settle(&destination.connected, written)? {
                Ok(written) => written,
                Err(outcome) => {
                    tracing::warn!(
                        issue = %issue.origin.key,
                        destination = %destination.id.destination,
                        "the issue's copy wasn't written: {outcome}"
                    );
                    self.report.failures += 1;
                    creating &= copy.is_some();
                    complete = false;
                    continue;
                }
            };
            // A create the destination took is recorded whatever a later call of the item
            // met: unfinished, with no written fingerprint, it is written again next pass as
            // an update, never created again (ENG-83).
            let unfinished = match written.unfinished.clone() {
                Some(outcome) => {
                    let outcome = self
                        .settle(&destination.connected, Err::<(), _>(outcome))?
                        .unwrap_err();
                    tracing::warn!(
                        issue = %issue.origin.key,
                        destination = %destination.id.destination,
                        "the issue's copy was written, not finished: {outcome}"
                    );
                    self.report.failures += 1;
                    complete = false;
                    true
                }
                None => false,
            };
            let (Some(written_copy), written_fingerprint) = (&written.copy, &written.fingerprint)
            else {
                return Err(outcome_error(
                    ConnectorOperation::Write,
                    Outcome::ProtocolError {
                        detail: "an issue's write answered no copy".into(),
                    },
                ));
            };
            if written_fingerprint.is_none() != unfinished {
                return Err(outcome_error(
                    ConnectorOperation::Write,
                    Outcome::ProtocolError {
                        detail: "an issue's write answered a fingerprint and unfinished, \
                                 or neither"
                            .into(),
                    },
                ));
            }
            self.store.record_copy(
                &issue.origin,
                &destination.id,
                &issue_copy(
                    destination,
                    &replica,
                    written_copy,
                    written_fingerprint.as_deref(),
                    &mask,
                    &source_fingerprint,
                ),
            )?;
            if copy.is_some() {
                self.report.issues_updated += 1;
            } else {
                self.report.issues_created += 1;
            }
            let mut degraded = written.degraded.clone();
            degraded.extend(fallbacks);
            let copy = CopyOf {
                sync: destination.id.sync.clone(),
                destination: destination.id.destination.clone(),
                key: written_copy.key.clone(),
            };
            self.log_degraded(&issue.origin, destination, copy, &degraded)?;
        }
        Ok(complete)
    }

    /// Reads one queued issue that this pass's listing didn't cover. One that isn't where
    /// the state records it is skipped: deletions and transfers are confirmed apart (#38).
    async fn read_issue(
        &mut self,
        source: &Connected,
        swept: &Swept,
        queued: &Queued,
    ) -> Result<Option<Issue>, Error> {
        let read = source
            .connector
            .read(Read {
                origin: queued.origin.clone(),
                repository: Some(swept.repository.origin.clone()),
                path: path_of(&swept.repository),
                number: Some(queued.number),
            })
            .await;
        match self.settle(source, read)? {
            Ok(Snapshot::Issue(issue)) => Ok(Some(issue)),
            Err(outcome @ (Outcome::NotFound | Outcome::Incomplete { .. })) => {
                tracing::warn!(
                    issue = %queued.origin.key,
                    "the issue wasn't read, and its copy stays where it was: {outcome}"
                );
                Ok(None)
            }
            Err(outcome) => Err(outcome_error(ConnectorOperation::Read, outcome)),
        }
    }

    /// An issue's copy as the destination gets it: one `parse` on the source, one `compose`
    /// on the destination, the title cut to the destination's limit (ENG-42, FJ-21), and
    /// its lock (ENG-68). Returns it with the fallbacks `compose` used, each a degraded
    /// field.
    fn render_issue(
        &self,
        source: &Connected,
        destination: &Destination,
        swept: &Swept,
        issue: &Issue,
    ) -> Result<(ReplicaIssue, Vec<String>), Error> {
        let path = path_of(&swept.repository);
        let parsed = source
            .connector
            .parse(Parse {
                repository: path.clone(),
                texts: render::parse_texts(issue),
            })
            .map_err(|outcome| outcome_error(ConnectorOperation::Parse, outcome))?;
        let url = source
            .connector
            .url_of(&ObjectPath::Issue {
                repository: path.clone(),
                number: issue.number,
            })
            .map_err(|outcome| outcome_error(ConnectorOperation::UrlOf, outcome))?;
        let manifest = source.connector.manifest();
        let forge = manifest.name.as_deref().unwrap_or(&manifest.id);
        let url_of = |object: &ObjectPath| source.connector.url_of(object).ok();
        let [title, body] = render::compose_issue(
            issue,
            &render::Source {
                forge,
                url: &url,
                repository: &path,
            },
            &parsed,
            destination.title_limit,
            &url_of,
            |texts| {
                let composed = destination
                    .connected
                    .connector
                    .compose(Compose {
                        texts: vec![texts.title, texts.body],
                        external_tracker: None,
                    })
                    .map_err(|outcome| outcome_error(ConnectorOperation::Compose, outcome))?;
                <[_; 2]>::try_from(composed).map_err(|_| {
                    outcome_error(
                        ConnectorOperation::Compose,
                        Outcome::ProtocolError {
                            detail: "compose answered another number of texts".into(),
                        },
                    )
                })
            },
        )?;
        let mut fallbacks = Vec::new();
        if !title.degraded.is_empty() {
            fallbacks.push("title".to_string());
        }
        if !body.degraded.is_empty() {
            fallbacks.push("body".to_string());
        }
        let (locked, lock_reason) = issue_lock(issue, destination.protections.lock_issues);
        Ok((
            ReplicaIssue {
                title: title.text,
                body: body.text,
                state: issue.state,
                locked,
                lock_reason,
            },
            fallbacks,
        ))
    }
}

/// An issue's source fingerprint: its canonical snapshot with times truncated to seconds
/// (ENG-17, ST-6).
fn source_fingerprint(issue: &Issue) -> String {
    let second = |at: Timestamp| Timestamp::from_second(at.as_second()).unwrap_or(at);
    let mut issue = issue.clone();
    issue.created_at = second(issue.created_at);
    issue.updated_at = second(issue.updated_at);
    issue.closed_at = issue.closed_at.map(second);
    fingerprint::of(&Snapshot::Issue(issue))
}

/// An issue copy's field mask (ENG-26): each field the engine writes whose source field the
/// source connector declares readable, so that a field it can't read is never cleared on a
/// destination; and the lock whenever the lock protection sets it, whatever the source
/// reads (ENG-68). Capabilities narrow it further once the engine keeps them (#27).
fn issue_mask(readable: &BTreeSet<String>, lock_issues: bool) -> Vec<String> {
    ISSUE_FIELDS
        .iter()
        .filter(|(field, source)| readable.contains(*source) || (*field == "locked" && lock_issues))
        .map(|(field, _)| field.to_string())
        .collect()
}

/// An issue copy's lock and the reason a lock gives (ENG-68, FJ-22): under the lock
/// protection, always, with the fixed signposting text; with it off, as the source is, with
/// GitHub's words for the source's reason. A lock call needs a reason, so a source locked
/// with none gives the signposting text.
fn issue_lock(issue: &Issue, lock_issues: bool) -> (bool, Option<String>) {
    if lock_issues {
        return (true, Some(LOCK_SIGNPOST.to_string()));
    }
    if !issue.locked {
        return (false, None);
    }
    let reason = match issue.lock_reason {
        Some(LockReason::OffTopic) => "off-topic",
        Some(LockReason::TooHeated) => "too heated",
        Some(LockReason::Resolved) => "resolved",
        Some(LockReason::Spam) => "spam",
        None => LOCK_SIGNPOST,
    };
    (true, Some(reason.to_string()))
}

/// An issue's copy as the state records it, written from `source_fingerprint` by this
/// rendering version, its written fingerprint over `mask`; none for an unfinished write.
fn issue_copy<'a>(
    destination: &'a Destination,
    replica: &'a Replica,
    copy: &'a CopyKey,
    written_fingerprint: Option<&'a str>,
    mask: &[String],
    source_fingerprint: &'a str,
) -> CopyRecord<'a> {
    CopyRecord {
        instance: &destination.connected.instance,
        replica: &replica.key,
        copy,
        written_fingerprint,
        field_mask: mask.join(","),
        source_fingerprint,
        rendering_version: RENDERING_VERSION,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use strait_sdk::model::{Actor, ActorKind, IssueState, LockReason, Origin};

    use super::*;

    fn readable(fields: &[&str]) -> BTreeSet<String> {
        fields.iter().map(|field| field.to_string()).collect()
    }

    #[test]
    fn a_field_the_source_doesnt_read_is_never_in_the_mask() {
        let all = readable(&["title", "body", "state", "locked", "lock_reason"]);
        assert_eq!(issue_mask(&all, true), ["title", "body", "state", "locked"]);
        assert_eq!(
            issue_mask(&all, false),
            ["title", "body", "state", "locked"]
        );

        // With the lock protection off, the lock comes from the source alone: a source that
        // can't read it leaves the copy's lock as it is (ENG-26).
        let no_lock = readable(&["title", "body", "state"]);
        assert_eq!(issue_mask(&no_lock, false), ["title", "body", "state"]);
        // Under the protection, every copy is locked whatever the source reads (ENG-68).
        assert_eq!(
            issue_mask(&no_lock, true),
            ["title", "body", "state", "locked"]
        );

        assert_eq!(issue_mask(&readable(&["title"]), false), ["title"]);
        assert!(issue_mask(&BTreeSet::new(), false).is_empty());
    }

    fn issue(locked: bool, reason: Option<LockReason>) -> Issue {
        let at = Timestamp::from_second(1_780_000_000).unwrap();
        let origin = |kind, key: &str| Origin {
            instance: "github".into(),
            kind,
            key: key.into(),
        };
        Issue {
            origin: origin(ObjectKind::Issue, "9"),
            repository: origin(ObjectKind::Repository, "1"),
            number: 1,
            title: "T".into(),
            body: None,
            author: Actor {
                instance: "github".into(),
                id: 1,
                login: "ada".into(),
                url: "https://github.com/ada".into(),
                kind: ActorKind::User,
            },
            state: IssueState::Open,
            close_reason: None,
            closed_by: None,
            created_at: at,
            updated_at: at,
            closed_at: None,
            locked,
            lock_reason: reason,
            assignees: Vec::new(),
            milestone: None,
            issue_type: None,
        }
    }

    #[test]
    fn under_the_protection_every_copy_is_locked_with_the_signposting_reason() {
        for source in [issue(false, None), issue(true, Some(LockReason::TooHeated))] {
            assert_eq!(
                issue_lock(&source, true),
                (true, Some("Replica: comment on the source".to_string()))
            );
        }
    }

    #[test]
    fn with_the_protection_off_a_copy_is_locked_as_its_source_with_githubs_reason() {
        assert_eq!(issue_lock(&issue(false, None), false), (false, None));
        for (reason, words) in [
            (LockReason::OffTopic, "off-topic"),
            (LockReason::TooHeated, "too heated"),
            (LockReason::Resolved, "resolved"),
            (LockReason::Spam, "spam"),
        ] {
            assert_eq!(
                issue_lock(&issue(true, Some(reason)), false),
                (true, Some(words.to_string()))
            );
        }
        // A lock call needs a reason: a source locked with none gives the signposting text.
        assert_eq!(
            issue_lock(&issue(true, None), false),
            (true, Some(LOCK_SIGNPOST.to_string()))
        );
    }
}
