// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The copies of attachments in each destination's upload store (SCOPE-20, ST-9). A copy is
//! held by the copy of the object that embeds it, or by the replica, as the destination keeps
//! them (FJ-30, GL-32): one file may have several on one destination. It goes with its holder's
//! copy, or once nothing there embeds it (ENG-73). What embeds an attachment is what a rendering used, among the other render
//! dependencies.

use strait_sdk::model::Origin;
use strait_sdk::protocol::CopyKey;

use super::{DestinationId, Result};

/// An attachment's copy, as recorded once it is uploaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AttachmentCopy<'a> {
    /// The source object whose copy holds it: the issue or the comment that embeds it, or its
    /// repository.
    pub(crate) holder: &'a Origin,
    pub(crate) copy: &'a CopyKey,
    /// What a body on the destination links it by.
    pub(crate) url: &'a str,
}

pub(crate) trait AttachmentStore {
    /// Records an attachment's copy on a destination, in place of the one its holder had.
    fn record_attachment(
        &mut self,
        attachment: &Origin,
        destination: &DestinationId,
        copy: &AttachmentCopy<'_>,
    ) -> Result<()>;

    /// Queues again the copies of issues and comments on a destination whose text keeps the
    /// source's link to an attachment, waiting for its copy or not, to be rendered anew: how
    /// many there are. No attachment is copied for a release's text.
    fn requeue_embedding(
        &mut self,
        attachment: &Origin,
        destination: &DestinationId,
    ) -> Result<usize>;
}
