// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Removing a copy from a replica: a delete, whose copy is forgotten only once the destination
//! confirms it, by its answer or by a `not_found` whose replica reads (ENG-75, ADR 0013).
//!
//! A destination may refuse one. The copy of an object the source no longer has is set aside
//! then, as a refused write is, and stays `pending-delete` until what the refusal depended on
//! changes or a person asks again (ENG-78, ADR 0015).

use std::collections::BTreeSet;

use strait_sdk::model::{MilestoneState, ObjectKind, Origin};
use strait_sdk::protocol::{
    Action, CopyKey, Outcome, ReplicaAsset, ReplicaAttachment, ReplicaComment, ReplicaLabel,
    ReplicaMilestone, ReplicaObject, ReplicaRelease, WriteItem,
};

use super::attachments::logged;
use super::drift::Access;
use super::rejections::{Class, Sorted, Subject, class};
use super::{Destination, Run, write_one};
use crate::Error;
use crate::store::{DeletionStore, ObjectStore, Queued, Rejection, RejectionStore, Replica};

/// A copy to remove, inside a replica.
pub(super) struct Removal<'a> {
    pub(super) origin: &'a Origin,
    pub(super) repository: &'a Origin,
    pub(super) replica: &'a Replica,
    pub(super) copy: &'a CopyKey,
    /// For an attachment, the copy that holds it. For an asset, its release's copy; none once that
    /// is gone, or the asset is there no more: only what a forge keeps apart is left to remove
    /// (GL-33).
    pub(super) parent: Option<&'a CopyKey>,
    /// For an attachment, the kind of the object whose copy holds it, its `parent`; none where
    /// its repository does.
    pub(super) holder: Option<ObjectKind>,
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
    /// Its replica is `disconnected` or `missing` now, or moved.
    ReplicaLost,
}

/// What a delete of a copy came to, before anything is decided of a failure.
enum Answered {
    /// It is there no more, and forgotten.
    Gone,
    /// It wasn't asked for, or the replica's access isn't known, which is logged.
    Unknown,
    ReplicaLost,
    /// `forge` tells whether the forge answered other requests before it.
    Failed {
        outcome: Outcome,
        forge: bool,
    },
}

/// What became of the copy of an object the source no longer has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Withdrawal {
    /// It is there no more, and forgotten.
    Gone,
    /// It is tried again next cycle.
    Waits,
    /// It stays, and nothing waits for it: the destination refused to remove it, which is set
    /// aside, or takes no write of its kind, or it is kept for native objects (ENG-74).
    Stays,
    /// Its replica is `disconnected` or `missing` now, or moved.
    ReplicaLost,
}

/// What a refused removal has for a source fingerprint in its record (ST-8): its object has
/// none any more.
pub(super) const WITHDRAWN: &str = "withdrawn";

/// The same for a refused write to the copy of such an object that is kept instead (ENG-74).
pub(super) const KEPT: &str = "kept";

/// Whether a rejection is of a copy whose object the source no longer has, which no queue holds.
pub(super) fn of_withdrawn(rejection: &Rejection) -> bool {
    [WITHDRAWN, KEPT].contains(&rejection.keys.source_fingerprint.as_str())
}

impl Run<'_> {
    /// Withdraws the objects of `kind` the state holds of a repository whose listing, read
    /// whole, has the keys `listed` alone, those it couldn't read among them: the source no
    /// longer has the others (ENG-73, ENG-74).
    pub(super) fn withdraw_unlisted(
        &mut self,
        repository: &Origin,
        kind: ObjectKind,
        listed: &BTreeSet<String>,
    ) -> Result<(), Error> {
        let withdrawn = self.store.withdraw_unlisted(repository, kind, listed)?;
        if withdrawn > 0 {
            tracing::info!(
                repository = %repository.key,
                kind = %kind,
                withdrawn,
                "the source no longer has these objects: their copies are to go"
            );
        }
        Ok(())
    }

    /// Whether nothing is left to do for a queued object that this pass's listing of its
    /// repository lacks: another queue's listing withdrew it since it was queued, and it has no
    /// copy, which would go next cycle. One that isn't withdrawn was recorded since the listing,
    /// by another sync of the same source, and waits for the next one.
    pub(super) fn gone_with_no_copy(&self, queued: &Queued) -> Result<bool, Error> {
        let withdrawn = self.store.fingerprint(&queued.origin)?.is_none();
        Ok(withdrawn && queued.copy.is_none())
    }

    /// Removes one copy from its replica, and forgets it once it is gone. What a refusal comes to
    /// is the caller's to say.
    pub(super) async fn remove(
        &mut self,
        destination: &Destination,
        removal: Removal<'_>,
    ) -> Result<Removed, Error> {
        let outcome = match self.delete(destination, &removal).await? {
            Answered::Gone => return Ok(Removed::Gone),
            Answered::Unknown => return Ok(Removed::Waits),
            Answered::ReplicaLost => return Ok(Removed::ReplicaLost),
            Answered::Failed { outcome, .. } => outcome,
        };
        if matches!(class(&outcome), Class::Rejected | Class::Capability { .. }) {
            return Ok(Removed::Refused(outcome));
        }
        let origin = removal.origin;
        tracing::warn!(
            object = %origin.key,
            kind = %origin.kind,
            destination = %destination.id.destination,
            "the copy wasn't removed, which is tried again next cycle: {outcome}"
        );
        self.failure();
        Ok(Removed::Waits)
    }

    /// Whether the removal of a copy is set aside: the destination refused it, and nothing the
    /// refusal depended on changed since (ENG-28, ENG-78).
    pub(super) fn removal_set_aside(
        &mut self,
        destination: &Destination,
        (origin, repository, replica): (&Origin, &Origin, &Replica),
    ) -> Result<bool, Error> {
        let Some(rejection) = self.store.rejection(origin, &destination.id)? else {
            return Ok(false);
        };
        Ok(!self.retried(destination, repository, replica, &rejection, WITHDRAWN)?)
    }

    /// Removes the copy of an object its source no longer has, unless that is set aside. What
    /// the destination answers is sorted as for a write (ENG-77): a refusal sets the removal
    /// aside, with its record, and the row stays, so that the copy is never taken for a native
    /// object.
    pub(super) async fn remove_withdrawn(
        &mut self,
        destination: &Destination,
        removal: Removal<'_>,
    ) -> Result<Withdrawal, Error> {
        let Removal {
            origin,
            repository,
            replica,
            ..
        } = removal;
        if self.removal_set_aside(destination, (origin, repository, replica))? {
            return Ok(Withdrawal::Stays);
        }
        // A kind the destination refused waits, unasked, until a probe or `strait retry` lifts
        // that (ENG-37, ENG-38).
        if self.lowered(destination, Some(&replica.key.key), origin.kind.as_str())? {
            // Nor does anything wait for an attachment to be written there (GL-32).
            return Ok(match origin.kind {
                ObjectKind::Attachment => Withdrawal::Stays,
                _ => Withdrawal::Waits,
            });
        }
        let answered = self.delete(destination, &removal).await?;
        self.withdrawal(destination, &removal, answered).await
    }

    /// What a call on the copy of an object its source no longer has came to, which failed with
    /// `outcome`, as its removal would have: one that isn't there is gone.
    pub(super) async fn failed_withdrawal(
        &mut self,
        destination: &Destination,
        removal: &Removal<'_>,
        (outcome, forge): (Outcome, bool),
    ) -> Result<Withdrawal, Error> {
        let failed = (Some(outcome), forge);
        let answered = self.confirm(destination, removal, failed).await?;
        self.withdrawal(destination, removal, answered).await
    }

    async fn withdrawal(
        &mut self,
        destination: &Destination,
        removal: &Removal<'_>,
        answered: Answered,
    ) -> Result<Withdrawal, Error> {
        let origin = removal.origin;
        let (outcome, forge) = match answered {
            Answered::Gone => {
                self.store.forget_unavailable(origin, &destination.id)?;
                // An attachment's key there may open the file to whoever has it: no entry names it.
                let named = origin.kind != ObjectKind::Attachment;
                let key = named.then(|| removal.copy.key.clone());
                self.clear_rejection(&destination.id, origin, key)?;
                return Ok(Withdrawal::Gone);
            }
            Answered::Unknown => return Ok(Withdrawal::Waits),
            Answered::ReplicaLost => return Ok(Withdrawal::ReplicaLost),
            Answered::Failed { outcome, forge } => (outcome, forge),
        };
        let subject = Subject {
            origin,
            repository: removal.repository,
            replica: removal.replica,
            copy: Some(&removal.copy.key),
            mask: &[],
            source_fingerprint: WITHDRAWN,
            capability: origin.kind.as_str(),
            stands_in: false,
        };
        let sorted = self.sort(destination, &subject, &outcome, forge).await?;
        Ok(match sorted {
            Sorted::Waits => Withdrawal::Waits,
            Sorted::Rejected => Withdrawal::Stays,
            Sorted::ReplicaLost => Withdrawal::ReplicaLost,
        })
    }

    async fn delete(
        &mut self,
        destination: &Destination,
        removal: &Removal<'_>,
    ) -> Result<Answered, Error> {
        // An archived replica is unarchived first, once a batch (ENG-25).
        if !self.ready(destination).await? {
            return Ok(Answered::Unknown);
        }
        let item = WriteItem {
            action: Action::Delete,
            replica: Some(removal.replica.key.clone()),
            copy: Some(removal.copy.clone()),
            parent: removal.parent.cloned(),
            object: nothing_of(removal.origin.kind, removal.holder),
            mask: Vec::new(),
        };
        let forge = self.answers(&destination.connected);
        let written = write_one(&destination.connected, item).await;
        let outcome = self.settle(&destination.connected, written)?.err();
        self.confirm(destination, removal, (outcome, forge)).await
    }

    /// Forgets a copy once the destination confirmed that it is gone: it answered so, or that
    /// there is no such copy in a replica that reads (ENG-75).
    async fn confirm(
        &mut self,
        destination: &Destination,
        removal: &Removal<'_>,
        (outcome, forge): (Option<Outcome>, bool),
    ) -> Result<Answered, Error> {
        let origin = removal.origin;
        let outcome = match outcome {
            Some(outcome) if matches!(class(&outcome), Class::Repository) => {
                // Gone, or its replica with it: the access check tells which (ENG-32).
                let access = self
                    .check_access(destination, removal.repository, removal.replica)
                    .await?;
                match access {
                    Access::Readable if outcome == Outcome::NotFound => None,
                    Access::Readable => Some(outcome),
                    Access::Lost => return Ok(Answered::ReplicaLost),
                    // Another repository has no such copy: that says nothing of this one.
                    Access::Moved => {
                        self.left_behind(destination, removal.repository);
                        return Ok(Answered::ReplicaLost);
                    }
                    // Logged and counted by the check.
                    Access::Unknown => return Ok(Answered::Unknown),
                }
            }
            outcome => outcome,
        };
        if let Some(outcome) = outcome {
            return Ok(Answered::Failed { outcome, forge });
        }
        self.store.forget_copy(origin, &destination.id)?;
        tracing::info!(
            object = logged(origin),
            kind = %origin.kind,
            destination = %destination.id.destination,
            "removed the copy"
        );
        Ok(Answered::Gone)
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

/// The object a delete names, of which it says the kind alone, and what holds an attachment.
fn nothing_of(kind: ObjectKind, holder: Option<ObjectKind>) -> ReplicaObject {
    match kind {
        ObjectKind::Label => ReplicaObject::Label(ReplicaLabel {
            name: String::new(),
            color: String::new(),
            description: String::new(),
        }),
        ObjectKind::Milestone => ReplicaObject::Milestone(ReplicaMilestone {
            title: String::new(),
            description: String::new(),
            state: MilestoneState::Open,
            due: None,
        }),
        ObjectKind::Comment => ReplicaObject::Comment(ReplicaComment {
            body: String::new(),
            created_at: None,
        }),
        ObjectKind::Attachment => ReplicaObject::Attachment(ReplicaAttachment {
            name: String::new(),
            held_by: holder,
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
        kind @ (ObjectKind::Repository | ObjectKind::Issue | ObjectKind::Relation) => {
            unreachable!("no {kind} is removed so")
        }
    }
}
