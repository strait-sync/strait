// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Where a replica is on its destination (GIT-34). A person may rename it there, and create
//! another repository at the path it had. So the recorded path is where it was last seen: a
//! replica is found by its key, and what Strait learns of its path on the way is recorded.

use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{
    Outcome, ReadCopy, ReplicaKey, ReplicaObject, ReplicaRepository, RepositoryPath, Side,
    WriteItem, Written,
};

use crate::replicate::connect::GitRemote;
use crate::replicate::drift::Access;
use crate::replicate::rejections::Sorted;
use crate::replicate::{Destination, Run, outcome_error, write_one};
use crate::store::{Replica, RepositoryStore};
use crate::{ConnectorOperation, Error};

impl Run<'_> {
    /// Reads the replica, as the destination holds it, wherever it is now.
    pub(crate) async fn read_replica(
        &mut self,
        destination: &Destination,
        replica: &Replica,
    ) -> Result<Result<ReplicaRepository, Outcome>, Error> {
        let located = self.locate(destination, replica).await?;
        Ok(located.map(|(current, _)| current))
    }

    /// The path of the replica now.
    pub(crate) async fn replica_path(
        &mut self,
        destination: &Destination,
        replica: &Replica,
    ) -> Result<Result<RepositoryPath, Outcome>, Error> {
        let located = self.locate(destination, replica).await?;
        Ok(located.map(|(_, path)| path))
    }

    /// `replica` where something is about to be created in it: a create names no copy its forge
    /// would miss, so one sent to the path the replica was recorded at could land in another
    /// repository, a comment on that one's issue of the same number. The replica is looked for
    /// by its key first, unless the open batch knows where it is: one lookup serves all that a
    /// batch creates, until a Git command runs. A replica that isn't there any more, or couldn't
    /// be looked for, gets nothing.
    pub(in crate::replicate) async fn replica_to_create_in(
        &mut self,
        destination: &Destination,
        repository: &Origin,
        replica: &Replica,
    ) -> Result<Result<Replica, Sorted>, Error> {
        if !self.is_located(destination, &replica.key) {
            match self.check_access(destination, repository, replica).await? {
                Access::Readable | Access::Moved => {}
                Access::Lost => return Ok(Err(Sorted::ReplicaLost)),
                // Logged and counted by the check.
                Access::Unknown => return Ok(Err(Sorted::Waits)),
            }
        }
        self.last_found(destination, repository, replica).map(Ok)
    }

    /// `replica` at the path it was last found at, maybe since it was loaded.
    pub(crate) fn last_found(
        &self,
        destination: &Destination,
        repository: &Origin,
        replica: &Replica,
    ) -> Result<Replica, Error> {
        let recorded = self.store.replica(repository, &destination.id)?;
        Ok(recorded.unwrap_or_else(|| replica.clone()))
    }

    /// The Git remote of the replica at the path it has now, for the one command about to run:
    /// a push sent to the path it was recorded at could land in another repository, and take
    /// that one's refs for drift (GIT-13). A replica its key doesn't find is an error, and no
    /// command runs.
    pub(crate) async fn replica_remote(
        &mut self,
        destination: &Destination,
        replica: &Replica,
    ) -> Result<GitRemote, Error> {
        let path = self
            .replica_path(destination, replica)
            .await?
            .map_err(|outcome| outcome_error(ConnectorOperation::ReadCopy, outcome))?;
        // The command may take long: what is created after it looks for the replica again.
        self.set_located(destination, None);
        destination
            .connected
            .git_remote(&path, Side::Destination)
            .await
    }

    /// One write of the replica itself, which its connector finds by its key: the path it
    /// answers is recorded.
    pub(crate) async fn write_replica(
        &mut self,
        destination: &Destination,
        item: WriteItem,
    ) -> Result<Result<Written, Outcome>, Error> {
        self.set_located(destination, None);
        let written = write_one(&destination.connected, item).await;
        let written = self.settle(&destination.connected, written)?;
        if let Ok(written) = &written {
            self.record_path(destination, &written.key)?;
        }
        Ok(written)
    }

    /// The replica as the destination holds it, and its path there, recorded.
    async fn locate(
        &mut self,
        destination: &Destination,
        replica: &Replica,
    ) -> Result<Result<(ReplicaRepository, RepositoryPath), Outcome>, Error> {
        // Where it was found before says nothing once it isn't found, or can't be looked for.
        self.set_located(destination, None);
        let read = destination
            .connected
            .connector
            .read_copy(ReadCopy {
                kind: ObjectKind::Repository,
                replica: replica.key.clone(),
                copy: None,
                parent: None,
            })
            .await;
        let current = match self.settle(&destination.connected, read)? {
            Ok(ReplicaObject::Repository(current)) => current,
            Ok(_) => return Err(unlike_a_replica("a replica read answered another kind")),
            Err(outcome) => return Ok(Err(outcome)),
        };
        let Some(path) = current.path.clone() else {
            return Err(unlike_a_replica("a replica read answered no path"));
        };
        self.record_path(
            destination,
            &ReplicaKey {
                key: replica.key.key.clone(),
                path: path.clone(),
            },
        )?;
        Ok(Ok((current, path)))
    }

    /// Records where a replica is, as its destination just answered.
    fn record_path(
        &mut self,
        destination: &Destination,
        replica: &ReplicaKey,
    ) -> Result<(), Error> {
        self.set_located(destination, Some(replica));
        let instance = &destination.connected.instance;
        if self.store.record_path(&destination.id, instance, replica)? {
            tracing::info!(
                replica = %replica.key,
                destination = %destination.id.destination,
                path = %format!("{}/{}", replica.path.owner, replica.path.name),
                "the replica was renamed on the destination: Strait goes on there"
            );
        }
        Ok(())
    }
}

/// Whether a replica is elsewhere than at the path `replica` was recorded at, which what was
/// read or written inside it was asked at.
pub(crate) fn moved(replica: &Replica, current: &ReplicaRepository) -> bool {
    current.path.as_ref() != Some(&replica.key.path)
}

fn unlike_a_replica(detail: &str) -> Error {
    let detail = detail.to_string();
    outcome_error(
        ConnectorOperation::ReadCopy,
        Outcome::ProtocolError { detail },
    )
}
