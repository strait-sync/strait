// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Orphaned replicas: why each is `orphaned`, since when, where a transferred source went
//! and the visibility it last had (ST-12, ENG-63); and what a person's decision on a
//! replica reads and forgets (CLI-22).

use jiff::Timestamp;
use strait_sdk::model::{Origin, Visibility};

use super::{DestinationId, Result, StopReason};

/// Why a replica is `orphaned`, which the state records with it (ST-12).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OrphanReason {
    /// The source answers the repository isn't there, while its namespace reads: deleted,
    /// or out of the credential's reach, which GitHub can't tell apart (GH-23).
    Deleted,
    /// The repository is in another namespace now.
    Transferred,
}

const ORPHAN_REASONS: [OrphanReason; 2] = [OrphanReason::Deleted, OrphanReason::Transferred];

impl OrphanReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            OrphanReason::Deleted => "deleted",
            OrphanReason::Transferred => "transferred",
        }
    }

    pub(super) fn parse(text: &str) -> Option<Self> {
        ORPHAN_REASONS
            .into_iter()
            .find(|reason| reason.as_str() == text)
    }
}

/// What the state records of an `orphaned` replica (ST-12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Orphan {
    pub(crate) reason: OrphanReason,
    /// When the sweep confirmed the source gone: its 90-day window starts there.
    pub(crate) since: Timestamp,
    /// A transferred repository's full name now.
    pub(crate) location: Option<String>,
    /// The visibility the source last had, as its last sweep reported it.
    pub(crate) source_visibility: Option<Visibility>,
}

pub(crate) trait OrphanStore {
    /// Every repository with a replica on a destination, whatever its state.
    fn replicas_on(&self, destination: &DestinationId) -> Result<Vec<Origin>>;
    /// Makes a replica `orphaned` from `since`, with why, a transfer's new location, and
    /// the visibility the repository's last sweep reported; with `archive`, it is to be
    /// archived too, in the same write, so that a stop can't keep the state and lose the
    /// archive (ENG-63).
    fn orphan(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        reason: OrphanReason,
        location: Option<&str>,
        since: Timestamp,
        archive: bool,
    ) -> Result<()>;
    /// What the state records of a replica that is `orphaned`; `None` for any other.
    fn orphan_of(&self, repository: &Origin, destination: &DestinationId)
    -> Result<Option<Orphan>>;
    /// Why a `stopped` replica is stopped; `None` for any other.
    fn stop_reason(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<Option<StopReason>>;
    /// The destination instance a repository's replica was created on, which its key is
    /// a key of.
    fn replica_instance(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<Option<String>>;
    /// How many issue copies the state records in a repository's replica on a destination.
    fn issue_copies(&self, repository: &Origin, destination: &DestinationId) -> Result<u64>;
    /// Forgets a deleted replica, in one transaction: its authority, its copy and its
    /// objects' copies on that destination, the refs pushed to it and its kept tips' last
    /// listing. Once no destination holds a replica of the repository, the repository is
    /// forgotten too, with its objects, their Actors no other object credits, its source
    /// refs and its cursors: the same id coming back is then a creation (ENG-64). Whether
    /// the repository went with it.
    fn forget_replica(&mut self, repository: &Origin, destination: &DestinationId) -> Result<bool>;
}
