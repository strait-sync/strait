// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The repositories a destination can't host: why each isn't provisioned there, and when
//! that was first seen, which a restart keeps and the condition's `since` comes from
//! (ST-13, ENG-65, ADR 0016).

use jiff::Timestamp;
use strait_sdk::model::Origin;

use super::{DestinationId, Result};

/// Why a selected repository isn't provisioned on a destination (ENG-65).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotProvisionedReason {
    /// Its object format is one the destination can't create: nothing is ever converted
    /// (GIT-25).
    ObjectFormat,
    /// It is bigger than the destination's repository limit, by its source's size before
    /// fetching, or by its Git objects and the LFS objects its refs reach after (GIT-26).
    Size,
    /// The destination holds its path: Strait never takes over a repository it didn't
    /// create (ENG-66).
    PathTaken,
    /// It has no path of its own there: the path derived for it is another source
    /// repository's name, or the destination derives none (ENG-66).
    PathColliding,
    /// The destination namespace holds as many repositories as it may, such as Codeberg's
    /// 100: its create was refused so (FJ-42, ADR 0017).
    NamespaceFull,
    /// Its refs reach LFS objects, and the destination's instance runs no LFS server while
    /// the destination takes them, `lfs` on (GIT-24).
    NoLfsServer,
}

const REASONS: [NotProvisionedReason; 6] = [
    NotProvisionedReason::ObjectFormat,
    NotProvisionedReason::Size,
    NotProvisionedReason::PathTaken,
    NotProvisionedReason::PathColliding,
    NotProvisionedReason::NamespaceFull,
    NotProvisionedReason::NoLfsServer,
];

impl NotProvisionedReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            NotProvisionedReason::ObjectFormat => "object_format",
            NotProvisionedReason::Size => "size",
            NotProvisionedReason::PathTaken => "path_taken",
            NotProvisionedReason::PathColliding => "path_colliding",
            NotProvisionedReason::NamespaceFull => "namespace_full",
            NotProvisionedReason::NoLfsServer => "no_lfs_server",
        }
    }

    pub(super) fn parse(text: &str) -> Option<Self> {
        REASONS.into_iter().find(|reason| reason.as_str() == text)
    }

    /// Whether only a person can clear it, by an override or room on the destination: a
    /// path or a full namespace is action needed, a format, a size or a missing LFS server
    /// a stable degradation (ADR 0016, ADR 0017).
    pub(crate) fn action_needed(self) -> bool {
        matches!(
            self,
            NotProvisionedReason::PathTaken
                | NotProvisionedReason::PathColliding
                | NotProvisionedReason::NamespaceFull
        )
    }
}

impl std::fmt::Display for NotProvisionedReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A repository not provisioned on a destination: why, and since when.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NotProvisioned {
    pub(crate) reason: NotProvisionedReason,
    /// When this reason was first seen: the same reason seen again keeps it.
    pub(crate) since: Timestamp,
}

pub(crate) trait NotProvisionedStore {
    /// Why `repository` isn't provisioned on `destination`, if it isn't.
    fn not_provisioned(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<Option<NotProvisioned>>;
    /// Every repository not provisioned on `destination`.
    fn not_provisioned_on(
        &self,
        destination: &DestinationId,
    ) -> Result<Vec<(Origin, NotProvisioned)>>;
    /// Records that `repository` isn't provisioned on `destination` for `reason`, seen at
    /// `now`, and returns the record: a reason already recorded keeps its first-seen time,
    /// another one starts its own.
    fn record_not_provisioned(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        reason: NotProvisionedReason,
        now: Timestamp,
    ) -> Result<NotProvisioned>;
    /// Forgets why `repository` wasn't provisioned on `destination`; what was recorded.
    fn clear_not_provisioned(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<Option<NotProvisioned>>;
}
