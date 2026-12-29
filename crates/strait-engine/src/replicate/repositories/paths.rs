// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A replica's path (ENG-66, ENG-62): the one a configuration override names, which always
//! wins, or the destination connector's `derive_path` of the source name, which runs only
//! at provisioning and on a source rename and never takes the name of another of the
//! source's repositories. The chosen path is stored with the source name it was chosen for,
//! and never recomputed otherwise. A rename finds the replica by its id; a new path that is
//! taken keeps the old one, degraded, and the replica stays as it was.

use strait_sdk::protocol::{
    Action, DerivePath, Outcome, ReplicaObject, ReplicaRepository, Swept, WriteItem,
};

use super::copy_of;
use crate::replicate::capabilities::{SETTINGS, Why};
use crate::replicate::rejections::{Class, class};
use crate::replicate::{Destination, Run, outcome_error, write_one};
use crate::store::{Replica, RepositoryStore};
use crate::{ConnectorOperation, Error};

/// The path a replica takes, and whether it was derived from a source name the destination
/// refuses, which is degraded, or named by an override, which never is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Chosen {
    pub(super) name: String,
    pub(super) derived: bool,
    pub(super) overridden: bool,
}

impl Run<'_> {
    /// The path the replica of `swept` takes on `destination`: the override's, or the one
    /// its connector derives (ADR 0011's `derive_path(name)`). A derived path that is the
    /// name of another repository of `sweep`, selected or not, compared without case as the
    /// forges compare names, is `path_taken` (ENG-66). An outcome when there is none: the
    /// repository is then not provisioned, or not renamed.
    pub(super) async fn choose_path(
        &self,
        destination: &Destination,
        (swept, sweep): (&Swept, &[Swept]),
    ) -> Result<Result<Chosen, Outcome>, Error> {
        let repository = &swept.repository;
        if let Some(name) = destination.path_for(repository) {
            return Ok(Ok(Chosen {
                name: name.to_string(),
                derived: false,
                overridden: true,
            }));
        }
        let derive = DerivePath {
            name: repository.name.clone(),
        };
        let derived = destination.connected.connector.derive_path(derive).await;
        match derived {
            Ok(derived) if derived.name == repository.name => Ok(Ok(Chosen {
                name: derived.name,
                derived: false,
                overridden: false,
            })),
            Ok(derived) => {
                let taken = sweep.iter().any(|other| {
                    other.repository.origin != repository.origin
                        && other.repository.name.eq_ignore_ascii_case(&derived.name)
                });
                if taken {
                    return Ok(Err(Outcome::PathTaken));
                }
                Ok(Ok(Chosen {
                    name: derived.name,
                    derived: true,
                    overridden: false,
                }))
            }
            Err(outcome @ (Outcome::PathTaken | Outcome::Validation { .. })) => Ok(Err(outcome)),
            Err(outcome) => Err(outcome_error(ConnectorOperation::DerivePath, outcome)),
        }
    }

    /// Follows the path the replica should have: an override that names another path, or a
    /// source rename, derives the path again and renames the replica by its id. A new path
    /// that is taken, or that the destination refuses, keeps the old one, degraded once for
    /// a source rename, and only warned of for an override, which is tried again each
    /// cycle. The source name the path was decided for is recorded with the decision, so
    /// that a later rename, back to the old name included, is followed in turn. Returns the
    /// replica as it is afterwards.
    pub(super) async fn follow_path(
        &mut self,
        destination: &Destination,
        (swept, sweep): (&Swept, &[Swept]),
        mut replica: Replica,
    ) -> Result<Replica, Error> {
        let repository = &swept.repository;
        let origin = &repository.origin;
        let named_for = replica
            .named_for
            .clone()
            .unwrap_or_else(|| replica.key.path.name.clone());
        let source_renamed = named_for != repository.name;
        let overridden = destination
            .path_for(repository)
            .is_some_and(|name| name != replica.key.path.name);
        if !source_renamed && !overridden {
            return Ok(replica);
        }
        let chosen = match self.choose_path(destination, (swept, sweep)).await? {
            Ok(chosen) if chosen.name == replica.key.path.name => None,
            Ok(chosen) => Some(chosen),
            Err(outcome) => {
                self.keep_path(destination, swept, &replica, &outcome, source_renamed)?;
                None
            }
        };
        let Some(chosen) = chosen else {
            if source_renamed {
                self.decided(destination, swept, &replica)?;
            }
            return Ok(replica);
        };
        // A rename takes Admin on the replica, as its settings do: it waits for it (FJ-6).
        if self.lowered(destination, Some(&replica.key.key), SETTINGS)?
            || !self.ready(destination).await?
        {
            return Ok(replica);
        }
        // Unarchived, it was found where it is now: that is the path it keeps, if it does.
        if let Some(found) = self.store.replica(origin, &destination.id)? {
            replica.key.path = found.key.path;
        }
        let item = WriteItem {
            action: Action::Update,
            replica: Some(replica.key.clone()),
            copy: None,
            parent: None,
            mask: vec!["name".to_string()],
            object: ReplicaObject::Repository(ReplicaRepository {
                path: None,
                namespace: None,
                name: chosen.name.clone(),
                visibility: replica.visibility,
                archived: None,
                object_format: None,
                default_branch: None,
                features_off: None,
                description: None,
                topics: Vec::new(),
            }),
        };
        let written = write_one(&destination.connected, item).await;
        match self.settle(&destination.connected, written)? {
            Ok(written) => {
                self.store.set_path(
                    origin,
                    &destination.id,
                    &written.key.path,
                    &repository.name,
                )?;
                self.report.renamed += 1;
                tracing::info!(
                    repository = %origin.key,
                    destination = %destination.id.destination,
                    path = %written.key.path.name,
                    "renamed: the replica follows its source's name"
                );
                replica.key = written.key;
                if chosen.derived && source_renamed {
                    let copy = copy_of(destination, &replica);
                    self.log_degraded(origin, destination, copy, &["path".into()])?;
                }
            }
            Err(outcome) => match class(&outcome) {
                // Refused for what the replica is now: the rename waits for it to change.
                Class::Rejected
                    if matches!(outcome, Outcome::Refused { .. })
                        && self
                            .replica_refuses(destination, &replica, SETTINGS)
                            .await? => {}
                Class::Rejected => {
                    let renamed = source_renamed && !chosen.overridden;
                    self.keep_path(destination, swept, &replica, &outcome, renamed)?;
                }
                Class::Capability { token_scopes } => {
                    let why = Why::Refused { token_scopes };
                    if self.downgrade(destination, Some(&replica.key.key), SETTINGS, why)? {
                        self.failure();
                    }
                }
                // The forge fails on the rename alone: the rest of the replica goes on.
                Class::Alone => {
                    tracing::warn!(
                        repository = %origin.key,
                        destination = %destination.id.destination,
                        "the replica wasn't renamed, which is tried again next cycle: {outcome}"
                    );
                    self.failure();
                }
                Class::Transient | Class::Repository => {
                    return Err(outcome_error(ConnectorOperation::Write, outcome));
                }
            },
        }
        Ok(replica)
    }

    /// Records that the replica's path was decided for its source's current name, the path
    /// it has kept.
    fn decided(
        &mut self,
        destination: &Destination,
        swept: &Swept,
        replica: &Replica,
    ) -> Result<(), Error> {
        self.store.set_path(
            &swept.repository.origin,
            &destination.id,
            &replica.key.path,
            &swept.repository.name,
        )?;
        Ok(())
    }

    /// Keeps the replica's path, which no new one replaces. For a source rename, the
    /// derived path that couldn't be taken, it is degraded and the decision recorded, so
    /// that it is degraded once; an override that couldn't be taken is only warned of, and
    /// stays to be followed.
    fn keep_path(
        &mut self,
        destination: &Destination,
        swept: &Swept,
        replica: &Replica,
        outcome: &Outcome,
        source_renamed: bool,
    ) -> Result<(), Error> {
        let origin = &swept.repository.origin;
        tracing::warn!(
            repository = %origin.key,
            destination = %destination.id.destination,
            path = %replica.key.path.name,
            "the replica keeps its path, since the new one can't be taken: {outcome}"
        );
        if source_renamed {
            let copy = copy_of(destination, replica);
            self.log_degraded(origin, destination, copy, &["path".into()])?;
            self.decided(destination, swept, replica)?;
        }
        Ok(())
    }
}
