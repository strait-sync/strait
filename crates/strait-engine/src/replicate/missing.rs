// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Issues deleted or transferred at the source: found by how many the source counts, then by
//! their keys, and each confirmed by a read before the state records what became of it
//! (ENG-20, ADR 0008).

use std::collections::BTreeSet;

use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{Keys, KeysFound, Outcome, Pass, Swept};

use super::backlog::{Pending, Work};
use super::copies::Fetched;
use super::{Connected, Run, outcome_error, path_of};
use crate::schedule::Class;
use crate::schedule::cadence::RECONCILIATION_INTERVAL;
use crate::store::{LiveIssue, Place, Tombstone, TombstoneStore};
use crate::{ConnectorOperation, Error};

impl Run<'_> {
    /// Queues the search for a repository's missing issues, where the state holds more of them
    /// than the source counts, less the `unread` ones that this cycle's read couldn't read whole
    /// and the state doesn't hold. Again once its issues are read, which may add some that hid
    /// one gone. A source that counts none leaves them to the reconciliation pass. It is bounded
    /// work, done within the deletion bound (ENG-7). Returns whether it wasn't queued yet.
    pub(super) fn queue_missing(
        &mut self,
        pending: &mut Pending,
        swept: &Swept,
        unread: u64,
        now: jiff::Timestamp,
    ) -> Result<bool, Error> {
        let known = self.store.live_issue_count(&swept.repository.origin)?;
        if swept
            .issue_count
            .is_none_or(|count| known + unread <= count)
        {
            return Ok(false);
        }
        let work = Work::Missing(swept.repository.origin.key.clone());
        let new = pending.backlog.get(&work).is_none();
        let deadline = now + RECONCILIATION_INTERVAL;
        pending
            .backlog
            .push(work, Class::Bounded, now, Some(deadline));
        Ok(new)
    }

    /// What the search for a repository's missing issues is estimated by.
    pub(super) fn missing_pass(&self, swept: &Swept) -> Result<Pass, Error> {
        self.keys_pass(swept, false)
    }

    /// What a listing of a repository's issue keys is estimated by: how many the state holds,
    /// and how many more that is than its source counts, one at least of a search for them.
    pub(super) fn keys_pass(&self, swept: &Swept, reconciling: bool) -> Result<Pass, Error> {
        let known = self.store.live_issue_count(&swept.repository.origin)?;
        let missing = swept
            .issue_count
            .map_or(0, |count| known.saturating_sub(count));
        Ok(Pass::Keys {
            object_kind: ObjectKind::Issue,
            repository: swept.repository.origin.clone(),
            known,
            missing: missing.max(u64::from(!reconciling)),
            reconciling: Some(reconciling),
        })
    }

    /// Finds the issues of a repository the source no longer lists, and records what became of
    /// each. Returns whether every one was confirmed: it is done again otherwise.
    pub(super) async fn confirm_missing(
        &mut self,
        (sync, source): (&str, &Connected),
        swept: &Swept,
    ) -> bool {
        match self.find_missing((sync, source), swept).await {
            Ok(done) => done,
            Err(error) => {
                tracing::warn!(
                    repository = %swept.repository.origin.key,
                    "the repository's missing issues weren't all confirmed: {error}"
                );
                self.failure();
                false
            }
        }
    }

    async fn find_missing(
        &mut self,
        (sync, source): (&str, &Connected),
        swept: &Swept,
    ) -> Result<bool, Error> {
        let listed = self.list_keys(source, swept, false).await?;
        let listed: BTreeSet<String> = listed.keys.into_iter().map(|found| found.key).collect();
        let mut issues = self.store.live_issues(&swept.repository.origin)?;
        issues.retain(|issue| !listed.contains(&issue.origin.key));
        self.confirm_issues((sync, source), swept, issues).await
    }

    /// The keys of a repository's issues, with their stamps and relations for the
    /// reconciliation pass.
    pub(super) async fn list_keys(
        &mut self,
        source: &Connected,
        swept: &Swept,
        reconciling: bool,
    ) -> Result<KeysFound, Error> {
        let listed = source
            .connector
            .keys(Keys {
                kind: ObjectKind::Issue,
                repository: swept.repository.origin.clone(),
                path: path_of(&swept.repository),
                reconciling: Some(reconciling),
            })
            .await;
        self.settle(source, listed)?
            .map_err(|outcome| outcome_error(ConnectorOperation::Keys, outcome))
    }

    /// Reads each of the `issues` the source didn't list, and records what became of it.
    /// Returns whether every one was: not if the run is stopping.
    pub(super) async fn confirm_issues(
        &mut self,
        (sync, source): (&str, &Connected),
        swept: &Swept,
        issues: Vec<LiveIssue>,
    ) -> Result<bool, Error> {
        for LiveIssue { origin, number, .. } in issues {
            if self.stopping() {
                return Ok(false);
            }
            let read = self.read_issue((sync, source), swept, (&origin, Some(number)));
            // One opened or found again since the listing is recorded as any other read.
            if let Fetched::Found(issue) = read.await? {
                self.record_issue(&issue)?;
            }
        }
        Ok(true)
    }

    /// Records what a read says became of an issue its source no longer has (ENG-20). The
    /// connector made sure that its repository still answers before it said the issue is gone
    /// (GH-22).
    pub(super) fn record_gone(&mut self, issue: &Origin, outcome: Outcome) -> Result<(), Error> {
        let tombstone = match outcome {
            Outcome::Moved { successor } => {
                let origin = Origin {
                    key: successor.key,
                    ..issue.clone()
                };
                let place = Place {
                    repository: Origin {
                        kind: ObjectKind::Repository,
                        key: successor.repository,
                        ..issue.clone()
                    },
                    path: successor.path,
                    number: successor.number,
                };
                Tombstone::Moved(origin, place)
            }
            _ => Tombstone::Deleted,
        };
        let now = self.clock.now();
        if self.store.record_tombstone(issue, &tombstone, now)? {
            match &tombstone {
                Tombstone::Deleted => {
                    tracing::debug!(issue = %issue.key, "the issue was deleted at the source");
                }
                Tombstone::Moved(successor, _) => tracing::debug!(
                    issue = %issue.key,
                    successor = %successor.key,
                    "the issue was transferred at the source"
                ),
            }
        }
        Ok(())
    }
}
