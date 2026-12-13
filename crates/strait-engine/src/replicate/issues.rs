// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Issues: read from a source by delta, recorded by their source fingerprint, and rendered
//! and written to each replica in source-number order (ENG-17, ENG-22, FJ-20).

use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use strait_sdk::fingerprint;
use strait_sdk::model::{Issue, ObjectKind, Snapshot};
use strait_sdk::protocol::{
    Action, Compose, CopyKey, List, ObjectPath, Outcome, Parse, Read, ReplicaIssue, ReplicaObject,
    Swept, WriteItem,
};

use super::{Connected, Destination, Run, outcome_error, path_of, write_one};
use crate::render::{self, ISSUE_FIELD_MASK, RENDERING_VERSION};
use crate::store::{CopyRecord, ObjectRecord, ObjectStore, Queued, Replica, RepositoryStore};
use crate::sync_log::CopyOf;
use crate::{ConnectorOperation, Error};

/// The issues a pass read from its source, by key, and the repositories with an issue that
/// may be missing from the state: their creates wait, so that copies keep the source's
/// order (FJ-20).
#[derive(Default)]
pub(super) struct IssuesRead {
    issues: BTreeMap<String, Issue>,
    held: BTreeSet<String>,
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
    /// then, and an issue the source couldn't read whole keeps its copy where it was
    /// (GH-36, ENG-19).
    async fn list_issues(
        &mut self,
        source: &Connected,
        swept: &Swept,
    ) -> Result<(BTreeMap<String, Issue>, bool), Error> {
        let repository = &swept.repository.origin;
        let cursor = self
            .store
            .cursor(&source.instance, &repository.key, ObjectKind::Issue)?;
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
                &listed.cursor,
            )?;
        }
        Ok((issues, complete))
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
    pub(super) async fn drain_issues(
        &mut self,
        source: &Connected,
        destination: &Destination,
        swept: &Swept,
        read: &IssuesRead,
    ) -> Result<(), Error> {
        let repository = &swept.repository.origin;
        let Some(replica) = self.store.replica(repository, &destination.id)? else {
            return Ok(());
        };
        let queue = self.store.queue(
            repository,
            ObjectKind::Issue,
            &destination.id,
            RENDERING_VERSION,
        )?;
        let mut creating = !read.held.contains(&repository.key);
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
                        continue;
                    }
                },
            };
            let source_fingerprint = self.record_issue(&issue)?;
            let (object, fallbacks) = self.render_issue(source, destination, swept, &issue)?;
            let expected = fingerprint::of(&object);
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
                        &expected,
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
                    continue;
                }
            };
            let (Some(written_copy), Some(written_fingerprint)) =
                (&written.copy, &written.fingerprint)
            else {
                return Err(outcome_error(
                    ConnectorOperation::Write,
                    Outcome::ProtocolError {
                        detail: "an issue's write answered no copy or fingerprint".into(),
                    },
                ));
            };
            self.store.record_copy(
                &issue.origin,
                &destination.id,
                &issue_copy(
                    destination,
                    &replica,
                    written_copy,
                    written_fingerprint,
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
        Ok(())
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
    /// on the destination, and the title cut to the destination's limit (ENG-42, FJ-21).
    /// Returns it with the fallbacks `compose` used, each a degraded field.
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
        Ok((
            ReplicaIssue {
                title: title.text,
                body: body.text,
                state: issue.state,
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

/// An issue's copy as the state records it, written from `source_fingerprint` by this
/// rendering version.
fn issue_copy<'a>(
    destination: &'a Destination,
    replica: &'a Replica,
    copy: &'a CopyKey,
    written_fingerprint: &'a str,
    source_fingerprint: &'a str,
) -> CopyRecord<'a> {
    CopyRecord {
        instance: &destination.connected.instance,
        replica: &replica.key,
        copy,
        written_fingerprint,
        field_mask: ISSUE_FIELD_MASK,
        source_fingerprint,
        rendering_version: RENDERING_VERSION,
    }
}
