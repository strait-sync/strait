// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The reconciliation pass: about once a day, the keys of a repository's issues as its source lists
//! them, with their update stamps and their relations and never their content, compared with
//! what the state holds, to find what the fast paths missed (ENG-11, ADR 0008). An issue it
//! leaves out is confirmed as any other missing one, and one whose stamp moved, or that the
//! state doesn't hold, goes to the normal read of what changed since the cursor. One dated
//! before the cursor isn't in that read: it is then read on its own. Relations are recorded as
//! the pass lists them: none moves an issue's stamp.
//!
//! It covers issues and their relations. A repository's milestones are exact from the sweep,
//! its labels and releases from the collection listing, and its refs from the daily
//! `ls-remote`.

use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use strait_sdk::model::{Issue, ObjectKind, Origin};
use strait_sdk::protocol::{KeysFound, ObjectKey, Outcome, Pass, Probe, Swept};

use super::backlog::{Pending, Work};
use super::copies::Fetched;
use super::issues::{IssuesRead, ReadIssue, warn_incomplete};
use super::{Connected, Run, outcome_error};
use crate::schedule::cadence::DELETION_BOUND;
use crate::schedule::{Class, DeletionBound, Slot};
use crate::store::{LiveIssue, ObjectStore, TombstoneStore};
use crate::{ConnectorOperation, Error};

/// How a pass over a repository ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Reconciled {
    /// Everything it lists is as the state holds it, or was recorded so.
    Done,
    /// Alike, but for these issues, which changed since they were read, or which the state
    /// doesn't hold, as the source lists them: they are to be read.
    Changed(Vec<ObjectKey>),
    /// It failed, or was stopped: it is run again.
    Unfinished,
}

/// What a pass over a repository found, until all of it is read.
#[derive(Debug)]
pub(super) struct Findings {
    /// When the pass started, which its cadence moves on from.
    pub(super) started: Timestamp,
    /// The issues it found, until the read of what changed since the cursor landed.
    changed: Vec<ObjectKey>,
    /// Then the keys of those that read left behind, until each was read on its own.
    behind: BTreeSet<String>,
}

impl Findings {
    pub(super) fn new(started: Timestamp, changed: Vec<ObjectKey>) -> Findings {
        Findings {
            started,
            changed,
            behind: BTreeSet::new(),
        }
    }

    /// Whether all of it was read.
    fn read(&self) -> bool {
        self.changed.is_empty() && self.behind.is_empty()
    }
}

impl Run<'_> {
    /// How soon the deletions of a source are found: within the deletion bound where the pass
    /// may run, which is where the instance tolerates repeated full listings or its connector
    /// lists keys only (ENG-11).
    pub(super) fn deletion_bound(&self, source: &Connected, probe: &Probe) -> DeletionBound {
        let tolerated = self.config.instances[&source.instance].repeated_listings();
        if tolerated || probe.keys_only == Some(true) {
            DeletionBound::Within(DELETION_BOUND)
        } else {
            DeletionBound::NotDetected
        }
    }

    /// What the pass over a repository is estimated by.
    pub(super) fn reconciliation_pass(&self, swept: &Swept) -> Result<Pass, Error> {
        self.keys_pass(swept, true)
    }

    /// Runs the pass over a repository's issues.
    pub(super) async fn reconcile(
        &mut self,
        (sync, source): (&str, &Connected),
        swept: &Swept,
    ) -> Reconciled {
        match self.reconcile_issues((sync, source), swept).await {
            Ok(reconciled) => reconciled,
            Err(error) => {
                tracing::warn!(
                    repository = %swept.repository.origin.key,
                    "the repository's issues weren't reconciled with its source's: {error}"
                );
                self.failure();
                Reconciled::Unfinished
            }
        }
    }

    async fn reconcile_issues(
        &mut self,
        (sync, source): (&str, &Connected),
        swept: &Swept,
    ) -> Result<Reconciled, Error> {
        let listed = self.list_keys(source, swept, true).await?;
        let read = (&listed.relations[..], &listed.incomplete[..]);
        self.record_listed_relations(ConnectorOperation::Keys, sync, read)?;
        let held = self.store.live_issues(&swept.repository.origin)?;
        let compared = compare(&listed, held);
        let unstamped: Vec<_> = compared
            .unstamped
            .iter()
            .map(|(issue, updated_at)| (issue, *updated_at))
            .collect();
        self.store.record_stamps(&unstamped)?;
        let confirmed = self.confirm_issues((sync, source), swept, compared.missing);
        Ok(match confirmed.await? {
            false => Reconciled::Unfinished,
            true if compared.changed.is_empty() => Reconciled::Done,
            true => Reconciled::Changed(compared.changed),
        })
    }

    /// The read of a repository's issues changed since the cursor landed, with `read`: queues
    /// those a pass found that it left behind, dated before the cursor, each to be read on its
    /// own. They are the pass's own work, bounded as it is (ENG-8): the sync's detection cursor
    /// doesn't cover them, and waits for none (ENG-19). Returns what this cycle is to read of
    /// them.
    pub(super) fn queue_left_behind(
        &mut self,
        (sync, source): (&str, &Connected),
        swept: &Swept,
        pending: &mut Pending,
        read: &BTreeMap<String, Issue>,
    ) -> Result<Vec<Work>, Error> {
        let repository = &swept.repository.origin;
        let Some(findings) = pending.reconciling.get_mut(&repository.key) else {
            return Ok(Vec::new());
        };
        let changed = std::mem::take(&mut findings.changed);
        if changed.is_empty() {
            return Ok(Vec::new());
        }
        let mut queued = Vec::new();
        let now = self.clock.now();
        let slot = Slot::Reconciliation(ObjectKind::Issue);
        let deadline = slot.deadline(findings.started, slot.interval(self.config));
        for issue in left_behind(changed, self.store.live_issues(repository)?, read) {
            let Some(number) = issue.number else {
                tracing::debug!(
                    issue = %issue.key,
                    "the issue isn't read: its source lists no number to read it by"
                );
                continue;
            };
            findings.behind.insert(issue.key.clone());
            let work = Work::Issue {
                repository: repository.key.clone(),
                key: issue.key,
                number,
            };
            if pending.backlog.get(&work).is_none() {
                let backlog = &mut pending.backlog;
                backlog.push(work.clone(), Class::Bounded, now, Some(deadline));
                queued.push(work);
            }
        }
        self.finish_pass((sync, source), pending, &repository.key)?;
        Ok(queued)
    }

    /// Moves the cadence of a repository's pass on, once everything it found was read (ENG-10).
    fn finish_pass(
        &mut self,
        (sync, source): (&str, &Connected),
        pending: &mut Pending,
        repository: &str,
    ) -> Result<(), Error> {
        let findings = pending.reconciling.get(repository);
        if !findings.is_some_and(Findings::read) {
            return Ok(());
        }
        if let Some(Findings { started, .. }) = pending.reconciling.remove(repository) {
            let slot = Slot::Reconciliation(ObjectKind::Issue);
            self.fire((sync, source), slot, repository, started)?;
        }
        Ok(())
    }

    /// Whether the creates in a repository wait for one of its issues, by its key, still to be
    /// read on its own: for one the state doesn't hold, so that copies keep the source's order
    /// (FJ-20). One it holds has its place there.
    pub(super) fn holds_creates(&self, source: &Connected, key: &str) -> Result<bool, Error> {
        let issue = Origin {
            instance: source.instance.clone(),
            kind: ObjectKind::Issue,
            key: key.to_string(),
        };
        Ok(self.store.fingerprint(&issue)?.is_none())
    }

    /// Reads an issue a pass found on its own, by its key and number, into `read`, with its
    /// relations and its comments. Returns whether it is done with: one that couldn't be read,
    /// or not whole, is read again next cycle.
    ///
    /// The pass stays due, so that a restart finds the issue again, for one whose read failed
    /// and for one not read whole that the creates in its repository wait for. Any other not
    /// read whole keeps its stamp, and the next pass finds it: this one is done all the same.
    pub(super) async fn read_behind(
        &mut self,
        (sync, source): (&str, &Connected),
        swept: &Swept,
        pending: &mut Pending,
        (key, number): (&str, u64),
        read: &mut IssuesRead,
    ) -> Result<bool, Error> {
        let repository = &swept.repository.origin;
        let issue = Origin {
            kind: ObjectKind::Issue,
            key: key.to_string(),
            ..repository.clone()
        };
        let recorded = self.record_behind((sync, source), swept, (&issue, number), read);
        let done = match recorded.await {
            Ok(done) => done,
            Err(error) => {
                tracing::warn!(
                    issue = %issue.key,
                    "the issue the reconciliation pass found wasn't read: {error}"
                );
                self.failure();
                return Ok(false);
            }
        };
        if done || !self.holds_creates(source, key)? {
            if let Some(findings) = pending.reconciling.get_mut(&repository.key) {
                findings.behind.remove(key);
            }
            self.finish_pass((sync, source), pending, &repository.key)?;
        }
        Ok(done)
    }

    /// Records what the source reads of an issue on its own as a listing of it would be, its
    /// stamp with it once it is whole, so that the next pass doesn't find it again. Until then
    /// a comment the state doesn't hold isn't recorded: one the source couldn't read may come
    /// before it, and an issue's copies of them keep their order (FJ-20).
    async fn record_behind(
        &mut self,
        (sync, source): (&str, &Connected),
        swept: &Swept,
        (origin, number): (&Origin, u64),
        read: &mut IssuesRead,
    ) -> Result<bool, Error> {
        let fetched = self.fetch_issue(source, swept, (origin, Some(number)), true);
        let fetched = match fetched.await? {
            Fetched::Found(fetched) => fetched,
            Fetched::Gone => return Ok(true),
            Fetched::Unread => return Ok(false),
        };
        if !belongs(&fetched, origin, &swept.repository.origin) {
            return Err(outcome_error(
                ConnectorOperation::Read,
                Outcome::ProtocolError {
                    detail: "an issue's read answered another's".into(),
                },
            ));
        }
        let ReadIssue {
            issue,
            relations,
            comments,
            incomplete,
        } = fetched;
        warn_incomplete(&incomplete);
        let whole = incomplete.is_empty();
        self.record_issue(&issue)?;
        // After the issue itself: a relation is recorded for an issue the state holds.
        if let Some(relations) = &relations {
            self.record_relations(ConnectorOperation::Read, sync, relations)?;
        }
        let mut recorded = BTreeMap::new();
        for comment in comments {
            if whole || self.store.fingerprint(&comment.origin)?.is_some() {
                self.record_comment(&comment, issue.number)?;
                recorded.insert(comment.origin.key.clone(), comment);
            }
        }
        let stamp = issue.updated_at;
        let issues = BTreeMap::from([(issue.origin.key.clone(), issue)]);
        self.withdraw_unlisted_comments(&issues, &recorded, &incomplete)?;
        if whole {
            self.store.record_stamps(&[(origin, stamp)])?;
        }
        read.issues.extend(issues);
        read.comments.extend(recorded);
        Ok(whole)
    }
}

/// Whether what a read answered is the issue `origin` of `repository`, and its own comments.
fn belongs(read: &ReadIssue, origin: &Origin, repository: &Origin) -> bool {
    (&read.issue.origin, &read.issue.repository) == (origin, repository)
        && read
            .comments
            .iter()
            .all(|comment| (&comment.issue, &comment.repository) == (origin, repository))
}

/// Those of `changed` that are still behind once the changes since the cursor were read: neither
/// the state, which holds `held`, nor `read`, which holds what an unfinished read answered, has
/// them as they were listed.
fn left_behind(
    changed: Vec<ObjectKey>,
    held: Vec<LiveIssue>,
    read: &BTreeMap<String, Issue>,
) -> Vec<ObjectKey> {
    let held: BTreeMap<String, Option<Timestamp>> = held
        .into_iter()
        .map(|issue| (issue.origin.key, issue.updated_at))
        .collect();
    let current = |listed: &ObjectKey| {
        let answered = read.get(&listed.key).map(|issue| Some(issue.updated_at));
        [answered, held.get(&listed.key).copied()]
            .into_iter()
            .flatten()
            .any(|then| match (listed.updated_at, then) {
                (Some(now), Some(then)) => !later(now, then),
                (Some(_), None) => false,
                (None, _) => true,
            })
    };
    let mut behind = changed;
    behind.retain(|listed| !current(listed));
    behind
}

/// Whether a stamp is later than another: the state holds them to the second.
fn later(now: Timestamp, then: Timestamp) -> bool {
    now.as_second() > then.as_second()
}

/// What a source's keys say of the issues the state holds.
#[derive(Debug, PartialEq, Eq)]
struct Compared {
    /// Those the source doesn't list.
    missing: Vec<LiveIssue>,
    /// Those the state holds no stamp of, which an earlier release read, with the one listed.
    unstamped: Vec<(Origin, Timestamp)>,
    /// Those updated since they were last read, and those listed that the state doesn't hold.
    /// Each has a number where the source lists one or the state holds it: what it is read on
    /// its own by.
    changed: Vec<ObjectKey>,
}

fn compare(listed: &KeysFound, held: Vec<LiveIssue>) -> Compared {
    let mut keys: BTreeMap<&str, &ObjectKey> = listed
        .keys
        .iter()
        .map(|key| (key.key.as_str(), key))
        .collect();
    let mut compared = Compared {
        missing: Vec::new(),
        unstamped: Vec::new(),
        changed: Vec::new(),
    };
    for issue in held {
        let Some(key) = keys.remove(issue.origin.key.as_str()) else {
            compared.missing.push(issue);
            continue;
        };
        match (key.updated_at, issue.updated_at) {
            (Some(now), Some(then)) if later(now, then) => {
                compared.changed.push(ObjectKey {
                    number: key.number.or(Some(issue.number)),
                    ..key.clone()
                });
            }
            (Some(now), None) => compared.unstamped.push((issue.origin, now)),
            _ => {}
        }
    }
    compared.changed.extend(keys.into_values().cloned());
    compared
}

#[cfg(test)]
mod tests {
    use super::*;

    const THEN: Timestamp = Timestamp::constant(1_780_000_000, 0);

    fn held(key: &str, updated_at: Option<Timestamp>) -> LiveIssue {
        LiveIssue {
            origin: Origin {
                instance: "github".into(),
                kind: ObjectKind::Issue,
                key: key.into(),
            },
            number: 1,
            updated_at,
        }
    }

    fn listed<const N: usize>(keys: [(&str, Option<Timestamp>); N]) -> KeysFound {
        KeysFound {
            keys: keys
                .map(|(key, updated_at)| ObjectKey {
                    key: key.into(),
                    updated_at,
                    number: None,
                })
                .to_vec(),
            relations: Vec::new(),
            incomplete: Vec::new(),
        }
    }

    /// An issue the pass found changed.
    fn changed(key: &str, number: Option<u64>, updated_at: Timestamp) -> ObjectKey {
        ObjectKey {
            key: key.into(),
            number,
            updated_at: Some(updated_at),
        }
    }

    #[test]
    fn an_issue_the_source_leaves_out_is_missing_and_a_later_stamp_is_a_change() {
        let later = THEN + jiff::SignedDuration::from_secs(1);
        let within = THEN + jiff::SignedDuration::from_millis(999);
        let nothing = Compared {
            missing: vec![],
            unstamped: vec![],
            changed: vec![],
        };
        let same = compare(
            &listed([("1", Some(within)), ("2", None)]),
            vec![held("1", Some(THEN)), held("2", Some(THEN))],
        );
        assert_eq!(same, nothing);
        let edited = compare(&listed([("1", Some(later))]), vec![held("1", Some(THEN))]);
        // By the number the state holds, where the source lists none.
        assert_eq!(edited.changed, [changed("1", Some(1), later)]);
        // The state read it after the source listed it.
        let since = compare(&listed([("1", Some(THEN))]), vec![held("1", Some(later))]);
        assert_eq!(since, nothing);
        let unknown = compare(&listed([("1", Some(THEN))]), vec![]);
        assert_eq!(unknown.changed, [changed("1", None, THEN)]);
        let missing = compare(&listed([]), vec![held("1", Some(THEN))]);
        assert_eq!(missing.missing, [held("1", Some(THEN))]);
        assert_eq!(missing.changed, []);
    }

    #[test]
    fn an_issue_an_earlier_release_read_takes_the_stamp_listed() {
        let compared = compare(&listed([("1", Some(THEN))]), vec![held("1", None)]);
        assert_eq!(compared.unstamped, [(held("1", None).origin, THEN)]);
        assert!(compared.changed.is_empty() && compared.missing.is_empty());
    }
}
