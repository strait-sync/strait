// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The reconciliation pass: once a day, the keys of a repository's issues as its source lists
//! them, with their update stamps and their relations and never their content, compared with
//! what the state holds, to find what the fast paths missed (ENG-11, ADR 0008). An issue it
//! leaves out is confirmed as any other missing one, and one whose stamp moved goes to the
//! normal read of what changed. Relations are recorded as the pass lists them: none moves an
//! issue's stamp.
//!
//! It covers issues and their relations. A repository's milestones are exact from the sweep,
//! its labels and releases from the collection listing, and its refs from the daily
//! `ls-remote`.

use std::collections::BTreeMap;

use jiff::Timestamp;
use strait_sdk::model::Origin;
use strait_sdk::protocol::{KeysFound, Pass, Probe, Swept};

use super::{Connected, Run};
use crate::schedule::DeletionBound;
use crate::schedule::cadence::RECONCILIATION_INTERVAL;
use crate::store::{LiveIssue, TombstoneStore};
use crate::{ConnectorOperation, Error};

/// How a pass over a repository ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reconciled {
    /// Everything it lists is as the state holds it, or was recorded so.
    Done,
    /// Alike, but for issues that changed since they were read, or that the state doesn't
    /// hold: they are to be read.
    Changed,
    /// It failed, or was stopped: it is run again.
    Unfinished,
}

impl Run<'_> {
    /// How soon the deletions of a source are found: within the pass's interval where it may
    /// run, which is where the instance tolerates repeated full listings or its connector
    /// lists keys only (ENG-11).
    pub(super) fn deletion_bound(&self, source: &Connected, probe: &Probe) -> DeletionBound {
        let tolerated = self.config.instances[&source.instance].repeated_listings();
        if tolerated || probe.keys_only == Some(true) {
            DeletionBound::Within(RECONCILIATION_INTERVAL)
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
        for relations in &listed.relations {
            self.record_relations(ConnectorOperation::Keys, sync, relations)?;
        }
        for incomplete in &listed.incomplete {
            tracing::warn!(
                issue = %incomplete.origin.key,
                "the issue's relations weren't listed whole, and stay as they were: {}",
                incomplete.reason
            );
        }
        let held = self.store.live_issues(&swept.repository.origin)?;
        let compared = compare(&listed, held);
        let unstamped: Vec<_> = compared
            .unstamped
            .iter()
            .map(|(issue, updated_at)| (issue, *updated_at))
            .collect();
        self.store.record_stamps(&unstamped)?;
        let confirmed = self.confirm_issues((sync, source), swept, compared.missing);
        Ok(match (confirmed.await?, compared.changed) {
            (false, _) => Reconciled::Unfinished,
            (true, true) => Reconciled::Changed,
            (true, false) => Reconciled::Done,
        })
    }
}

/// What a source's keys say of the issues the state holds.
#[derive(Debug, PartialEq, Eq)]
struct Compared {
    /// Those the source doesn't list.
    missing: Vec<LiveIssue>,
    /// Those the state holds no stamp of, which an earlier release read, with the one listed.
    unstamped: Vec<(Origin, Timestamp)>,
    /// Whether one was updated since it was last read, or the state doesn't hold one listed.
    changed: bool,
}

fn compare(listed: &KeysFound, held: Vec<LiveIssue>) -> Compared {
    let mut stamps: BTreeMap<&str, Option<Timestamp>> = listed
        .keys
        .iter()
        .map(|key| (key.key.as_str(), key.updated_at))
        .collect();
    let mut compared = Compared {
        missing: Vec::new(),
        unstamped: Vec::new(),
        changed: false,
    };
    for issue in held {
        let Some(stamp) = stamps.remove(issue.origin.key.as_str()) else {
            compared.missing.push(issue);
            continue;
        };
        match (stamp, issue.updated_at) {
            // The state holds stamps to the second.
            (Some(now), Some(then)) => compared.changed |= now.as_second() > then.as_second(),
            (Some(now), None) => compared.unstamped.push((issue.origin, now)),
            (None, _) => {}
        }
    }
    compared.changed |= !stamps.is_empty();
    compared
}

#[cfg(test)]
mod tests {
    use strait_sdk::model::ObjectKind;
    use strait_sdk::protocol::ObjectKey;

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
                })
                .to_vec(),
            relations: Vec::new(),
            incomplete: Vec::new(),
        }
    }

    #[test]
    fn an_issue_the_source_leaves_out_is_missing_and_a_later_stamp_is_a_change() {
        let later = THEN + jiff::SignedDuration::from_secs(1);
        let within = THEN + jiff::SignedDuration::from_millis(999);
        let nothing = Compared {
            missing: vec![],
            unstamped: vec![],
            changed: false,
        };
        let same = compare(
            &listed([("1", Some(within)), ("2", None)]),
            vec![held("1", Some(THEN)), held("2", Some(THEN))],
        );
        assert_eq!(same, nothing);
        let changed = compare(&listed([("1", Some(later))]), vec![held("1", Some(THEN))]);
        assert!(changed.changed);
        // The state read it after the source listed it.
        let behind = compare(&listed([("1", Some(THEN))]), vec![held("1", Some(later))]);
        assert_eq!(behind, nothing);
        let unknown = compare(&listed([("1", Some(THEN))]), vec![]);
        assert!(unknown.changed);
        let missing = compare(&listed([]), vec![held("1", Some(THEN))]);
        assert_eq!(missing.missing, [held("1", Some(THEN))]);
        assert!(!missing.changed);
    }

    #[test]
    fn an_issue_an_earlier_release_read_takes_the_stamp_listed() {
        let compared = compare(&listed([("1", Some(THEN))]), vec![held("1", None)]);
        assert_eq!(compared.unstamped, [(held("1", None).origin, THEN)]);
        assert!(!compared.changed && compared.missing.is_empty());
    }
}
