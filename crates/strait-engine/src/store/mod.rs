// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The sync state, behind an engine-internal interface outside the connector protocol, so
//! that it can change without a protocol version (ST-1). It holds ids, keys, ref names
//! and commit ids, and no one's text.

mod sqlite;

use std::collections::BTreeMap;

use jiff::Timestamp;
use strait_sdk::model::{Actor, ObjectKind, Origin};
use strait_sdk::protocol::{CopyKey, Cursor, KnownCount, Namespace, ProbedNamespace, ReplicaKey};

use crate::address::Repository;
use crate::pacing::budget::Saved;

pub(crate) use sqlite::Sqlite;

pub(crate) type Result<T> = std::result::Result<T, rusqlite::Error>;

/// Ref names and the commit or tag object each points at.
pub(crate) type Refs = BTreeMap<String, String>;

/// A destination, by its sync's key and its own (ST-20).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct DestinationId {
    pub(crate) sync: String,
    pub(crate) destination: String,
}

/// The configuration keys the state knows (ST-20).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ConfigKeys {
    /// Instance id and kind.
    pub(crate) instances: Vec<(String, String)>,
    /// Sync key, source instance and source namespace.
    pub(crate) syncs: Vec<(String, String, Namespace)>,
    /// Destination, its instance and its namespace.
    pub(crate) destinations: Vec<(DestinationId, String, Namespace)>,
}

/// Whose namespace: a sync's source, or a destination's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NamespaceOf {
    Source(String),
    Destination(DestinationId),
}

/// Who holds authority over a repository on a destination (ADR 0002). Only the states the
/// first tracer reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Authority {
    /// Created, and not every provisioning step has landed yet (GIT-28).
    Provisioning,
    Replicating,
}

impl Authority {
    fn as_str(self) -> &'static str {
        match self {
            Authority::Provisioning => "provisioning",
            Authority::Replicating => "replicating",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "provisioning" => Some(Authority::Provisioning),
            "replicating" => Some(Authority::Replicating),
            _ => None,
        }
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

/// What the state records of a source object besides its origin: its repository, its
/// number, its source fingerprint and the Actors it credits, never its text (ST-5, ST-6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ObjectRecord<'a> {
    pub(crate) origin: &'a Origin,
    pub(crate) repository: &'a Origin,
    pub(crate) number: u64,
    pub(crate) fingerprint: &'a str,
    /// Each Actor the object credits, and the role it credits them in: `author`,
    /// `assignee`, `closed_by`.
    pub(crate) actors: Vec<(&'a Actor, &'static str)>,
}

/// An object whose copy on a destination is missing or behind: its source fingerprint
/// differs from the one the copy was written from, or the copy was rendered by another
/// rendering version (ENG-22).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Queued {
    pub(crate) origin: Origin,
    pub(crate) number: u64,
    pub(crate) fingerprint: String,
    pub(crate) copy: Option<RecordedCopy>,
}

/// An object's copy on one destination, as the state records it (ST-6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecordedCopy {
    pub(crate) key: CopyKey,
    pub(crate) written_fingerprint: Option<String>,
}

/// A copy to record, after a write or a check that found it as Strait renders it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CopyRecord<'a> {
    /// The destination instance and the repository replica the copy is in.
    pub(crate) instance: &'a str,
    pub(crate) replica: &'a ReplicaKey,
    pub(crate) copy: &'a CopyKey,
    pub(crate) written_fingerprint: &'a str,
    /// The fields the written fingerprint covers.
    pub(crate) field_mask: &'a str,
    pub(crate) source_fingerprint: &'a str,
    pub(crate) rendering_version: u64,
}

pub(crate) trait Store {
    fn record_config_keys(&mut self, keys: &ConfigKeys) -> Result<()>;
    /// Records the namespace a first probe accepted: its configured kind and login, and the
    /// numeric id and node id the probe read (ST-20). A namespace that has its id keeps it,
    /// and the kind and login beside it.
    fn record_namespace(
        &mut self,
        of: &NamespaceOf,
        configured: &Namespace,
        probed: &ProbedNamespace,
    ) -> Result<()>;

    /// A source connector's cursor, one per (source instance, scope, object kind) (ST-14).
    fn cursor(&self, instance: &str, scope: &str, kind: ObjectKind) -> Result<Option<Cursor>>;
    fn set_cursor(
        &mut self,
        instance: &str,
        scope: &str,
        kind: ObjectKind,
        cursor: &Cursor,
    ) -> Result<()>;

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

    /// How many objects of each kind the state holds per repository of a source instance:
    /// what `detect` compares the source's counts with (ENG-16).
    fn known(&self, instance: &str) -> Result<Vec<KnownCount>>;
    /// An object's recorded source fingerprint.
    fn fingerprint(&self, origin: &Origin) -> Result<Option<String>>;
    /// Records an object as read: its row, its Actors and the index from each Actor to it,
    /// in one transaction. An Actor no object credits any more leaves the state.
    fn record_object(&mut self, record: &ObjectRecord<'_>, at: Timestamp) -> Result<()>;
    /// The objects of `kind` in a repository whose copy on a destination is missing or
    /// behind, by number (ENG-22).
    fn queue(
        &self,
        repository: &Origin,
        kind: ObjectKind,
        destination: &DestinationId,
        rendering_version: u64,
    ) -> Result<Vec<Queued>>;
    /// Records an object's copy on a destination, replacing what was recorded.
    fn record_copy(
        &mut self,
        origin: &Origin,
        destination: &DestinationId,
        record: &CopyRecord<'_>,
    ) -> Result<()>;
    /// The objects crediting an Actor, found through the Actor-id index alone (ST-A2).
    /// Redaction will read it; until it is built, only the tests do.
    #[cfg_attr(not(test), allow(dead_code))]
    fn credited(&self, instance: &str, actor: u64) -> Result<Vec<Origin>>;

    /// When the instance's current run of responses its connector can't read started, if
    /// one is going on (ENG-88).
    fn unreadable_since(&self, instance: &str) -> Result<Option<Timestamp>>;
    /// Records an unreadable response: it starts a run, or continues the current one.
    fn record_unreadable(&mut self, instance: &str, at: Timestamp) -> Result<()>;
    /// Ends the instance's run of unreadable responses: an operation on it succeeded.
    fn clear_unreadable(&mut self, instance: &str) -> Result<()>;

    /// When each instance origin's current run of transient failures started, by the
    /// origin's ASCII serialization (ST-18, ENG-13).
    fn failure_starts(&self) -> Result<BTreeMap<String, Timestamp>>;
    /// Replaces the recorded starts: an origin left out has no run of failures going on.
    fn record_failure_starts(&mut self, starts: &BTreeMap<String, Timestamp>) -> Result<()>;

    /// What each budget spent in its current windows, and the account each credential was
    /// last probed as (ST-18, ENG-1).
    fn budgets(&self) -> Result<Saved>;
    /// Replaces what the state holds of the budgets.
    fn record_budgets(&mut self, saved: &Saved) -> Result<()>;
}
