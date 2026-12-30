// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The state of the milestones' copies, on a destination that takes no issue in a closed one
//! (GL-37).

use strait_sdk::model::Origin;
use strait_sdk::protocol::CopyKey;

use super::{DestinationId, Result};

/// A milestone's copy of which nothing says whether it is closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnknownMilestone {
    pub(crate) origin: Origin,
    /// Its source fingerprint, as recorded.
    pub(crate) fingerprint: String,
    pub(crate) copy: CopyKey,
}

pub(crate) trait MilestoneStore {
    /// The copies of a repository's milestones on a destination of which nothing says whether
    /// they are closed: none that the source no longer has.
    fn unknown_milestones(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<Vec<UnknownMilestone>>;
    /// Records whether a milestone's copy is closed, as it was just read.
    fn record_closed(
        &mut self,
        milestone: &Origin,
        destination: &DestinationId,
        closed: bool,
    ) -> Result<()>;
    /// Queues a milestone's copy again, found deleted there: its next write reads it first, and
    /// creates it again (ENG-32).
    fn requeue_milestone(&mut self, milestone: &Origin, destination: &DestinationId) -> Result<()>;
    /// The issues whose copy is to be rendered again for the copy a milestone has now, and may
    /// then be put in it, each with its number, in that order. None that nothing renders again:
    /// refused by the destination, or deleted at the source.
    fn issues_awaiting(
        &self,
        milestone: &Origin,
        destination: &DestinationId,
    ) -> Result<Vec<(Origin, Option<u64>)>>;
}
