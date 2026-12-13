// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Repositories: what the source reported of each, its source refs, and its replica on each
//! destination with the refs Strait pushed there (ST-15, CLI-23).

use std::collections::BTreeMap;

use jiff::Timestamp;
use strait_sdk::model::Origin;
use strait_sdk::protocol::ReplicaKey;

use super::{DestinationId, Refs, Result};
use crate::address::Repository;

/// Who holds authority over a repository on a destination (ADR 0002). Only the states the
/// engine reaches so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Authority {
    /// Created, and not every provisioning step has landed yet (GIT-28).
    Provisioning,
    Replicating,
    /// The replica can't be read: Strait lost access. Nothing is written to it until an
    /// access check reads it again (ENG-32).
    Disconnected,
    /// The replica was deleted on the destination. Never created again by itself: a person
    /// decides (ENG-32).
    Missing,
}

impl Authority {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Authority::Provisioning => "provisioning",
            Authority::Replicating => "replicating",
            Authority::Disconnected => "disconnected",
            Authority::Missing => "missing",
        }
    }

    pub(super) fn parse(text: &str) -> Option<Self> {
        [
            Authority::Provisioning,
            Authority::Replicating,
            Authority::Disconnected,
            Authority::Missing,
        ]
        .into_iter()
        .find(|state| state.as_str() == text)
    }

    /// Whether Strait writes to a replica in this state.
    pub(crate) fn writes(self) -> bool {
        matches!(self, Authority::Provisioning | Authority::Replicating)
    }
}

/// A repository's replica on one destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Replica {
    pub(crate) key: ReplicaKey,
    pub(crate) authority: Authority,
}

/// The source's branches and tags as Strait last fetched them, when it first saw each tip,
/// and when it last listed them (ST-15).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceRefs {
    pub(crate) refs: Refs,
    pub(crate) seen: BTreeMap<String, Timestamp>,
    pub(crate) checked_at: Timestamp,
}

/// How a command looks a repository up (CLI-23).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lookup<'a> {
    /// By its last-known source full name, compared without case, as the forges compare
    /// names.
    Name(&'a str),
    /// By its source id.
    Id(&'a str),
}

/// A push to one ref that Strait recorded it intended and never saw land (GIT-12): the
/// value it intended, `None` for a deletion, beside the value it last pushed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Intent {
    pub(crate) pushed: Option<String>,
    pub(crate) intended: Option<String>,
}

pub(crate) trait RepositoryStore {
    /// Records a repository the source reported, if the state doesn't know it yet, and its
    /// full name as the source last reported it (CLI-23).
    fn record_repository(
        &mut self,
        origin: &Origin,
        name: &str,
        detected_at: Timestamp,
    ) -> Result<()>;
    /// The repositories a lookup finds, with their last-known source full names.
    fn repositories(&self, lookup: Lookup<'_>) -> Result<Vec<Repository>>;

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

    fn replica(&self, repository: &Origin, destination: &DestinationId) -> Result<Option<Replica>>;
    /// Records a replica just created, `provisioning`.
    fn record_replica(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        instance: &str,
        key: &ReplicaKey,
        since: Timestamp,
    ) -> Result<()>;
    fn set_authority(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        authority: Authority,
        since: Timestamp,
    ) -> Result<()>;

    /// The value of each ref Strait last pushed to a replica, which its lease names.
    fn pushed_refs(&self, repository: &Origin, destination: &DestinationId) -> Result<Refs>;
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
