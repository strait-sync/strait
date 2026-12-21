// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `strait retry [<repo>] [--destination <d>]` (ENG-38, PROTO-32, ADR 0015, ADR 0016): lifts
//! the capability downgrades outcomes recorded within its scope, for when a person fixed what
//! the destination refused, a token's scopes or a setting, which no probe result shows. The
//! copies depending on each are queued again, and the next cycle writes them. It reads
//! nothing by itself.
//!
//! A downgrade is within the scope when the scope holds it whole: a bare `retry` holds every
//! scope; `--destination` its namespace and its replicas; a repository its replicas, on that
//! destination alone with both. An instance's downgrade concerns every destination there,
//! and only a bare `retry` lifts it. A probe's own rows are never lifted: only another probe
//! changes them (ENG-38).

use std::collections::BTreeSet;

use crate::config::Config;
use crate::pacing::Pacing;
use crate::replica::destination_id;
use crate::replicate::Run;
use crate::store::{CapabilityStore, DestinationId, RepositoryStore, Scope};
use crate::{DataDir, Error, Registry, address};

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

/// Lifts the outcome downgrades within the scope `address` and `destination` name, every
/// one where they name none, and queues again what depends on them.
pub async fn retry(
    config: &Config,
    data: &DataDir,
    registry: &Registry,
    pacing: &Pacing,
    address: Option<&str>,
    destination: Option<&str>,
) -> Result<Vec<Lifted>, Error> {
    let mut run = Run::open(config, data, registry, pacing).await?;
    let destinations: Vec<DestinationId> = match destination {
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
    let within: Option<BTreeSet<String>> = match (address, destination) {
        (None, None) => None,
        (None, Some(_)) => {
            let mut within = BTreeSet::new();
            for id in &destinations {
                within.extend(run.store.within(id)?.iter().map(Scope::key));
            }
            Some(within)
        }
        (Some(address), _) => {
            let repository = address::resolve(&run.store, address)?;
            let mut within = BTreeSet::new();
            for id in &destinations {
                let credential = &config.syncs[&id.sync].destinations[&id.destination].credential;
                let (instance, ..) = config.instance_of(credential);
                if let Some(replica) = run.store.replica(&repository.origin, id)? {
                    within.insert(
                        Scope::Repository {
                            instance: instance.to_string(),
                            key: replica.key.key,
                        }
                        .key(),
                    );
                }
            }
            Some(within)
        }
    };
    let mut lifted = Vec::new();
    for row in run.store.outcome_rows()? {
        if within
            .as_ref()
            .is_some_and(|within| !within.contains(&row.scope))
        {
            continue;
        }
        let Some(scope) = Scope::parse(&row.scope) else {
            continue;
        };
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
        lifted.push(Lifted {
            scope: row.scope,
            capability: capability.clone(),
            reason: row.lowered.reason,
            lacking: row.lowered.lacking,
        });
    }
    Ok(lifted)
}
