// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The numbers left free on a destination that gives an issue its source's number, GitLab
//! with Owner: an issue it refused, or one deleted at the source before any copy, has no
//! stub there, and its number stays free (ENG-81, ENG-92, GL-22). They outlive the
//! rejection's record, which `strait retry` deletes: an account that lost Owner since must
//! not create such an issue at another number (ADR 0015).

use strait_sdk::model::Origin;

use super::{DestinationId, Result};

pub(crate) trait GapStore {
    /// Records that `issue`, which has no copy on a destination, leaves its number free
    /// there. One `deleted` at the source leaves that destination's queue, its comments with
    /// it, until a read finds it again. A copy of the issue recorded there closes the gap.
    fn leave_gap(
        &mut self,
        issue: &Origin,
        destination: &DestinationId,
        deleted: bool,
    ) -> Result<()>;
    /// A read found `issue`: the gaps it left as deleted wait for it again.
    fn found(&mut self, issue: &Origin) -> Result<()>;
    /// Queues again the deleted issues of a repository that left a gap above the source
    /// number `above`: a destination that numbers issues in creation order from now on owes
    /// each a stub, since no later issue has its number yet.
    fn reopen_gaps(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        above: u64,
    ) -> Result<()>;
    /// The highest source number of a repository's issues that have a copy on a
    /// destination, whatever number the copy took.
    fn highest_copied(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<Option<u64>>;
    /// Whether an issue copy the state records holds `number` in a repository's replica.
    fn copy_holds(
        &self,
        repository: &Origin,
        destination: &DestinationId,
        number: u64,
    ) -> Result<bool>;
}
