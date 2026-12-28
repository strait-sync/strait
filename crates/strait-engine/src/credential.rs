// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `strait credential accept <key>` (CLI-14, CLI-22, ADR 0010): a credential that resolves to
//! another account than the one recorded stops `run`, until a person says that the new one is
//! meant. The command takes the account `run` found, and asks no forge: it reads no secret,
//! which a service manager may give to the service alone.

use crate::config::Config;
use crate::pacing::budget::Account;
use crate::store::{AccountStore, Recorded, Sqlite};
use crate::{DataDir, Error, known};

/// A credential whose new account was accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accepted {
    pub credential: String,
    pub before: Account,
    pub now: Account,
}

/// Records the account that `run` found behind `credential`, a key of the configuration, as
/// its own. Refused where none waits for it.
pub fn accept(config: &Config, data: &DataDir, credential: &str) -> Result<Accepted, Error> {
    let Some(configured) = config.credentials.get(credential) else {
        return Err(Error::Usage(format!(
            "no credential {credential:?} in the configuration"
        )));
    };
    let mut store = Sqlite::open(&data.state_file())?;
    known::check(&store, &known::keys_of(config))?;
    let recorded = store.credential_account(&configured.instance, credential)?;
    let Some(Recorded {
        account: before,
        found: Some(now),
    }) = recorded
    else {
        return Err(Error::Usage(format!(
            "`strait run` found no other account behind credentials.{credential}: nothing \
             waits to be accepted"
        )));
    };
    store.record_credential_account(&configured.instance, credential, now)?;
    Ok(Accepted {
        credential: credential.to_string(),
        before,
        now,
    })
}
