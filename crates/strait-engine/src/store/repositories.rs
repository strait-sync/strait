// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Repositories: what the source reported of each, its source refs, and its replica on each
//! destination with the refs Strait pushed there (ST-15, CLI-23).

use std::collections::BTreeMap;

use jiff::Timestamp;
use strait_sdk::model::{Origin, Visibility};
use strait_sdk::protocol::{ReplicaKey, RepositoryPath};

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
    /// The repository left the destination's selection: its replica and its state are
    /// kept as they are, and nothing is written to it but a narrowing, until it matches
    /// again and its provisioning runs again (ENG-59).
    Stopped,
    /// A narrowing failed: the replica is looser than its source, and only a person
    /// resolves it (ENG-61).
    Halted,
}

const AUTHORITIES: [Authority; 6] = [
    Authority::Provisioning,
    Authority::Replicating,
    Authority::Disconnected,
    Authority::Missing,
    Authority::Stopped,
    Authority::Halted,
];

impl Authority {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Authority::Provisioning => "provisioning",
            Authority::Replicating => "replicating",
            Authority::Disconnected => "disconnected",
            Authority::Missing => "missing",
            Authority::Stopped => "stopped",
            Authority::Halted => "halted",
        }
    }

    pub(super) fn parse(text: &str) -> Option<Self> {
        AUTHORITIES.into_iter().find(|state| state.as_str() == text)
    }

    /// Whether Strait writes to a replica in this state.
    pub(crate) fn writes(self) -> bool {
        matches!(self, Authority::Provisioning | Authority::Replicating)
    }
}

/// Why a replica is `stopped`, which the state records with it (ST-12, ENG-59, ENG-61).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopReason {
    /// The repository left the selection: a rule, or an attribute a rule reads, changed.
    Deselected,
    /// It left because its source narrowed to a visibility the destination doesn't take:
    /// the replica was narrowed, and a person decides whether to keep it (ENG-61).
    CannotHold,
    /// Its destination, or its whole sync, was removed from the configuration (ADR 0010).
    Removed,
}

impl StopReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            StopReason::Deselected => "deselected",
            StopReason::CannotHold => "cannot_hold",
            StopReason::Removed => "removed",
        }
    }
}

/// A repository's replica on one destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Replica {
    pub(crate) key: ReplicaKey,
    pub(crate) authority: Authority,
    /// The visibility Strait last gave the replica, or found it at (ENG-60).
    pub(crate) visibility: Visibility,
    /// A widening asked for whose outcome isn't known: the replica may be at it.
    pub(crate) widening: Option<Visibility>,
    /// Whether a narrowing or a batch unarchived the replica and has yet to archive it
    /// again.
    pub(crate) rearchive: bool,
    /// Whether the replica is archived, as Strait last left it or a read found it (ENG-62).
    pub(crate) archived: bool,
    /// The source name the replica's path was chosen for, or kept for when the new one
    /// couldn't be taken: a source rename moves away from it, and derivation runs again
    /// (ENG-66).
    pub(crate) named_for: Option<String>,
    /// The source name the replica's signposting names, once written: a source rename
    /// moves away from it, and the settings are written again (ENG-62).
    pub(crate) signposted_for: Option<String>,
    /// The fingerprint of the repository fields last written to the replica (FJ-19).
    pub(crate) fields: Option<String>,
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
    /// When the source first reported a repository, `None` for one it never did.
    fn detected_at(&self, repository: &Origin) -> Result<Option<Timestamp>>;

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
    /// The repositories whose replica on `destination` has an archive owed: unarchived by a
    /// narrowing or a batch, or archived with that not yet recorded (ENG-25).
    fn rearchives(&self, destination: &DestinationId) -> Result<Vec<Origin>>;
    /// Records a replica just created, `provisioning`, at the visibility it was created at,
    /// its path chosen for the source name `named_for`.
    #[allow(clippy::too_many_arguments)]
    fn record_replica(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        instance: &str,
        key: &ReplicaKey,
        named_for: &str,
        visibility: Visibility,
        since: Timestamp,
    ) -> Result<()>;
    /// Records a replica's path, which a rename moved it to or kept, and the source name it
    /// was chosen for. The copies of its objects name the new path too.
    fn set_path(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        path: &RepositoryPath,
        named_for: &str,
    ) -> Result<()>;
    /// Records whether a replica is archived.
    fn set_archived(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        archived: bool,
    ) -> Result<()>;
    /// Records that a replica's signposting names the source name `name`.
    fn set_signposted(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        name: &str,
    ) -> Result<()>;
    /// Records the fingerprint of the repository fields written to a replica.
    fn set_fields(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        fingerprint: &str,
    ) -> Result<()>;
    /// Moves a replica to `authority`, from `since` if that is a change: a state set again
    /// keeps its `since` (ST-12). A reason it was stopped for, or the entry that halted it,
    /// goes with the state it was recorded for.
    fn set_authority(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        authority: Authority,
        since: Timestamp,
    ) -> Result<()>;
    /// Stops a replica for `reason`, from `since` unless it is already stopped (ENG-59).
    fn stop(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        reason: StopReason,
        since: Timestamp,
    ) -> Result<()>;
    /// Stops, from `since`, every replica Strait still acts on whose destination isn't one
    /// of `configured`: its destination or its sync was removed from the configuration
    /// (ENG-59). A `missing` or `halted` one keeps its state, which a person resolves.
    /// Returns how many were stopped.
    fn stop_removed(&mut self, configured: &[DestinationId], since: Timestamp) -> Result<usize>;
    /// Halts a replica, naming the sync-log entry that caused it (ST-12).
    fn halt(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        entry: i64,
        since: Timestamp,
    ) -> Result<()>;
    /// Records a widening about to be asked for, or that its outcome is known (ENG-61).
    fn set_widening(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        widening: Option<Visibility>,
    ) -> Result<()>;
    /// Records that a narrowing or a batch is about to unarchive a replica, or archived it
    /// again.
    fn set_rearchive(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        rearchive: bool,
    ) -> Result<()>;
    /// Records the visibility a replica was given, or found at.
    fn set_visibility(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        visibility: Visibility,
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
