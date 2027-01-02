// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Branches and tags: a repository's source refs as Strait last fetched them, the refs it
//! pushed to each replica with the pushes it intended, those a destination's hook refused,
//! and when each replica's kept tips were last listed (ST-15, GIT-12, GIT-18, GIT-33).

use std::collections::BTreeMap;

use jiff::Timestamp;
use strait_sdk::model::Origin;

use super::{DestinationId, Refs, Result};

/// The source's branches and tags as Strait last fetched them, when it first saw each tip,
/// and when it last listed them (ST-15).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceRefs {
    pub(crate) refs: Refs,
    pub(crate) seen: BTreeMap<String, Timestamp>,
    pub(crate) checked_at: Timestamp,
}

/// A push to one ref that Strait recorded it intended and never saw land (GIT-12): the
/// value it intended, `None` for a deletion, beside the value it last pushed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Intent {
    pub(crate) pushed: Option<String>,
    pub(crate) intended: Option<String>,
}

/// A ref a destination's hook refused, and what it was refused at (GIT-33). Never the hook's
/// message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RefusedRef {
    /// The source's value, `None` for a deletion.
    pub(crate) source: Option<String>,
    /// The hash of the destination's section of the configuration; `None` once a person
    /// asked to try the ref again.
    pub(crate) config: Option<String>,
    /// When it was first refused, and last.
    pub(crate) first: Timestamp,
    pub(crate) last: Timestamp,
}

pub(crate) trait RefStore {
    /// The source refs of a repository, `None` if they were never fetched.
    fn source_refs(&self, repository: &Origin) -> Result<Option<SourceRefs>>;
    /// Replaces a repository's source refs with what the cache holds after a fetch.
    fn set_source_refs(
        &mut self,
        repository: &Origin,
        refs: &Refs,
        checked_at: Timestamp,
    ) -> Result<()>;
    /// Records an `ls-remote` that found the refs unchanged.
    fn mark_source_checked(&mut self, repository: &Origin, checked_at: Timestamp) -> Result<()>;

    /// The value of each ref Strait last pushed to a replica, or found there when a correction
    /// too big to push left it (GIT-13), which its lease names.
    fn pushed_refs(&self, repository: &Origin, destination: &DestinationId) -> Result<Refs>;
    /// Whether Strait pushed the ref `name` to a replica, which holds it still.
    fn is_pushed(
        &self,
        repository: &Origin,
        destination: &DestinationId,
        name: &str,
    ) -> Result<bool>;
    /// The refs of a replica whose intended push was recorded and never settled (GIT-12).
    fn intents(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<BTreeMap<String, Intent>>;
    /// Records, in one transaction before a push, the value each ref is about to get, or
    /// `None` for a deletion (GIT-12, ST-15).
    fn record_intents(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        intents: &[(&str, Option<&str>)],
    ) -> Result<()>;
    /// Records a push that landed: the ref's new value, or `None` for a deletion. Its intent
    /// is settled.
    fn record_push(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        name: &str,
        value: Option<&str>,
    ) -> Result<()>;
    /// Settles an intent whose push didn't land: the ref keeps the value last pushed.
    fn clear_intent(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        name: &str,
    ) -> Result<()>;

    /// The refs of a replica a hook refused, by name (GIT-33).
    fn refused_refs(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<BTreeMap<String, RefusedRef>>;
    /// Every ref a hook of a destination refused, with its repository.
    fn refused_on(&self, destination: &DestinationId) -> Result<Vec<(Origin, String)>>;
    /// Has a refused ref tried again whatever it was refused at, its record kept so that it
    /// goes in a push of its own.
    fn free_refused_ref(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        name: &str,
    ) -> Result<()>;
    /// Records a ref a hook refused, in place of its earlier record if there is one.
    fn record_refused_ref(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        name: &str,
        refused: &RefusedRef,
    ) -> Result<()>;
    /// Deletes the record of a ref a hook refused.
    fn forget_refused_ref(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        name: &str,
    ) -> Result<()>;

    /// When a replica's kept tips were last listed for expiry (GIT-18).
    fn tips_checked(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<Option<Timestamp>>;
    fn mark_tips_checked(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        at: Timestamp,
    ) -> Result<()>;
}
