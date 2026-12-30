// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The sync state, behind an engine-internal interface outside the connector protocol, so
//! that it can change without a protocol version (ST-1). It holds ids, keys, ref names
//! and commit ids, and no one's text.

mod accounts;
mod actors;
mod attachments;
mod capabilities;
mod config;
mod deletions;
mod gaps;
mod lfs;
mod milestones;
mod not_provisioned;
mod objects;
mod orphans;
mod pacing;
mod pending;
mod references;
mod refs;
mod rejections;
mod relations;
mod releases;
mod repositories;
mod schedule;
mod selection;
mod sqlite;
mod techniques;
mod tombstones;

use std::collections::BTreeMap;

pub(crate) use accounts::{AccountStore, Recorded};
pub(crate) use actors::{ActorStore, Crediting, Named, Outdated, People, ToCheck};
pub(crate) use attachments::{AttachmentCopy, AttachmentStore};
pub(crate) use capabilities::{CapabilityStore, Lowered, Probed, Scope, Source};
pub(crate) use config::{ConfigKeys, ConfigStore, KnownNamespace, NamespaceOf};
pub(crate) use deletions::{DeletionStore, HeldAttachment, Withdrawn};
pub(crate) use gaps::{Gap, GapStore};
pub(crate) use lfs::{LfsMonth, LfsStore};
pub(crate) use milestones::{MilestoneStore, UnknownMilestone};
pub(crate) use not_provisioned::{NotProvisioned, NotProvisionedReason, NotProvisionedStore};
pub(crate) use objects::{CopyRecord, ObjectRecord, ObjectStore, Queued, RecordedCopy, Work};
pub(crate) use orphans::{Orphan, OrphanReason, OrphanStore};
pub(crate) use pacing::PacingStore;
pub(crate) use pending::{Creating, Earlier, Pending, PendingStore};
pub(crate) use references::{DELETED, Dependency, MOVED, ReferenceStore, Uses, WAITING};
pub(crate) use refs::{Intent, RefStore, RefusedRef, SourceRefs};
pub(crate) use rejections::{Keys, Rejection, RejectionStore};
pub(crate) use relations::{Place, RelationStore};
pub(crate) use releases::{Cause, Leaving, ReleaseStore};
pub(crate) use repositories::{Authority, Lookup, Replica, RepositoryStore, StopReason};
pub(crate) use schedule::ScheduleStore;
pub(crate) use selection::SelectionStore;
pub(crate) use sqlite::Sqlite;
pub(crate) use techniques::{RecordedProof, RecordedTechnique, TechniqueStore, capability_of};
pub(crate) use tombstones::{LiveIssue, Tombstone, TombstoneStore};

pub(crate) type Result<T> = std::result::Result<T, rusqlite::Error>;

/// Ref names and the commit or tag object each points at.
pub(crate) type Refs = BTreeMap<String, String>;

/// A destination, by its sync's key and its own (ST-20).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct DestinationId {
    pub(crate) sync: String,
    pub(crate) destination: String,
}

/// The whole sync state: every table group.
pub(crate) trait Store:
    ConfigStore
    + AccountStore
    + RepositoryStore
    + RefStore
    + OrphanStore
    + ObjectStore
    + ActorStore
    + GapStore
    + MilestoneStore
    + ReleaseStore
    + ReferenceStore
    + AttachmentStore
    + RelationStore
    + PacingStore
    + ScheduleStore
    + SelectionStore
    + CapabilityStore
    + TechniqueStore
    + RejectionStore
    + NotProvisionedStore
    + LfsStore
    + TombstoneStore
    + DeletionStore
    + PendingStore
{
}

impl<T> Store for T where
    T: ConfigStore
        + AccountStore
        + RepositoryStore
        + RefStore
        + OrphanStore
        + ObjectStore
        + ActorStore
        + GapStore
        + MilestoneStore
        + ReleaseStore
        + ReferenceStore
        + AttachmentStore
        + RelationStore
        + PacingStore
        + ScheduleStore
        + SelectionStore
        + CapabilityStore
        + TechniqueStore
        + RejectionStore
        + NotProvisionedStore
        + LfsStore
        + TombstoneStore
        + DeletionStore
        + PendingStore
{
}
