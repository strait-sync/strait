// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The objects other than issues that their source no longer has, and what becomes of their
//! copies (ENG-73 to ENG-75, ADR 0013). A copy is `pending-delete` from the moment its object is
//! withdrawn until its destination confirms the deletion: its row goes only then, so that it
//! never turns into a native object. A label's or a milestone's that a native object uses is
//! kept instead, and looked at again each day. Issues are the tombstones' (see
//! [`super::TombstoneStore`]).

use std::collections::BTreeSet;

use jiff::Timestamp;
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::CopyKey;

use super::{DestinationId, Result};

/// A copy on a destination whose object its source no longer has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Withdrawn {
    pub(crate) origin: Origin,
    pub(crate) copy: CopyKey,
    /// For a copy kept for native objects: when what carries it was last listed.
    pub(crate) kept: Option<Timestamp>,
}

/// An attachment's copy, and the source object whose copy holds it, or its repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HeldAttachment {
    pub(crate) origin: Origin,
    pub(crate) copy: CopyKey,
    pub(crate) holder: Origin,
}

impl HeldAttachment {
    /// What a refusal to delete this copy is recorded under: a file held by several issues or
    /// comments has a copy in each, and one refused says nothing of the others (ENG-78).
    pub(crate) fn refusable(&self) -> Origin {
        let mut origin = self.origin.clone();
        if self.holder.kind != ObjectKind::Repository {
            let Origin { kind, key, .. } = &self.holder;
            origin.key = format!("{}@{kind}:{key}", origin.key);
        }
        origin
    }
}

pub(crate) trait DeletionStore {
    /// Records that the source no longer has an object, a release with its assets: it leaves
    /// every queue, credits no Actor any more, and its copies are to be removed. A read that
    /// finds it again undoes it.
    fn withdraw(&mut self, origin: &Origin) -> Result<()>;

    /// Withdraws each object of `kind` the state holds of a repository that isn't among
    /// `listed`, the keys of all those its source has. Returns how many.
    fn withdraw_unlisted(
        &mut self,
        repository: &Origin,
        kind: ObjectKind,
        listed: &BTreeSet<String>,
    ) -> Result<usize>;

    /// Withdraws each comment the state holds on an issue that isn't among `listed`, the keys
    /// of all those the issue has. Returns how many.
    fn withdraw_comments(&mut self, issue: &Origin, listed: &BTreeSet<&str>) -> Result<usize>;

    /// The copies on a destination of the objects of `kind` of a repository that its source no
    /// longer has, those kept for native objects among them.
    fn withdrawn(
        &self,
        repository: &Origin,
        kind: ObjectKind,
        destination: &DestinationId,
    ) -> Result<Vec<Withdrawn>>;

    /// Records that a copy's deletion is about to be asked for. Nothing says what it holds from
    /// then on: should its object come back, the copy is read again first.
    fn pend_deletion(&mut self, origin: &Origin, destination: &DestinationId) -> Result<()>;

    /// Keeps a withdrawn copy for the native objects found carrying it at `at`, under the hash
    /// of its name there, by which a later object of the source may take it over.
    fn keep(
        &mut self,
        origin: &Origin,
        destination: &DestinationId,
        name: &str,
        at: Timestamp,
    ) -> Result<()>;

    /// Records that a kept copy was found still carried by native objects at `at`.
    fn check_kept(
        &mut self,
        origin: &Origin,
        destination: &DestinationId,
        at: Timestamp,
    ) -> Result<()>;

    /// The withdrawn object of `kind` of a repository whose copy on a destination is kept under
    /// the hash `name`.
    fn kept_as(
        &self,
        repository: &Origin,
        kind: ObjectKind,
        destination: &DestinationId,
        name: &str,
    ) -> Result<Option<Origin>>;

    /// Gives a kept copy to `by`, an object with none there, to be written whole.
    fn take_over(&mut self, kept: &Origin, by: &Origin, destination: &DestinationId) -> Result<()>;

    /// Whether the object `key` of a destination's instance is a copy of Strait's.
    fn is_copy(&self, instance: &str, kind: ObjectKind, key: &str) -> Result<bool>;

    /// The keys of the labels and the milestone that an issue's copy was last written with, and
    /// that the source deleted and Strait then removed: the destination took them off the copy.
    fn stripped(
        &self,
        issue: &Origin,
        destination: &DestinationId,
        instance: &str,
    ) -> Result<Vec<(ObjectKind, String)>>;

    /// The copies of attachments a repository's replica holds that no text there embeds.
    fn unreferenced_attachments(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<Vec<HeldAttachment>>;

    /// The copies of attachments that an object's copy holds.
    fn attachments_held(
        &self,
        holder: &Origin,
        destination: &DestinationId,
    ) -> Result<Vec<HeldAttachment>>;

    /// Forgets a copy of an attachment, which is there no more.
    fn forget_attachment(
        &mut self,
        attachment: &HeldAttachment,
        destination: &DestinationId,
    ) -> Result<()>;
}
