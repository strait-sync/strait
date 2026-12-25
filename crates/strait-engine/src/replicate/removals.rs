// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Removing a copy from a replica: a delete, whose copy is forgotten only once the destination
//! confirms it, by its answer or by a `not_found` whose replica reads (ADR 0013).

use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{
    Action, CopyKey, Outcome, ReplicaAsset, ReplicaComment, ReplicaObject, ReplicaRelease,
    WriteItem,
};

use super::drift::Access;
use super::rejections::{Class, class};
use super::{Destination, Run, write_one};
use crate::Error;
use crate::store::{ObjectStore, Replica};

/// A copy to remove, inside a replica.
pub(super) struct Removal<'a> {
    pub(super) origin: &'a Origin,
    pub(super) repository: &'a Origin,
    pub(super) replica: &'a Replica,
    pub(super) copy: &'a CopyKey,
    /// For an asset, its release's copy; none once that is gone, or the asset is there no
    /// more: only what a forge keeps apart is left to remove (GL-33).
    pub(super) parent: Option<&'a CopyKey>,
}

/// What became of a removal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Removed {
    /// It is there no more, and forgotten.
    Gone,
    /// The destination couldn't be reached, or can't take it yet, which is logged: it is tried
    /// again next cycle.
    Waits,
    /// The destination refuses it.
    Refused(Outcome),
    /// Its replica is `disconnected` or `missing` now.
    ReplicaLost,
}

impl Run<'_> {
    /// Removes one copy from its replica, and forgets it once it is gone.
    pub(super) async fn remove(
        &mut self,
        destination: &Destination,
        removal: Removal<'_>,
    ) -> Result<Removed, Error> {
        let origin = removal.origin;
        // An archived replica is unarchived first, once a batch (ENG-25).
        if !self.ready(destination).await? {
            return Ok(Removed::Waits);
        }
        let item = WriteItem {
            action: Action::Delete,
            replica: Some(removal.replica.key.clone()),
            copy: Some(removal.copy.clone()),
            parent: removal.parent.cloned(),
            object: nothing_of(origin.kind),
            mask: Vec::new(),
        };
        let written = write_one(&destination.connected, item).await;
        let outcome = match self.settle(&destination.connected, written)? {
            Ok(_) => None,
            Err(outcome) if matches!(class(&outcome), Class::Repository) => {
                // Gone, or its replica with it: the access check tells which (ENG-32).
                let access = self
                    .check_access(destination, removal.repository, removal.replica)
                    .await?;
                match access {
                    Access::Readable if outcome == Outcome::NotFound => None,
                    Access::Readable => Some(outcome),
                    Access::Lost => return Ok(Removed::ReplicaLost),
                    // Logged and counted by the check.
                    Access::Unknown => return Ok(Removed::Waits),
                }
            }
            Err(outcome) => Some(outcome),
        };
        let Some(outcome) = outcome else {
            self.store.forget_copy(origin, &destination.id)?;
            tracing::info!(
                object = %origin.key,
                kind = %origin.kind,
                destination = %destination.id.destination,
                "removed the copy"
            );
            return Ok(Removed::Gone);
        };
        if matches!(class(&outcome), Class::Rejected | Class::Capability { .. }) {
            return Ok(Removed::Refused(outcome));
        }
        tracing::warn!(
            object = %origin.key,
            kind = %origin.kind,
            destination = %destination.id.destination,
            "the copy wasn't removed, which is tried again next cycle: {outcome}"
        );
        self.failure();
        Ok(Removed::Waits)
    }
}

impl Run<'_> {
    /// Logs and counts a copy the destination refused to remove: it stays, and its removal is
    /// asked for again next cycle.
    pub(super) fn refused_removal(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        outcome: &Outcome,
    ) {
        tracing::warn!(
            object = %origin.key,
            kind = %origin.kind,
            destination = %destination.id.destination,
            "the destination refused to remove the copy, which is tried again next cycle: \
             {outcome}"
        );
        self.failure();
    }
}

/// The object a delete names, of which it says the kind alone.
fn nothing_of(kind: ObjectKind) -> ReplicaObject {
    match kind {
        ObjectKind::Comment => ReplicaObject::Comment(ReplicaComment {
            body: String::new(),
            created_at: None,
        }),
        ObjectKind::Asset => ReplicaObject::Asset(ReplicaAsset {
            name: String::new(),
            label: None,
            url: None,
        }),
        ObjectKind::Release => ReplicaObject::Release(ReplicaRelease {
            tag: String::new(),
            name: String::new(),
            body: String::new(),
            prerelease: false,
            published_at: None,
            latest: None,
        }),
        kind => unreachable!("no {kind} is removed yet"),
    }
}
