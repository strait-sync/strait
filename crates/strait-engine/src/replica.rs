// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `strait replica keep|delete <repo> --destination <d>` (ENG-63, CLI-21, CLI-22): the
//! decision a person takes on a replica nothing else decides for, one `orphaned` or one
//! its destination can't hold after a narrowing.
//!
//! [`keep`] moves the replica to `stopped`, kept, as it is: it isn't widened again, and
//! nothing is written to it unless its repository comes back into the selection. A
//! deletion runs in two steps, so that the command prints exactly what it will delete
//! before it deletes anything (CLI-21): [`plan_delete`] lists, and [`delete`] deletes the
//! replica on its destination and forgets its state. A decision on a replica that waits
//! for none, a replicating one or one a person kept already among them, is refused, saying
//! why (CLI-22).
//!
//! A destination is named by its key in the configuration, or `<sync>.<key>` where two
//! syncs share one (CLI-23).

use strait_sdk::model::Visibility;

use crate::address::{self, Repository};
use crate::config::Config;
use crate::pacing::Pacing;
use crate::replicate::Run;
use crate::store::{Authority, DestinationId, OrphanStore, Replica, RepositoryStore, StopReason};
use crate::{DataDir, Error, Registry};

/// A replica a decision was taken on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decided {
    pub repository: Repository,
    pub sync: String,
    pub destination: String,
    /// The replica's path on its destination, `owner/name`.
    pub replica: String,
    /// Its authority state before the decision: `orphaned` or `stopped`.
    pub state: String,
    /// The visibility an orphaned replica's source last had, to restore it by hand
    /// (ENG-63).
    pub source_visibility: Option<Visibility>,
}

/// What `replica delete` deletes: one replica, everything it holds, and its state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deletion {
    pub repository: Repository,
    pub sync: String,
    pub destination: String,
    /// The replica's path on its destination, `owner/name`, its id there, and its page.
    pub replica: String,
    pub key: String,
    pub url: String,
    /// Its authority state, `orphaned` or `stopped`, and why where it is stopped.
    pub state: String,
    /// The issue copies Strait wrote in it, which go with it, their comments too.
    pub issues: u64,
    /// The visibility an orphaned replica's source last had (ENG-63).
    pub source_visibility: Option<Visibility>,
}

/// Keeps the replica of the repository `address` names on `destination` as it is: an
/// orphaned replica goes `stopped`, and one its destination can't hold is recorded kept.
pub async fn keep(
    config: &Config,
    data: &DataDir,
    registry: &Registry,
    pacing: &Pacing,
    address: &str,
    destination: &str,
) -> Result<Decided, Error> {
    let mut run = Run::open(config, data, registry, pacing).await?;
    let (repository, id, replica, state) = named(&run, config, address, destination)?;
    let source_visibility = source_visibility(&run, &repository, &id)?;
    let now = run.clock.now();
    run.store
        .stop(&repository.origin, &id, StopReason::Kept, now)?;
    tracing::info!(
        repository = %repository.origin.key,
        destination = %id.destination,
        "kept: the replica stays as it is, as a person decided"
    );
    Ok(Decided {
        repository,
        sync: id.sync,
        destination: id.destination,
        replica: path(&replica),
        state,
        source_visibility,
    })
}

/// Lists what `replica delete` would delete: the replica of the repository `address` names
/// on `destination`. Deletes nothing.
pub async fn plan_delete(
    config: &Config,
    data: &DataDir,
    registry: &Registry,
    pacing: &Pacing,
    address: &str,
    destination: &str,
) -> Result<Deletion, Error> {
    let run = Run::open(config, data, registry, pacing).await?;
    let (repository, id, replica, state) = named(&run, config, address, destination)?;
    let source_visibility = source_visibility(&run, &repository, &id)?;
    let configured = run.destination(&id.sync, &id.destination)?;
    let url = run.replica_url(&configured, &replica)?;
    let issues = run.store.issue_copies(&repository.origin, &id)?;
    Ok(Deletion {
        repository,
        sync: id.sync,
        destination: id.destination,
        replica: path(&replica),
        key: replica.key.key,
        url,
        state,
        issues,
        source_visibility,
    })
}

/// Deletes the replica a plan names, by its key, and forgets its state. The decision is
/// checked again first: a replica whose state moved since the plan, or another replica at
/// its place, is refused.
pub async fn delete(
    config: &Config,
    data: &DataDir,
    registry: &Registry,
    pacing: &Pacing,
    plan: &Deletion,
) -> Result<(), Error> {
    let mut run = Run::open(config, data, registry, pacing).await?;
    let id = DestinationId {
        sync: plan.sync.clone(),
        destination: plan.destination.clone(),
    };
    let (replica, _) = waiting(&run, &plan.repository, &id)?;
    if replica.key.key != plan.key {
        return Err(Error::Usage(format!(
            "the replica of {} on {} changed since it was listed: nothing was deleted",
            plan.repository.name, plan.destination
        )));
    }
    let destination = run.destination(&id.sync, &id.destination)?;
    run.delete_replica(&destination, &plan.repository.origin, &replica)
        .await
}

/// The repository, destination and replica a command names, refused unless the replica
/// waits for a decision.
fn named(
    run: &Run<'_>,
    config: &Config,
    address: &str,
    destination: &str,
) -> Result<(Repository, DestinationId, Replica, String), Error> {
    let id = destination_id(config, destination)?;
    let repository = address::resolve(&run.store, address)?;
    let (replica, state) = waiting(run, &repository, &id)?;
    Ok((repository, id, replica, state))
}

/// The replica of `repository` on `id`, and its state as the command shows it, refused
/// unless it waits for a decision: an orphaned replica, or one stopped because its
/// destination can't hold it. Once a person kept it, none waits any more (CLI-22).
fn waiting(
    run: &Run<'_>,
    repository: &Repository,
    id: &DestinationId,
) -> Result<(Replica, String), Error> {
    let named = format!("{} (id:{})", repository.name, repository.origin.key);
    let Some(replica) = run.store.replica(&repository.origin, id)? else {
        return Err(Error::Usage(format!(
            "{named} has no replica on {}: nothing waits for a decision",
            id.destination
        )));
    };
    let refused = |state: &str| {
        Error::Usage(format!(
            "{named} is {state} on {}: nothing waits for a decision; replica keep and \
             replica delete take an orphaned replica, or one its destination can't hold",
            id.destination
        ))
    };
    match replica.authority {
        Authority::Orphaned => Ok((replica, "orphaned".to_string())),
        Authority::Stopped => match run.store.stop_reason(&repository.origin, id)? {
            Some(StopReason::CannotHold) => Ok((replica, "stopped (cannot_hold)".to_string())),
            Some(StopReason::Kept) => Err(Error::Usage(format!(
                "{named} is kept on {} already: nothing waits for a decision",
                id.destination
            ))),
            Some(reason) => Err(refused(&format!("stopped ({})", reason.as_str()))),
            None => Err(refused("stopped")),
        },
        authority => Err(refused(authority.as_str())),
    }
}

/// The visibility an orphaned replica's source last had; none for any other replica.
fn source_visibility(
    run: &Run<'_>,
    repository: &Repository,
    id: &DestinationId,
) -> Result<Option<Visibility>, Error> {
    Ok(run
        .store
        .orphan_of(&repository.origin, id)?
        .and_then(|orphan| orphan.source_visibility))
}

/// The destination a command names: its key, or `<sync>.<key>` where two syncs share one.
fn destination_id(config: &Config, named: &str) -> Result<DestinationId, Error> {
    if let Some((sync, destination)) = named.split_once('.')
        && config
            .syncs
            .get(sync)
            .is_some_and(|configured| configured.destinations.contains_key(destination))
    {
        return Ok(DestinationId {
            sync: sync.to_string(),
            destination: destination.to_string(),
        });
    }
    let syncs: Vec<&String> = config
        .syncs
        .iter()
        .filter(|(_, sync)| sync.destinations.contains_key(named))
        .map(|(key, _)| key)
        .collect();
    match syncs[..] {
        [sync] => Ok(DestinationId {
            sync: sync.clone(),
            destination: named.to_string(),
        }),
        [] => Err(Error::Usage(format!(
            "no destination is configured as {named:?}"
        ))),
        _ => Err(Error::Usage(format!(
            "{named} is a destination of {} syncs: name one as {}",
            syncs.len(),
            syncs
                .iter()
                .map(|sync| format!("{sync}.{named}"))
                .collect::<Vec<_>>()
                .join(" or ")
        ))),
    }
}

/// A replica's path, `owner/name`.
fn path(replica: &Replica) -> String {
    format!("{}/{}", replica.key.path.owner, replica.key.path.name)
}
