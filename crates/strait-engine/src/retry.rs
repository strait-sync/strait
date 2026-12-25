// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `strait retry [<repo>] [--destination <d>] [--object <origin>]` (ENG-38, ENG-78, GIT-33,
//! PROTO-32, ADR 0015, ADR 0016): lifts the capability downgrades outcomes recorded within its
//! scope, clears the rejections of its copies, and has the refs a hook refused pushed again,
//! for when a person fixed what the destination refused, a token's scopes, a setting or a
//! protection, which nothing else shows. The next cycle writes what waited. It reads nothing
//! by itself.
//!
//! `--object` names one object, by its source origin: only its rejections are cleared, since
//! it names neither a capability nor a ref.
//!
//! A downgrade is within the scope when the scope holds it whole: a bare `retry` holds every
//! scope; `--destination` its namespace and its replicas; a repository its replicas, on that
//! destination alone with both. An instance's downgrade concerns every destination there,
//! and only a bare `retry` lifts it. A probe's own rows are never lifted: only another probe
//! changes them (ENG-38).

use std::collections::BTreeSet;

use strait_sdk::model::{ObjectKind, Origin};

use crate::config::Config;
use crate::pacing::Pacing;
use crate::replica::destination_id;
use crate::replicate::Run;
use crate::store::{
    AttachmentStore, CapabilityStore, DestinationId, ObjectStore, RefStore, RejectionStore,
    RepositoryStore, Scope,
};
use crate::{DataDir, Error, Registry, address};

/// What a `retry` is limited to: everything, where it names nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Within<'a> {
    /// A repository's address (CLI-23).
    pub repository: Option<&'a str>,
    /// A destination, by its key in the configuration.
    pub destination: Option<&'a str>,
    /// An object, by its origin: `<instance>:<kind>:<key>`.
    pub object: Option<&'a str>,
}

/// What a `retry` found within its scope, and the next cycle tries again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Retried {
    pub lifted: Vec<Lifted>,
    pub cleared: Vec<Cleared>,
    pub refs: Vec<Freed>,
}

impl Retried {
    /// Whether there was nothing to retry.
    pub fn is_empty(&self) -> bool {
        self.lifted.is_empty() && self.cleared.is_empty() && self.refs.is_empty()
    }
}

/// A copy whose rejection `retry` cleared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cleared {
    /// The source object.
    pub origin: Origin,
    pub sync: String,
    pub destination: String,
    /// What it was refused with, and the field that named, if any.
    pub outcome: String,
    pub field: Option<String>,
}

impl Cleared {
    /// The source object, as `--object` names it.
    pub fn object(&self) -> String {
        address::name_of(&self.origin)
    }
}

/// A ref a hook refused, which `retry` has pushed again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Freed {
    /// The source repository.
    pub repository: Origin,
    pub sync: String,
    pub destination: String,
    pub name: String,
}

/// A downgrade `retry` lifted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lifted {
    /// The scope, as the sync log names it.
    pub scope: String,
    pub capability: String,
    /// Why it was downgraded: `dropped` or `refused`.
    pub reason: String,
    /// The token scopes a refusal named lacking, space-separated.
    pub lacking: Option<String>,
}

/// Lifts the outcome downgrades within a scope, and queues again what depends on them;
/// clears the rejections of its copies; and frees its refused refs.
pub async fn retry(
    config: &Config,
    data: &DataDir,
    registry: &Registry,
    pacing: &Pacing,
    within: Within<'_>,
) -> Result<Retried, Error> {
    let object = within.object.map(address::object).transpose()?;
    let mut run = Run::open(config, data, registry, pacing).await?;
    let destinations: Vec<DestinationId> = match within.destination {
        Some(named) => vec![destination_id(config, named)?],
        None => config
            .syncs
            .iter()
            .flat_map(|(sync, configured)| {
                configured
                    .destinations
                    .keys()
                    .map(|destination| DestinationId {
                        sync: sync.clone(),
                        destination: destination.clone(),
                    })
            })
            .collect(),
    };
    let repository = within
        .repository
        .map(|named| address::resolve(&run.store, named))
        .transpose()?
        .map(|repository| repository.origin);
    let mut retried = Retried::default();
    for id in &destinations {
        clear_rejections(&mut run, id, repository.as_ref(), object, &mut retried)?;
        if object.is_none() {
            free_refs(&mut run, id, repository.as_ref(), &mut retried)?;
        }
    }
    if object.is_none() {
        let scopes = scopes(&run, config, &destinations, within, repository.as_ref())?;
        lift(&mut run, scopes.as_ref(), &mut retried)?;
    }
    Ok(retried)
}

/// Clears the rejections of the copies on a destination, of `repository` alone and of
/// `object` alone where they are named, each with its entry: the copies are queued again.
fn clear_rejections(
    run: &mut Run<'_>,
    destination: &DestinationId,
    repository: Option<&Origin>,
    object: Option<&str>,
    retried: &mut Retried,
) -> Result<(), Error> {
    for (of, rejection) in run.store.rejected_on(destination)? {
        let origin = rejection.origin;
        let elsewhere = repository.is_some_and(|repository| {
            (&repository.instance, &repository.key) != (&origin.instance, &of)
        });
        if elsewhere || object.is_some_and(|object| address::name_of(&origin) != object) {
            continue;
        }
        let copy = run.store.copy(&origin, destination)?;
        run.clear_rejection(destination, &origin, copy.map(|copy| copy.key.key))?;
        if origin.kind == ObjectKind::Attachment {
            // It has no copy that waits: the texts that embed it are rendered again.
            run.store.requeue_embedding(&origin, destination)?;
        }
        retried.cleared.push(Cleared {
            origin,
            sync: destination.sync.clone(),
            destination: destination.destination.clone(),
            outcome: rejection.outcome,
            field: rejection.field,
        });
    }
    Ok(())
}

/// Has the refs a hook of a destination refused pushed again, those of `repository` alone
/// where it is named.
fn free_refs(
    run: &mut Run<'_>,
    destination: &DestinationId,
    repository: Option<&Origin>,
    retried: &mut Retried,
) -> Result<(), Error> {
    for (of, name) in run.store.refused_on(destination)? {
        if repository.is_some_and(|repository| *repository != of) {
            continue;
        }
        run.store.free_refused_ref(&of, destination, &name)?;
        retried.refs.push(Freed {
            repository: of,
            sync: destination.sync.clone(),
            destination: destination.destination.clone(),
            name,
        });
    }
    Ok(())
}

/// The capability scopes that `within` holds whole; none where it names nothing, and holds
/// every one.
fn scopes(
    run: &Run<'_>,
    config: &Config,
    destinations: &[DestinationId],
    within: Within<'_>,
    repository: Option<&Origin>,
) -> Result<Option<BTreeSet<String>>, Error> {
    if repository.is_none() && within.destination.is_none() {
        return Ok(None);
    }
    let mut scopes = BTreeSet::new();
    for id in destinations {
        let Some(repository) = repository else {
            scopes.extend(run.store.within(id)?.iter().map(Scope::key));
            continue;
        };
        let credential = &config.syncs[&id.sync].destinations[&id.destination].credential;
        let (instance, ..) = config.instance_of(credential);
        if let Some(replica) = run.store.replica(repository, id)? {
            scopes.insert(
                Scope::Repository {
                    instance: instance.to_string(),
                    key: replica.key.key,
                }
                .key(),
            );
        }
    }
    Ok(Some(scopes))
}

/// Lifts the downgrades outcomes recorded in `scopes`, or in every scope.
fn lift(
    run: &mut Run<'_>,
    scopes: Option<&BTreeSet<String>>,
    retried: &mut Retried,
) -> Result<(), Error> {
    for row in run.store.outcome_rows()? {
        if scopes.is_some_and(|scopes| !scopes.contains(&row.scope)) {
            continue;
        }
        let scope = Scope::parse(&row.scope);
        // Logged first, and its dependents queued again, before the row goes: an
        // interruption leaves it to lift again, never lifted without its entry.
        let capability = &row.lowered.capability;
        run.log_capability(&scope, capability, Some(&row.lowered.value), None)?;
        run.rerender(&scope, capability)?;
        run.store.lift(&row.scope, capability)?;
        tracing::info!(
            scope = %row.scope,
            "the capability {capability} is lifted: a person asked to retry"
        );
        retried.lifted.push(Lifted {
            scope: row.scope,
            capability: capability.clone(),
            reason: row.lowered.reason,
            lacking: row.lowered.lacking,
        });
    }
    Ok(())
}
