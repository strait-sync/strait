// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Releases and their assets: which of their copies go, and why (SCOPE-18, ENG-73, ENG-76).
//! Their rows and their copies are [`super::ObjectStore`]'s, as every kind's.

use std::collections::BTreeMap;

use strait_sdk::model::Origin;
use strait_sdk::protocol::CopyKey;

use super::{DestinationId, Result};

/// Why the copy of a release or of an asset goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cause {
    /// Its release was turned back into a draft, which isn't to be seen: a copy that can't be
    /// removed halts its repository (ENG-82).
    Hidden,
    /// The source no longer has its release (ENG-73).
    Deleted,
    /// Its release, still there, no longer lists the asset (ENG-73).
    Dropped,
    /// Its release took another tag, which no write gives a copy, or is written again without
    /// its assets: it comes back.
    Replaced,
}

/// A copy to remove from a replica, a release's or an asset's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Leaving {
    pub(crate) origin: Origin,
    pub(crate) copy: CopyKey,
    /// For an asset, the key of its release, and the release's copy, unless that is gone.
    pub(crate) release: Option<(String, Option<CopyKey>)>,
    /// The tag its release has at the source, by its full ref name, as last recorded.
    pub(crate) tag: Option<String>,
    pub(crate) cause: Cause,
}

pub(crate) trait ReleaseStore {
    /// Has the copies of a release and of its assets removed, though the source still has them,
    /// until they are recorded again: it was turned back into a draft (ENG-76). Nothing for one
    /// the state doesn't hold. Returns whether it held it as published.
    fn withdraw_release(&mut self, release: &Origin) -> Result<bool>;
    /// Has the copies of each asset recorded of `release` that isn't one of `listed` removed:
    /// the release no longer has it.
    fn withdraw_assets(&mut self, release: &Origin, listed: &[&Origin]) -> Result<()>;
    /// The key of the release whose copy is on each tag of a replica, by the tag's full ref
    /// name.
    fn tags_held(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<BTreeMap<String, String>>;
    /// The copies of releases and assets to remove from a repository's replica, releases
    /// first: of those withdrawn, of a release that took another tag, which no write gives its
    /// copy, and of the assets of a release whose copy goes, or is gone.
    fn leaving(&self, repository: &Origin, destination: &DestinationId) -> Result<Vec<Leaving>>;
    /// Has a release's assets written again to a destination, their copies there gone with the
    /// release's: whatever of them a forge keeps apart is still to remove (GL-33).
    fn requeue_assets(&mut self, release: &Origin, destination: &DestinationId) -> Result<()>;
    /// Has a release's copy read and written again though nothing of it changed: it was
    /// found deleted on the destination.
    fn requeue_release(&mut self, release: &Origin, destination: &DestinationId) -> Result<()>;
}
