// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a copy's rendering used of other objects: its render dependencies (ST-10), and the
//! lookups that resolve what a source text names (ENG-43).
//!
//! Each dependency is recorded with what it came to when the copy was rendered. A copy is
//! behind once one comes to something else (ENG-54): that is read from the state as it is,
//! so no change that reaches the state can be missed, whichever step made it and whatever
//! cut that step short.

use strait_sdk::model::{Origin, Relation};

use super::{DestinationId, Named, Result};
use crate::address::Repository;

/// Something a rendering used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Dependency {
    /// The repository a full name in a text leads to on a source instance, and its full name
    /// now: a link form names it.
    Repository { instance: String, name: String },
    /// The path of a repository's replica on the copy's destination.
    Path { repository: Origin },
    /// The issue at a number of a repository, where the state knows none.
    Number { repository: Origin, number: u64 },
    /// An object's copy on the copy's destination: for an issue, the number it holds, or that
    /// the source transferred it, or deleted it with no copy there; for any other, its key.
    Copy { origin: Origin },
    /// The copy of a milestone that takes no issue now, being closed on a destination that takes
    /// none in a closed one: `closed` as long as it isn't known to be open, then its key (GL-37).
    OpenMilestone { origin: Origin },
    /// The copy, on the copy's destination, of the release a repository has on a tag, given by
    /// its full ref name: its key.
    Release { repository: Origin, tag: String },
    /// Where an issue a relation names is on the source, its repository's full name and its
    /// number: a link form holds both (ENG-49).
    Place { issue: Origin },
    /// The copy of an attachment that the object's own copy holds, or its replica: its URL
    /// there.
    Attachment { origin: Origin },
}

/// What one rendering used: recorded with the copy it made.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Uses {
    /// The full name of the object's own repository on the source, where its text or its
    /// header holds it.
    pub(crate) source_name: Option<String>,
    /// Each dependency, with what it came to. One recorded twice counts once.
    pub(crate) dependencies: Vec<(Dependency, Option<String>)>,
    /// Whom the copy's header names, as it names them (ENG-47).
    pub(crate) actors: Vec<Named>,
    /// The relations an issue's copy shows, which are the copies of those relations (ST-9).
    pub(crate) relations: Vec<Relation>,
}

/// What a copy records for a dependency on an attachment that is still to be uploaded: nothing
/// a dependency ever comes to, so that the copy is behind until it is.
pub(crate) const WAITING: &str = "waiting";

/// What a dependency on an issue comes to once the source deleted it and no copy of it is on
/// the destination.
pub(crate) const DELETED: &str = "deleted";

/// What a dependency on an issue comes to once the source transferred it: its successor stands
/// for it, a dependency of its own.
pub(crate) const MOVED: &str = "moved";

pub(crate) trait ReferenceStore {
    /// What a dependency of the copy of `object` on `destination` comes to now, as [`Uses`]
    /// records it: none where there is no such repository, replica, issue or copy.
    fn current(
        &self,
        dependency: &Dependency,
        object: &Origin,
        destination: &DestinationId,
    ) -> Result<Option<String>>;

    /// The repository a full name leads to on a source instance, case ignored: the one that
    /// has it, or else the last one that had it, which the forge redirects it to.
    fn repository_named(&self, instance: &str, name: &str) -> Result<Option<Repository>>;

    /// The issue at `number` of a repository, if the state knows one.
    fn issue_numbered(&self, repository: &Origin, number: u64) -> Result<Option<Origin>>;
}
