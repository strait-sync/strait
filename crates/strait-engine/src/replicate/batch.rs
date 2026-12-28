// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Write batches (ENG-25, ENG-62): what a drain writes to one repository's replica goes as a
//! batch, with the choreography an archived replica needs around it, since an archived
//! repository takes no push and no issue write.
//!
//! A batch opens before a replica's drain and closes after it. A replica whose source was
//! unarchived is unarchived as the batch opens, before anything else is written, and stays
//! so. One whose source is archived is unarchived at the batch's first write, once, and
//! archived again as the batch closes; that it is to be archived again is recorded before
//! the unarchive, so that a crash after it leaves a state the next cycle's narrowing phase
//! restores the archive from, and the batch is replayed from there. A replica whose source
//! was archived is archived as the batch closes, once nothing is pending for it: until a
//! drain finishes, it stays unarchived. An unarchive or an archive that fails is classed
//! once for the whole batch, whose items aren't rejected for it (ENG-79). The narrowing
//! phase writes outside any batch, with a choreography of its own.

use strait_sdk::model::Origin;
use strait_sdk::protocol::{
    Action, Outcome, ProbeContainer, ReplicaKey, ReplicaObject, ReplicaRepository, Swept,
    WriteItem, Written,
};

use super::capabilities::{ARCHIVING, Why};
use super::repositories::moved;
use super::{Destination, Run};
use crate::Error;
use crate::store::{DestinationId, Replica, RepositoryStore};

/// The batch of the replica a drain is writing to.
pub(crate) struct Batch {
    origin: Origin,
    destination: DestinationId,
    /// Whether this batch unarchived the replica of an archived source, which it archives
    /// again as it closes.
    unarchived: bool,
    /// Whether that unarchive failed, or the replica refuses every write: nothing more is
    /// written to it this cycle.
    refused: bool,
    /// Whether the destination refused a write of the batch that the next cycle tries
    /// again, such as a ref push: the replica's first archiving waits for it.
    owed: bool,
    /// The key of the replica, while the last read or write of it in this batch answered where
    /// it is and no Git command ran since: what is created in it goes there, with no lookup of
    /// its own (ENG-32).
    located: Option<String>,
}

impl Run<'_> {
    /// Opens the batch of `swept`'s replica on `destination`. A replica archived while its
    /// source isn't is unarchived first (ENG-62). Whether anything may be written to it this
    /// cycle: not when that unarchive failed.
    pub(super) async fn open_batch(
        &mut self,
        destination: &Destination,
        swept: &Swept,
    ) -> Result<bool, Error> {
        let origin = &swept.repository.origin;
        self.batch = Some(Batch {
            origin: origin.clone(),
            destination: destination.id.clone(),
            unarchived: false,
            refused: false,
            owed: false,
            located: None,
        });
        let Some(replica) = self.store.replica(origin, &destination.id)? else {
            return Ok(true);
        };
        if !replica.archived || swept.repository.archived || !replica.authority.writes() {
            return Ok(true);
        }
        // Without Admin on it, its archiving isn't held: it stays as it is (FJ-6).
        if self.lowered(destination, Some(&replica.key.key), ARCHIVING)? {
            return Ok(true);
        }
        match self.set_archived(destination, &replica, false).await? {
            Ok(_) => {
                self.store.set_archived(origin, &destination.id, false)?;
                self.report.unarchived += 1;
                tracing::info!(
                    repository = %origin.key,
                    destination = %destination.id.destination,
                    "unarchived: its source isn't archived"
                );
                Ok(true)
            }
            Err(outcome) => {
                tracing::warn!(
                    repository = %origin.key,
                    destination = %destination.id.destination,
                    "the replica wasn't unarchived, and gets nothing this cycle: {outcome}"
                );
                if let Some(batch) = &mut self.batch {
                    batch.refused = true;
                }
                self.choreography_failed(destination, &replica, &outcome)?;
                Ok(false)
            }
        }
    }

    /// Readies the replica of the open batch for a write: an archived one is unarchived,
    /// once a batch, that it is to be archived again recorded first (ENG-25). Whether the
    /// write may go on. Outside a batch, or for another destination's replica, it may.
    pub(super) async fn ready(&mut self, destination: &Destination) -> Result<bool, Error> {
        let Some(batch) = &self.batch else {
            return Ok(true);
        };
        if batch.destination != destination.id {
            return Ok(true);
        }
        if batch.refused {
            return Ok(false);
        }
        if batch.unarchived {
            return Ok(true);
        }
        let origin = batch.origin.clone();
        let Some(replica) = self.store.replica(&origin, &destination.id)? else {
            return Ok(true);
        };
        if !replica.archived {
            return Ok(true);
        }
        // An archived replica takes no write, and without Admin it isn't unarchived (FJ-6).
        if self.lowered(destination, Some(&replica.key.key), ARCHIVING)? {
            return Ok(false);
        }
        self.store.set_rearchive(&origin, &destination.id, true)?;
        let unarchived = self.set_archived(destination, &replica, false).await?;
        let batch = self.batch.as_mut().expect("the batch is open");
        match unarchived {
            Ok(_) => {
                batch.unarchived = true;
                self.store.set_archived(&origin, &destination.id, false)?;
                Ok(true)
            }
            Err(outcome) => {
                // Whether it landed isn't known: the archive stays to be restored, which
                // the next narrowing phase does from a read.
                batch.refused = true;
                tracing::warn!(
                    repository = %origin.key,
                    destination = %destination.id.destination,
                    "the archived replica wasn't unarchived to write to it: {outcome}"
                );
                self.choreography_failed(destination, &replica, &outcome)?;
                Ok(false)
            }
        }
    }

    /// Whether a write that takes `capability` was refused for what the replica is by now, and
    /// not for itself (ENG-77). Each refusal reads the replica and probes it, since either may
    /// have changed since the last:
    ///
    /// - Someone archived it, or the account lost Write on it since the last probe: the batch
    ///   fails, once, and none of its items is rejected (ENG-79). An archive found is
    ///   recorded, and the next batch does what the source calls for. A replica that can't be
    ///   read tells nothing, and its batch waits too, as it does for one that moved: another
    ///   repository may have refused.
    /// - The account lost the role `capability` takes: the probe lowers it, and what takes it
    ///   waits (FJ-6).
    pub(super) async fn replica_refuses(
        &mut self,
        destination: &Destination,
        replica: &Replica,
        capability: &str,
    ) -> Result<bool, Error> {
        let key = Some(replica.key.key.as_str());
        let Some(batch) = &self.batch else {
            return Ok(false);
        };
        let origin = batch.origin.clone();
        let why = match self.read_replica(destination, replica).await? {
            Ok(current) if current.archived == Some(true) => {
                self.store.set_archived(&origin, &destination.id, true)?;
                "it is archived".to_string()
            }
            // What refused was the repository that has the path it had.
            Ok(current) if moved(replica, &current) => "it moved on the destination".to_string(),
            Ok(_) => {
                let probed = destination
                    .connected
                    .connector
                    .probe_container(ProbeContainer {
                        namespace: destination.namespace.clone(),
                        replica: replica.key.clone(),
                    })
                    .await;
                match self.settle(&destination.connected, probed)? {
                    Ok(probed) if probed.push == Some(false) => {
                        "the account can't write to it".to_string()
                    }
                    Ok(probed) => {
                        self.container_probed(destination, &replica.key, &probed)?;
                        let waits = self.lowered(destination, key, capability)?;
                        if waits {
                            self.failure();
                        }
                        return Ok(waits);
                    }
                    Err(outcome) => format!("its permissions weren't read: {outcome}"),
                }
            }
            Err(outcome) => format!("it wasn't read: {outcome}"),
        };
        if let Some(batch) = &mut self.batch {
            batch.refused = true;
        }
        self.failure();
        tracing::warn!(
            repository = %origin.key,
            destination = %destination.id.destination,
            "the replica refuses writes, and gets nothing more this cycle: {why}"
        );
        Ok(true)
    }

    /// Whether the open batch knows where the replica is, for a create in it.
    pub(super) fn is_located(&self, destination: &Destination, replica: &ReplicaKey) -> bool {
        self.batch.as_ref().is_some_and(|batch| {
            batch.destination == destination.id && batch.located.as_ref() == Some(&replica.key)
        })
    }

    /// Records that the destination just answered where `replica` is, or, for none, that what
    /// the open batch knew of it may hold no more.
    pub(super) fn set_located(&mut self, destination: &Destination, replica: Option<&ReplicaKey>) {
        if let Some(batch) = &mut self.batch
            && batch.destination == destination.id
        {
            batch.located = replica.map(|replica| replica.key.clone());
        }
    }

    /// Records that the destination refused a write of the open batch, which the next cycle
    /// tries again: until it lands, the replica isn't archived for the first time (ENG-62).
    pub(super) fn left_owed(&mut self) {
        if let Some(batch) = &mut self.batch {
            batch.owed = true;
        }
    }

    /// Closes the open batch: the replica of an archived source is archived again when the
    /// batch unarchived it (ENG-25), and archived for the first time once its source's
    /// archiving finds nothing `finished` left pending: everything written, no read waiting
    /// (ENG-62). An archive that fails is tried again by the next cycle: the narrowing
    /// phase restores one the batch lifted, and the next batch archives one it never had.
    pub(super) async fn close_batch(
        &mut self,
        destination: &Destination,
        swept: &Swept,
        finished: bool,
    ) -> Result<(), Error> {
        let Some(batch) = self.batch.take() else {
            return Ok(());
        };
        let origin = &swept.repository.origin;
        let Some(replica) = self.store.replica(origin, &destination.id)? else {
            return Ok(());
        };
        // A replica still provisioning is archived once it is replicating: its pending
        // writes come first.
        let first =
            finished && !batch.owed && replica.authority == crate::store::Authority::Replicating;
        let archive = swept.repository.archived && !replica.archived && (batch.unarchived || first);
        if !archive || self.lowered(destination, Some(&replica.key.key), ARCHIVING)? {
            return Ok(());
        }
        self.archive(destination, origin, &replica, !batch.unarchived)
            .await
    }

    /// Opens a batch for writes to `origin`'s replica outside a cycle's drain, such as
    /// `refs purge`: an archived replica is unarchived at its first write, as in a drain.
    pub(crate) fn open_write(&mut self, destination: &Destination, origin: &Origin) {
        self.batch = Some(Batch {
            origin: origin.clone(),
            destination: destination.id.clone(),
            unarchived: false,
            refused: false,
            owed: false,
            located: None,
        });
    }

    /// Closes a batch [`Run::open_write`] opened: a replica it unarchived is archived
    /// again, whether its writes landed or not.
    pub(crate) async fn close_write(&mut self, destination: &Destination) -> Result<(), Error> {
        let Some(batch) = self.batch.take() else {
            return Ok(());
        };
        if !batch.unarchived {
            return Ok(());
        }
        let Some(replica) = self.store.replica(&batch.origin, &destination.id)? else {
            return Ok(());
        };
        self.archive(destination, &batch.origin, &replica, false)
            .await
    }

    /// Archives the replica, `first` when its source's archiving is what it follows, which
    /// the run counts. The archive is owed before it is written, as an unarchive is: a stop
    /// after the archive landed and before it is recorded leaves a state the next
    /// narrowing phase reads the replica again from, rather than one that says unarchived.
    async fn archive(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        replica: &Replica,
        first: bool,
    ) -> Result<(), Error> {
        self.store.set_rearchive(origin, &destination.id, true)?;
        match self.set_archived(destination, replica, true).await? {
            Ok(_) => {
                self.store.set_archived(origin, &destination.id, true)?;
                self.store.set_rearchive(origin, &destination.id, false)?;
                if first {
                    self.report.archived += 1;
                    tracing::info!(
                        repository = %origin.key,
                        destination = %destination.id.destination,
                        "archived: its source was archived"
                    );
                }
            }
            // Whether it landed isn't known, or Strait lifted the one there was: the archive
            // stays owed, and a later narrowing phase restores it from a read.
            Err(outcome) => {
                tracing::warn!(
                    repository = %origin.key,
                    destination = %destination.id.destination,
                    "the replica wasn't archived, which a later cycle tries: {outcome}"
                );
                if first && matches!(outcome, Outcome::Refused { .. }) {
                    // It didn't land, and Strait lifted none: a later batch archives the
                    // replica once the role is back.
                    self.store.set_rearchive(origin, &destination.id, false)?;
                }
                self.choreography_failed(destination, replica, &outcome)?;
            }
        }
        Ok(())
    }

    /// Classes a failed unarchive or archive, once for the batch (ENG-79): one the
    /// destination refuses is a role the account lacks, which downgrades archiving until a
    /// probe or `strait retry` lifts it; any other is tried again next cycle.
    fn choreography_failed(
        &mut self,
        destination: &Destination,
        replica: &Replica,
        outcome: &Outcome,
    ) -> Result<(), Error> {
        self.failure();
        if let Outcome::Refused { token_scopes, .. } = outcome {
            let why = Why::Refused { token_scopes };
            self.downgrade(destination, Some(&replica.key.key), ARCHIVING, why)?;
        }
        Ok(())
    }

    /// Archives or unarchives the replica, and nothing else (PROTO-28).
    async fn set_archived(
        &mut self,
        destination: &Destination,
        replica: &Replica,
        archived: bool,
    ) -> Result<Result<Written, Outcome>, Error> {
        let item = WriteItem {
            action: Action::Update,
            replica: Some(replica.key.clone()),
            copy: None,
            parent: None,
            mask: vec!["archived".to_string()],
            object: ReplicaObject::Repository(ReplicaRepository {
                path: None,
                namespace: None,
                name: replica.key.path.name.clone(),
                visibility: replica.visibility,
                archived: Some(archived),
                object_format: None,
                default_branch: None,
                features_off: None,
                description: None,
                topics: Vec::new(),
            }),
        };
        self.write_replica(destination, item).await
    }
}
