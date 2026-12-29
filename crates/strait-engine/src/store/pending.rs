// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a write was about to do when its result never came (ADR 0006, ADR 0015). A create or
//! an upload has a pending row from before it is sent until the transaction that records its
//! copy: a row still there says that the destination may hold a copy the state knows nothing
//! of, which is looked for before anything is created again (ENG-83, ENG-85). An update's copy
//! is marked `writing` meanwhile (ENG-84).

use jiff::Timestamp;
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{Account, CopyKey, ReplicaKey, RepositoryPath};

use super::{DestinationId, Result};

/// A create about to be sent.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Creating<'a> {
    pub(crate) origin: &'a Origin,
    /// The source repository it belongs to: itself, for a repository.
    pub(crate) repository: &'a Origin,
    /// For an attachment, the source object whose copy is to hold it, or its repository.
    pub(crate) holder: Option<&'a Origin>,
    /// Strait's account on the destination.
    pub(crate) account: Option<&'a Account>,
    /// The fingerprint of the fields sent, over `field_mask`.
    pub(crate) fingerprint: Option<&'a str>,
    pub(crate) field_mask: &'a [String],
    /// Whether it is the stub standing in for an issue the destination refused (ENG-81).
    pub(crate) rejection_stub: bool,
    /// For a repository, where its replica goes.
    pub(crate) path: Option<&'a RepositoryPath>,
}

/// A create that was sent, as far as the state knows, and that nothing answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pending {
    pub(crate) origin: Origin,
    /// An issue's or a milestone's number at its source, if the state still holds it.
    pub(crate) number: Option<u64>,
    /// When it was first sent, and by which account: a later attempt is of the one Strait has now.
    pub(crate) since: Timestamp,
    pub(crate) account: Option<Account>,
    pub(crate) fingerprint: Option<String>,
    pub(crate) field_mask: Vec<String>,
    pub(crate) rejection_stub: bool,
    pub(crate) path: Option<RepositoryPath>,
}

/// The attempts at a create that nothing answered, before the one about to be sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Earlier {
    /// When the first was sent, and by which account.
    pub(crate) since: Timestamp,
    pub(crate) account: Option<Account>,
    /// When the last was, and, for a repository, where to.
    pub(crate) sent: Timestamp,
    pub(crate) path: Option<RepositoryPath>,
}

pub(crate) trait PendingStore {
    /// Records a create before it is sent. One already pending stays so, and the attempts before
    /// this one are returned: each may have landed too.
    fn pend(
        &mut self,
        creating: &Creating<'_>,
        destination: &DestinationId,
        at: Timestamp,
    ) -> Result<Option<Earlier>>;

    /// Takes back the last attempt at a create, which was refused: those before it stay pending.
    fn unsend(
        &mut self,
        origin: &Origin,
        destination: &DestinationId,
        earlier: &Earlier,
    ) -> Result<()>;

    /// The creates of a repository's objects of `kind` pending on a destination, by number, then
    /// in the order they were sent.
    fn pending(
        &self,
        repository: &Origin,
        kind: ObjectKind,
        destination: &DestinationId,
    ) -> Result<Vec<Pending>>;

    /// Whether a create of an object is pending on a destination.
    fn is_pending(&self, origin: &Origin, destination: &DestinationId) -> Result<bool>;

    /// The keys of the repositories whose create is pending on a destination, the one last sent
    /// longest ago first.
    fn pending_repositories(&self, destination: &DestinationId) -> Result<Vec<String>>;

    /// Forgets a pending create: the destination refused it, or holds nothing of it.
    fn forget_pending(&mut self, origin: &Origin, destination: &DestinationId) -> Result<()>;

    /// Records the copy a pending create was found to have made, `within` an instance and a
    /// replica there. Nothing says that it holds all the create sent, which may have been cut
    /// short, nor that nobody edited it since: it is `writing`, to be read and compared (ENG-84).
    /// The copy of an object its source no longer has is to be removed instead.
    fn complete(
        &mut self,
        pending: &Pending,
        destination: &DestinationId,
        within: (&str, &ReplicaKey),
        copy: &CopyKey,
    ) -> Result<()>;

    /// Marks a copy as `writing`, before an update of it is sent at `at` (ENG-84).
    fn begin_update(
        &mut self,
        origin: &Origin,
        destination: &DestinationId,
        at: Timestamp,
    ) -> Result<()>;

    /// The uploads a replica holds that an upload for `holder` might be taken for, by their name
    /// and size: for an attachment, those of the same issue or comment and those the repository
    /// itself holds; for an asset, every asset of the repository. Each one's native key or number
    /// tells it (ENG-85).
    fn uploads_beside(
        &self,
        repository: &Origin,
        holder: &Origin,
        destination: &DestinationId,
    ) -> Result<Vec<CopyKey>>;
}
