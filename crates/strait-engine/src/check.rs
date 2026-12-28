// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `strait config check` (CLI-3, CLI-11, CLI-12): what a run would refuse of a configuration,
//! all of it at once, without a run. It changes nothing: it reads the state without the writer
//! lock, beside a daemon that holds it, and what its probes find is recorded nowhere.
//!
//! What the file alone shows is refused as it is parsed ([`Config::load`]). This is the rest:
//! the keys the state knows, and what a probe of each namespace says of it, of its credential
//! and of the account's role there.

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use jiff::SignedDuration;
use strait_sdk::protocol::Probe;

pub use crate::mounts::Mounts;

use crate::config::Config;
use crate::pacing::Pacing;
use crate::pacing::transport;
use crate::registry::Registry;
use crate::replicate::{Connecting, check_probe, check_role, not_probed};
use crate::store::{ConfigStore, DestinationId, NamespaceOf, PacingStore, Sqlite};
use crate::{ConfiguredNamespace, Error, data_dir, known};

/// How long the check waits, at most, for the rate limits and the backoffs a run left: past
/// it, it says what it couldn't probe.
const PATIENCE: SignedDuration = SignedDuration::from_mins(1);

/// What a check found.
#[derive(Debug, Default)]
pub struct Checked {
    /// What a run goes on through.
    pub warnings: Vec<Warning>,
    /// What a run refuses, whole or for one sync or destination, and what couldn't be probed.
    pub refusals: Vec<Error>,
}

/// What every load of a configuration warns of (CLI-11). A load logs it, so that it names no
/// path, which may hold a person's login (ADR 0016).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Warning {
    /// The data directory is on a network filesystem of this type (ST-4).
    NetworkFilesystem(String),
}

impl Warning {
    /// The warning a data directory calls for, if any.
    pub fn of_data_dir(data_dir: &Path, mounts: &Mounts) -> Option<Warning> {
        mounts.network(data_dir).map(Warning::NetworkFilesystem)
    }
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Warning::NetworkFilesystem(kind) => write!(
                f,
                "the data directory is on a network filesystem ({kind}), where the state can be \
                 corrupted: move it to a local one"
            ),
        }
    }
}

/// Checks a configuration against the state in `data_dir`, if there is one, and against the
/// forges it names.
pub async fn check(
    config: &Config,
    data_dir: &Path,
    registry: &Registry,
    pacing: &Pacing,
    mounts: &Mounts,
) -> Result<Checked, Error> {
    let mut refusals = Vec::new();
    let store = Sqlite::read(&data_dir::state_file(data_dir))?;
    if let Some(store) = &store {
        let refused = known::refusals(&known::keys_of(config), &store.known_config_keys()?);
        refusals.extend(refused.into_iter().map(Error::Config));
    }
    // An earlier release's state may lack the rest, which the next run brings to this one's.
    let current = match &store {
        Some(store) if store.is_current()? => Some(store),
        _ => None,
    };
    if let Some(store) = current {
        // What a run spent and the forges that failed it count for the check too (ENG-1,
        // ENG-13).
        pacing.backoff().restore(store.failure_starts()?);
        pacing.budgets().restore(store.budgets()?);
    }
    let http = transport::http();
    let probing = Probing {
        connecting: Connecting {
            config,
            registry,
            pacing,
            http: &http,
        },
        known: store.as_ref(),
        accounts: current,
    };
    for (key, sync) in &config.syncs {
        let named = ConfiguredNamespace::source(key, sync.source.namespace());
        let of = NamespaceOf::Source(key.clone());
        let probed = probing.probe(&sync.source.credential, &named, &of);
        refusals.extend(probed.await.err());
        for (name, destination) in &sync.destinations {
            let named = ConfiguredNamespace::destination(key, name, destination.namespace());
            let of = NamespaceOf::Destination(DestinationId {
                sync: key.clone(),
                destination: name.clone(),
            });
            let probed = probing.probe(&destination.credential, &named, &of).await;
            let refused =
                probed.and_then(|probe| check_role(&named, destination.ceiling(), &probe));
            refusals.extend(refused.err());
        }
    }
    // A credential that can't be used is refused once, however many namespaces it reaches.
    let mut said = BTreeSet::new();
    refusals.retain(|refusal| said.insert(refusal.to_string()));
    Ok(Checked {
        warnings: Warning::of_data_dir(data_dir, mounts).into_iter().collect(),
        refusals,
    })
}

/// What the namespaces of a configuration are probed with, and checked against.
struct Probing<'a> {
    connecting: Connecting<'a>,
    /// The state, for the namespaces it knows.
    known: Option<&'a Sqlite>,
    /// The state, for the accounts it recorded: none where it may lack them.
    accounts: Option<&'a Sqlite>,
}

impl Probing<'_> {
    /// Probes a namespace, and applies the rules a run does on either side (GH-9, FJ-6,
    /// CLI-12, CLI-14).
    async fn probe(
        &self,
        credential: &str,
        named: &ConfiguredNamespace,
        of: &NamespaceOf,
    ) -> Result<Probe, Error> {
        let pacing = self.connecting.pacing;
        let connected = self.connecting.connect(credential, None)?;
        connected.wait_until(pacing.clock().now() + PATIENCE);
        let probed = connected.probe(named).await?;
        let probe = probed.map_err(|outcome| not_probed(named, outcome))?;
        connected.share_budgets(pacing, &probe);
        if let Some(store) = self.accounts {
            connected.check_account(store, named, &probe)?;
        }
        let probed = check_probe(named, credential, &probe)?;
        if let Some(store) = self.known {
            known::check_id(store, of, named, &probed)?;
        }
        Ok(probe)
    }
}
