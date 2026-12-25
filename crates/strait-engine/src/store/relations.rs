// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Relations between issues, rows of their own beside the issues they name (ST-9). A copy of
//! one is the line an issue's copy shows of it, recorded with that copy: a copy that shows
//! other relations than the state holds for its issue is behind, as one the source changed
//! (ENG-52).

use strait_sdk::model::{Origin, Relation};
use strait_sdk::protocol::{IssueRelations, RepositoryPath};

use super::Result;

/// Where an issue is on its source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) repository: Origin,
    /// Its repository's path on the source now.
    pub(crate) path: RepositoryPath,
    pub(crate) number: u64,
}

pub(crate) trait RelationStore {
    /// Records the relations `sync` read from an issue's side, whole, in one transaction: what
    /// the state holds of its reads on that side and `read` doesn't is gone, and what the issue
    /// at the other end alone says of it stays (GH-19). What another sync read, with a token
    /// that may see more or less, is that sync's.
    fn record_relations(&mut self, sync: &str, read: &IssueRelations) -> Result<()>;

    /// Drops every relation a deleted issue is an end of, for every sync (ENG-21).
    fn drop_relations(&mut self, issue: &Origin) -> Result<()>;

    /// The relations an issue shows on the destinations of `sync`, by kind, then by their ends'
    /// keys: each one that sync read and it is an end of, but that another issue is a duplicate
    /// of it (ENG-49).
    fn relations_shown(&self, sync: &str, issue: &Origin) -> Result<Vec<Relation>>;

    /// Where an issue is, if the state holds it or a relation it records names it.
    fn place(&self, issue: &Origin) -> Result<Option<Place>>;
}
