// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tombstones: what the state keeps of an issue its source no longer has, once that is
//! confirmed (ST-6, ENG-20). They stay as long as the state does, so that references to the
//! issue still resolve, and its copy, a stub then, is still Strait's (ENG-71).

use jiff::Timestamp;
use strait_sdk::model::Origin;

use super::{Place, Result};

/// What became of an issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Tombstone {
    /// Deleted at the source.
    Deleted,
    /// Transferred to another repository: its successor, and where that is on the source.
    Moved(Origin, Place),
}

impl Tombstone {
    /// What stands for the issue's source fingerprint: a copy is behind until it is the stub
    /// for this, and a stub is again when what it says changes.
    pub(crate) fn fingerprint(&self) -> String {
        match self {
            Tombstone::Deleted => "deleted".into(),
            Tombstone::Moved(successor, _) => format!("moved {}", successor.key),
        }
    }
}

/// An issue the state holds as its source's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LiveIssue {
    pub(crate) origin: Origin,
    pub(crate) number: u64,
    /// When it was last updated, to the second, as of the last listing that read it with its
    /// comments; none for one an earlier release read.
    pub(crate) updated_at: Option<Timestamp>,
}

pub(crate) trait TombstoneStore {
    /// Records what became of an issue the state holds, in one transaction, and nothing for
    /// any other. It keeps its origin, its number and its successor: it credits no Actor any
    /// more, nor do its comments, whose copies are to be removed. A deleted issue's relations
    /// go (ENG-21), and a transferred one's pass to its successor. Its copies are behind until
    /// each is the stub for what became of it. A read that finds the issue again undoes it.
    /// Returns whether the state held it otherwise.
    fn record_tombstone(
        &mut self,
        issue: &Origin,
        tombstone: &Tombstone,
        at: Timestamp,
    ) -> Result<bool>;

    /// What became of an issue, if its source no longer has it.
    fn tombstone(&self, issue: &Origin) -> Result<Option<Tombstone>>;

    /// How many issues of a repository the state holds as its source's.
    fn live_issue_count(&self, repository: &Origin) -> Result<u64>;

    /// The issues of a repository the state holds as its source's, by number: every one but
    /// the tombstones.
    fn live_issues(&self, repository: &Origin) -> Result<Vec<LiveIssue>>;

    /// Records when each of these issues was last updated, in one transaction, and nothing for
    /// one the state doesn't hold.
    fn record_stamps(&mut self, stamps: &[(&Origin, Timestamp)]) -> Result<()>;
}
