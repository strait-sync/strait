// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What goes from a replica because the source no longer has it, or because nothing there needs
//! it any more: comments' copies, and those of the attachments no text embeds (ENG-73, ADR
//! 0013). A release's go with its other changes (see `releases`), and a label or a milestone may
//! be kept for native objects (see `kept`).

use std::collections::BTreeSet;

use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::CopyKey;

use super::removals::{Removal, Withdrawal};
use super::{Destination, Run};
use crate::Error;
use crate::store::{DeletionStore, HeldAttachment, ObjectStore, Replica, RepositoryStore};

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

    /// Removes the copies of a repository's comments that their source no longer has: deleted
    /// there, or gone with their issue, whatever became of the issue's own copy; native comments
    /// stay (ENG-69, ENG-71, ENG-73). Returns whether each is gone, or set aside, and none once
    /// the replica takes no more writes.
    pub(super) async fn remove_withdrawn_comments(
        &mut self,
        destination: &Destination,
        repository: &Origin,
        replica: &Replica,
    ) -> Result<Option<bool>, Error> {
        let mut done = true;
        let kind = ObjectKind::Comment;
        for withdrawn in self.store.withdrawn(repository, kind, &destination.id)? {
            if self.stopping() {
                return Ok(Some(false));
            }
            let (origin, copy) = (&withdrawn.origin, &withdrawn.copy);
            if self.removal_set_aside(destination, (origin, repository, replica))? {
                continue;
            }
            // While its copy is there to name them by: a forge that keeps them on it would leave
            // them behind (FJ-30).
            let held = self.store.attachments_held(origin, &destination.id)?;
            let within = (repository, replica);
            match self.remove_attachments(destination, within, held).await? {
                Some(Attached::Gone) => {}
                Some(Attached::Waits) => {
                    done = false;
                    continue;
                }
                Some(Attached::SetAside) => continue,
                None => return Ok(None),
            }
            let removal = Removal {
                origin,
                repository,
                replica,
                copy,
                parent: None,
                holder: None,
            };
            match self.remove_withdrawn(destination, removal).await? {
                Withdrawal::Gone => self.report.count_removed(kind),
                Withdrawal::Waits => done = false,
                Withdrawal::SetAside => {}
                Withdrawal::ReplicaLost => return Ok(None),
            }
        }
        Ok(Some(done))
    }

    /// Removes from a repository's replica the attachments that no text there embeds any more:
    /// only once every text is written, since one still to be may take a link away (ENG-73).
    /// Returns whether each is gone, or set aside.
    pub(super) async fn drain_attachments(
        &mut self,
        destination: &Destination,
        repository: &Origin,
    ) -> Result<bool, Error> {
        let Some(replica) = self
            .store
            .replica(repository, &destination.id)?
            .filter(|replica| replica.authority.writes())
        else {
            return Ok(false);
        };
        let unreferenced = self
            .store
            .unreferenced_attachments(repository, &destination.id)?;
        let within = (repository, &replica);
        let removed = self.remove_attachments(destination, within, unreferenced);
        Ok(matches!(
            removed.await?,
            Some(Attached::Gone | Attached::SetAside)
        ))
    }

    /// Removes these copies of attachments, each from what holds it, and forgets each once it is
    /// gone; none once the replica takes no more writes. A GitLab that can't delete an upload
    /// keeps the bytes, which its connector answers success for (GL-33).
    async fn remove_attachments(
        &mut self,
        destination: &Destination,
        (repository, replica): (&Origin, &Replica),
        attachments: Vec<HeldAttachment>,
    ) -> Result<Option<Attached>, Error> {
        let mut left = Attached::Gone;
        for attachment in attachments {
            if self.stopping() {
                return Ok(Some(Attached::Waits));
            }
            let holder = &attachment.holder;
            let within = (holder.kind != ObjectKind::Repository).then_some(holder.kind);
            let parent: Option<CopyKey> = match within {
                Some(_) => {
                    let copy = self.store.copy(holder, &destination.id)?;
                    copy.map(|copy| copy.key)
                }
                None => None,
            };
            let removal = Removal {
                origin: &attachment.origin,
                repository,
                replica,
                copy: &attachment.copy,
                parent: parent.as_ref(),
                holder: within,
            };
            match self.remove_withdrawn(destination, removal).await? {
                Withdrawal::Gone => {
                    self.store.forget_attachment(&attachment, &destination.id)?;
                    self.report.count_removed(ObjectKind::Attachment);
                }
                Withdrawal::Waits => left = Attached::Waits,
                Withdrawal::SetAside if left == Attached::Gone => left = Attached::SetAside,
                Withdrawal::SetAside => {}
                Withdrawal::ReplicaLost => return Ok(None),
            }
        }
        Ok(Some(left))
    }
}

/// What is left of the attachments that were to go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Attached {
    Gone,
    /// One is tried again next cycle.
    Waits,
    /// The destination refused one, and nothing waits for it.
    SetAside,
}
