// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Objects other than repositories: the cursors their reads advance, their rows with the
//! Actors they credit, and their copies on each destination (ST-5 to ST-7, ST-14).

use jiff::Timestamp;
use strait_sdk::model::{Actor, ObjectKind, Origin};
use strait_sdk::protocol::{CopyKey, Cursor, KnownCount, ReplicaKey};

use super::{DestinationId, Result, Uses};

/// What the state records of a source object besides its origin: its repository, its
/// number, the object it lives on, its source fingerprint and the Actors it credits, never
/// its text (ST-5, ST-6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ObjectRecord<'a> {
    pub(crate) origin: &'a Origin,
    pub(crate) repository: &'a Origin,
    /// An issue's or a milestone's number; for a comment, its issue's, which a read of it
    /// needs (ST-6). A label, a release and an asset have none.
    pub(crate) number: Option<u64>,
    /// For a comment, the issue it is on; for an asset, its release.
    pub(crate) parent: Option<&'a Origin>,
    /// For a release, its tag, by its full ref name; for an asset, its release's.
    pub(crate) tag: Option<&'a str>,
    /// For a comment, when the source created it: an issue's comments queue in that order. For
    /// a release, when it was published.
    pub(crate) created_at: Option<Timestamp>,
    pub(crate) fingerprint: &'a str,
    /// Each Actor the object credits, and the role it credits them in: `author`,
    /// `assignee`, `closed_by`.
    pub(crate) actors: Vec<(&'a Actor, &'static str)>,
}

/// Why a copy is to be written, which says when (ENG-7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Work {
    /// It doesn't hold what the source does.
    Changes,
    /// It holds it, and names an Actor as they were: they were renamed, or their account is gone
    /// (ENG-56).
    Attribution,
    /// It holds it, and only renders otherwise now: by another rendering version, or because
    /// something else its rendering used changed. The gradual queue takes it, below every other
    /// work (ENG-7, ENG-53, ENG-54).
    Gradual,
}

/// An object whose copy on a destination is missing or behind: its source fingerprint
/// differs from the one the copy was written from, or the copy would render otherwise now
/// (ENG-22).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Queued {
    pub(crate) origin: Origin,
    /// As recorded: none for a label, a release or an asset.
    pub(crate) number: Option<u64>,
    /// For a comment, the key of the issue it is on, on the same instance; for an asset, that
    /// of its release.
    pub(crate) parent: Option<String>,
    /// For a release, its tag, by its full ref name; for an asset, its release's.
    pub(crate) tag: Option<String>,
    pub(crate) fingerprint: String,
    pub(crate) copy: Option<RecordedCopy>,
    /// For an issue with no copy there, whether it left its number free (see `GapStore`).
    pub(crate) gap: bool,
    pub(crate) work: Work,
    /// Whether rewriting the copy's header alone may do what `work` says: this rendering version
    /// laid it out, and, for gradual work, nothing its rendering used changed but the name of its
    /// repository (ENG-55).
    pub(crate) header_alone: bool,
    /// The full name of its repository that the copy holds, where it isn't the one the source
    /// has now.
    pub(crate) former_name: Option<String>,
}

/// An object's copy on one destination, as the state records it (ST-6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecordedCopy {
    pub(crate) key: CopyKey,
    pub(crate) written_fingerprint: Option<String>,
    /// The fields the written fingerprint covers: what a read before write compares
    /// (ENG-29).
    pub(crate) field_mask: Vec<String>,
    /// Whether it is the stub standing in for an issue the destination refused (ENG-81).
    pub(crate) rejection_stub: bool,
    /// Whether an update of it was sent, or its create found, and nothing says what it holds
    /// (ENG-84).
    pub(crate) writing: bool,
    /// For a milestone, whether it is closed there; none where nothing says.
    pub(crate) closed: Option<bool>,
}

/// A copy to record, after a write or a check that found it as Strait renders it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CopyRecord<'a> {
    /// The destination instance and the repository replica the copy is in.
    pub(crate) instance: &'a str,
    pub(crate) replica: &'a ReplicaKey,
    pub(crate) copy: &'a CopyKey,
    /// None for a write left unfinished, which queues the copy again (ENG-83).
    pub(crate) written_fingerprint: Option<&'a str>,
    /// The fields the written fingerprint covers, comma-separated.
    pub(crate) field_mask: String,
    pub(crate) source_fingerprint: &'a str,
    pub(crate) rendering_version: u64,
    /// Whether it is the stub standing in for an issue the destination refused, which stays
    /// queued until the issue itself is written (ENG-81).
    pub(crate) rejection_stub: bool,
    /// Whether its header block alone was rewritten: what the rest of it used stays, and of
    /// `uses` only the Actors and the repository's name count, where it has one (ENG-55).
    pub(crate) header_alone: bool,
    /// For a milestone, whether the write left it closed; none where nothing says.
    pub(crate) closed: Option<bool>,
    /// What its rendering used, which replaces what the last one did (ST-10).
    pub(crate) uses: &'a Uses,
}

pub(crate) trait ObjectStore {
    /// A source connector's cursor, one per (source instance, scope, object kind) (ST-14).
    fn cursor(&self, instance: &str, scope: &str, kind: ObjectKind) -> Result<Option<Cursor>>;
    fn set_cursor(
        &mut self,
        instance: &str,
        scope: &str,
        kind: ObjectKind,
        cursor: &Cursor,
    ) -> Result<()>;
    /// The cursor of a sync's detection over a source namespace, by its login. Each sync has
    /// its own: what another read says nothing of what this one has yet to (ENG-19, ST-14).
    fn detection_cursor(&self, sync: &str, instance: &str, login: &str) -> Result<Option<Cursor>>;
    fn set_detection_cursor(
        &mut self,
        sync: &str,
        instance: &str,
        login: &str,
        cursor: &Cursor,
    ) -> Result<()>;

    /// How many objects of each kind the state holds as its source's per repository of a source
    /// instance, no tombstone nor anything withdrawn among them: what `detect` compares the
    /// source's counts with (ENG-16).
    fn known(&self, instance: &str) -> Result<Vec<KnownCount>>;
    /// An object's recorded source fingerprint.
    fn fingerprint(&self, origin: &Origin) -> Result<Option<String>>;
    /// Records an object as read: its row, its Actors and the index from each Actor to it,
    /// in one transaction. An Actor no object credits any more leaves the state. An object read
    /// is no tombstone any more, nor withdrawn.
    fn record_object(&mut self, record: &ObjectRecord<'_>, at: Timestamp) -> Result<()>;
    /// Records when each of these issues was last updated, in one transaction, and nothing for
    /// one the state doesn't hold.
    fn record_stamps(&mut self, stamps: &[(&Origin, Timestamp)]) -> Result<()>;
    /// The objects of `kind` in a repository whose copy on a destination is missing,
    /// behind, unfinished or a rejection stub, by number, then by when the source created
    /// them, then in the order they were first recorded: a comment's number is its issue's,
    /// so an issue's comments queue in the order the source created them, whatever pass
    /// recorded each (ENG-22, ENG-83). Labels, which have no number, queue in the order
    /// first recorded. An issue that left a gap there as deleted isn't queued, nor are its
    /// comments (ENG-92). Releases queue in the order they were published, and nothing
    /// withdrawn does.
    fn queue(
        &self,
        repository: &Origin,
        kind: ObjectKind,
        destination: &DestinationId,
        rendering_version: u64,
    ) -> Result<Vec<Queued>>;
    /// Whether a repository has gradual work on a destination: a copy, of any kind, that
    /// `queue` would answer as such.
    fn has_gradual(
        &self,
        repository: &Origin,
        destination: &DestinationId,
        rendering_version: u64,
    ) -> Result<bool>;
    /// An object's copy on a destination, if the state records one.
    fn copy(&self, origin: &Origin, destination: &DestinationId) -> Result<Option<RecordedCopy>>;
    /// The highest number an issue copy the state records holds in a repository's replica
    /// on a destination. Forgejo gives numbers in creation order and never twice, so a
    /// create that lands further on skipped numbers objects Strait didn't write took
    /// (ENG-33).
    fn highest_number(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<Option<u64>>;
    /// Forgets the copies of an issue's comments on a destination: its copy was deleted
    /// there, and its comments with it, so they queue to be created again under the copy
    /// that replaces it (ENG-32).
    fn forget_comment_copies(&mut self, issue: &Origin, destination: &DestinationId) -> Result<()>;
    /// Forgets an object's copy on a destination: it was deleted there, and the destination
    /// refused to take it again (ENG-32, ENG-78), or Strait removed it (ENG-75, ENG-76).
    fn forget_copy(&mut self, origin: &Origin, destination: &DestinationId) -> Result<()>;
    /// Records an object's copy on a destination, replacing what was recorded. An issue's
    /// closes the gap it left there.
    fn record_copy(
        &mut self,
        origin: &Origin,
        destination: &DestinationId,
        record: &CopyRecord<'_>,
    ) -> Result<()>;
}
