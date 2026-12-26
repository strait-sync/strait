// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Actors that synced objects credit: who they are now, when each is to be checked, and
//! which copies still name them as they were (ST-11, ST-22).
//!
//! Each Actor has a revision, one more each time its login or its kind changes, whatever read
//! found it. A copy records the revision of each Actor its header names, and is behind once an
//! Actor it credits has a later one: no login is kept with a copy, so that reducing an Actor to
//! its id leaves nothing of the login in the state.

use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use strait_sdk::model::{Actor, ActorKind, Origin};
use strait_sdk::protocol::Cursor;

use super::{DestinationId, Result};

/// An Actor as a header names them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Named {
    pub(crate) id: u64,
    pub(crate) login: String,
    pub(crate) kind: ActorKind,
}

impl From<&Actor> for Named {
    fn from(actor: &Actor) -> Self {
        Named {
            id: actor.id,
            login: actor.login.clone(),
            kind: actor.kind,
        }
    }
}

/// Whom an object credits, as the state knows them now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct People {
    pub(crate) author: Named,
    /// In the order the source gives them.
    pub(crate) assignees: Vec<Named>,
    pub(crate) closed_by: Option<Named>,
}

/// The Actors a check asks for, by their ids, in ascending order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ToCheck {
    pub(crate) ids: Vec<u64>,
    /// Those of them that the last check left out, or couldn't read: what became of them before
    /// it counts too.
    pub(crate) afresh: Vec<u64>,
}

/// An object crediting an Actor, and what a read of it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Crediting {
    pub(crate) origin: Origin,
    /// What it credits them as (ST-6).
    pub(crate) role: String,
    /// The key of its repository, on the same instance.
    pub(crate) repository: String,
    /// An issue's number; for a comment, its issue's.
    pub(crate) number: Option<u64>,
    /// For a comment, the key of the issue it is on.
    pub(crate) parent: Option<String>,
}

/// The copies of one repository's objects on a destination that name an Actor as they were.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Outdated {
    /// How many, but for those the destination refused, which wait for something else to change
    /// (ENG-78).
    pub(crate) copies: u64,
    /// When the change that has waited longest was found; none where all were refused.
    pub(crate) since: Option<Timestamp>,
}

pub(crate) trait ActorStore {
    /// The cursor of a source instance's Actor check (ST-14).
    fn actors_cursor(&self, instance: &str) -> Result<Option<Cursor>>;
    fn set_actors_cursor(&mut self, instance: &str, cursor: Option<&Cursor>) -> Result<()>;

    /// The Actors a check at `now` asks for: those any object credits, but for the ghosts, and
    /// for those set to be checked later.
    fn actors_to_check(&self, instance: &str, now: Timestamp) -> Result<ToCheck>;
    /// Records Actors as their source has them now, and returns those whose login or kind
    /// changed: each copy crediting one is behind from then on.
    fn record_actors(&mut self, found: &[&Actor], at: Timestamp) -> Result<Vec<u64>>;
    /// Records that the source still has an Actor, as they were.
    fn record_unchanged(&mut self, instance: &str, actor: u64) -> Result<()>;
    /// Records that a check found no account of an Actor any more: an object crediting them is
    /// to say what became of it.
    fn record_missing(&mut self, instance: &str, actor: u64, at: Timestamp) -> Result<()>;
    /// The Actors with no account any more whose objects haven't said yet what became of it.
    fn missing_actors(&self, instance: &str) -> Result<Vec<u64>>;
    /// Records that an Actor's account is gone and its objects went to `ghost`: every copy
    /// crediting them is behind, their login leaves the state, and they aren't checked any more.
    fn record_ghost(&mut self, instance: &str, actor: u64, at: Timestamp) -> Result<()>;
    /// Has an Actor left out of the checks until `after`, and asked for afresh then: their
    /// account is gone, and their objects still credit them, or it couldn't be read.
    fn check_actor_after(&mut self, instance: &str, actor: u64, after: Timestamp) -> Result<()>;

    /// Records that the object [`ActorStore::crediting`] gave for an Actor couldn't be read: it
    /// gives another one next.
    fn record_unread(&mut self, instance: &str, actor: u64) -> Result<()>;

    /// The objects crediting an Actor, found through the Actor-id index alone (ST-22, ST-A2).
    fn credited(&self, instance: &str, actor: u64) -> Result<Vec<Origin>>;
    /// An object crediting an Actor in one of `repositories`, by their keys: one they are the
    /// author of, if there is one, since a source may drop an assignee whose account is gone. Once
    /// one couldn't be read, one of another repository, then the next of each: what keeps an
    /// object from being read often keeps its repository's others from it too.
    fn crediting(
        &self,
        instance: &str,
        actor: u64,
        repositories: &BTreeSet<&str>,
    ) -> Result<Option<Crediting>>;
    /// Whom an object credits, as they are now; none when the state holds no author for it.
    fn people(&self, object: &Origin) -> Result<Option<People>>;
    /// The copies of a source instance's objects that hold what the source does and name an
    /// Actor as they were, on a destination, by their repository's key: found from the Actors
    /// that changed, through the Actor-id index (ST-22).
    fn outdated(
        &self,
        instance: &str,
        destination: &DestinationId,
    ) -> Result<BTreeMap<String, Outdated>>;
}
