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
use crate::replicate::{Destination, Run, outcome_error, write_one};
use crate::store::{Replica, RepositoryStore};
use crate::{ConnectorOperation, Error};

/// The path a replica takes, and whether it was derived from a source name the destination
/// refuses, which is degraded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Chosen {
    pub(super) name: String,
    pub(super) derived: bool,
}

impl Run<'_> {
    /// The path the replica of `swept` takes on `destination`: the override's, or the one
    /// its connector derives (ADR 0011's `derive_path(name)`). A derived path that is the
    /// name of another repository of `sweep`, selected or not, compared without case as the
    /// forges compare names, is `path_taken` (ENG-66). An outcome when there is none: the
    /// repository is then not provisioned, or not renamed.
    pub(super) fn choose_path(
        &self,
        destination: &Destination,
        (swept, sweep): (&Swept, &[Swept]),
    ) -> Result<Result<Chosen, Outcome>, Error> {
        let repository = &swept.repository;
        if let Some(name) = destination.path_for(repository) {
            return Ok(Ok(Chosen {
                name: name.to_string(),
                derived: false,
            }));
        }
        let derived = destination.connected.connector.derive_path(DerivePath {
            name: repository.name.clone(),
        });
        match derived {
            Ok(derived) if derived.name == repository.name => Ok(Ok(Chosen {
                name: derived.name,
                derived: false,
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
                }))
            }
            Err(outcome @ (Outcome::PathTaken | Outcome::Validation { .. })) => Ok(Err(outcome)),
            Err(outcome) => Err(outcome_error(ConnectorOperation::DerivePath, outcome)),
        }
    }

    /// Follows the path the replica should have: an override that names another path, or a
    /// source rename, derives the path again and renames the replica by its id. A new path
    /// that is taken, or that the destination refuses, keeps the old one, degraded once.
    /// Returns the replica as it is afterwards, and whether its source was renamed: its
    /// signposting is then written again, and only then is the new source name recorded,
    /// so that a cycle that fails before it does all this again.
    pub(super) async fn follow_path(
        &mut self,
        destination: &Destination,
        (swept, sweep): (&Swept, &[Swept]),
        mut replica: Replica,
    ) -> Result<(Replica, bool), Error> {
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
            return Ok((replica, false));
        }
        let chosen = match self.choose_path(destination, (swept, sweep))? {
            Ok(chosen) if chosen.name == replica.key.path.name => None,
            Ok(chosen) => Some(chosen),
            Err(outcome) => {
                self.keep_path(destination, swept, &replica, &outcome)?;
                None
            }
        };
        let Some(chosen) = chosen else {
            return Ok((replica, source_renamed));
        };
        if !self.ready(destination).await? {
            return Ok((replica, false));
        }
        let item = WriteItem {
            action: Action::Update,
            replica: Some(replica.key.clone()),
            copy: None,
            parent: None,
            mask: vec!["name".to_string()],
            object: ReplicaObject::Repository(ReplicaRepository {
                namespace: None,
                name: chosen.name.clone(),
                visibility: replica.visibility,
                archived: None,
                object_format: None,
                default_branch: None,
                description: None,
                topics: Vec::new(),
            }),
        };
        let written = write_one(&destination.connected, item).await;
        match self.settle(&destination.connected, written)? {
            Ok(written) => {
                self.store
                    .set_path(origin, &destination.id, &written.key.path, &named_for)?;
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
            Err(outcome @ (Outcome::PathTaken | Outcome::Validation { .. })) => {
                self.keep_path(destination, swept, &replica, &outcome)?;
            }
            Err(outcome) => return Err(outcome_error(ConnectorOperation::Write, outcome)),
        }
        Ok((replica, source_renamed))
    }

    /// Records that the replica's path now follows its source's current name.
    pub(super) fn followed(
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

    /// Keeps the replica's path, which no new one replaces: degraded, once, for a source
    /// rename, and only warned of for an override, which stays to be followed.
    fn keep_path(
        &mut self,
        destination: &Destination,
        swept: &Swept,
        replica: &Replica,
        outcome: &Outcome,
    ) -> Result<(), Error> {
        let origin = &swept.repository.origin;
        tracing::warn!(
            repository = %origin.key,
            destination = %destination.id.destination,
            path = %replica.key.path.name,
            "the replica keeps its path, since the new one can't be taken: {outcome}"
        );
        let named_for = replica
            .named_for
            .as_deref()
            .unwrap_or(&replica.key.path.name);
        if named_for != swept.repository.name {
            let copy = copy_of(destination, replica);
            self.log_degraded(origin, destination, copy, &["path".into()])?;
        }
        Ok(())
    }
}
