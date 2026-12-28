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
use std::path::{Path, PathBuf};

use jiff::SignedDuration;
use strait_sdk::model::Visibility;

pub use crate::mounts::Mounts;

use crate::config::Config;
use crate::pacing::Pacing;
use crate::pacing::transport;
use crate::registry::Registry;
use crate::replicate::{Connecting, check_probe, check_role, not_probed};
use crate::store::{ConfigStore, PacingStore, Sqlite};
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

/// What every load of a configuration warns of (CLI-11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Warning {
    /// The data directory is on a filesystem of this type (ST-4).
    NetworkFilesystem { data_dir: PathBuf, kind: String },
}

impl Warning {
    /// The warning a data directory calls for, if any.
    pub fn of_data_dir(data_dir: &Path, mounts: &Mounts) -> Option<Warning> {
        let kind = mounts.network(data_dir)?;
        Some(Warning::NetworkFilesystem {
            data_dir: data_dir.to_path_buf(),
            kind,
        })
    }
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Warning::NetworkFilesystem { data_dir, kind } => write!(
                f,
                "the data directory {} is on a network filesystem ({kind}), where the state can \
                 be corrupted: move it to a local one",
                data_dir.display()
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
    if let Some(store) = Sqlite::read(&data_dir::state_file(data_dir))? {
        let refused = known::refusals(&known::keys_of(config), &store.known_config_keys()?);
        refusals.extend(refused.into_iter().map(Error::Config));
        // What a run spent and the forges that failed it count for the check too (ENG-1,
        // ENG-13). Another release's state may hold them otherwise.
        if store.is_current()? {
            pacing.backoff().restore(store.failure_starts()?);
            pacing.budgets().restore(store.budgets()?);
        }
    }
    let http = transport::http();
    let connecting = Connecting {
        config,
        registry,
        pacing,
        http: &http,
    };
    for (key, sync) in &config.syncs {
        let named = ConfiguredNamespace::source(key, sync.source.namespace());
        let probed = probe(connecting, &sync.source.credential, &named, None);
        refusals.extend(probed.await.err());
        for (name, destination) in &sync.destinations {
            let named = ConfiguredNamespace::destination(key, name, destination.namespace());
            let ceiling = Some(destination.ceiling());
            let probed = probe(connecting, &destination.credential, &named, ceiling);
            refusals.extend(probed.await.err());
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

/// Probes a namespace, and applies the rules a run does (GH-9, FJ-6, GL-7): on a destination,
/// what its ceiling asks of the account's role too.
async fn probe(
    connecting: Connecting<'_>,
    credential: &str,
    named: &ConfiguredNamespace,
    ceiling: Option<Visibility>,
) -> Result<(), Error> {
    let connected = connecting.connect(credential, None)?;
    let until = connecting.pacing.clock().now() + PATIENCE;
    connected.wait_until(until);
    let probed = connected.ask(named).await?;
    let probe = probed.map_err(|outcome| not_probed(named, outcome))?;
    connected.share_budgets(connecting.pacing, &probe);
    check_probe(named, credential, &probe)?;
    match ceiling {
        Some(ceiling) => check_role(named, ceiling, &probe),
        None => Ok(()),
    }
}
