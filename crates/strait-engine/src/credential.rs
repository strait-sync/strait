// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `strait credential accept <key>` (CLI-14, CLI-22, ADR 0010): a credential that resolves to
//! another account than the one recorded stops `run`, until a person says that the new one is
//! meant. The command asks the forge whose the credential is, rather than wait for `run` to
//! find out, and writes nothing there.

use crate::config::Config;
use crate::pacing::Pacing;
use crate::replicate::Run;
use crate::{DataDir, Error, Registry};

/// A credential whose new account was accepted: both accounts by id, `user:<id>` or
/// `installation:<id>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accepted {
    pub credential: String,
    pub before: String,
    pub now: String,
}

/// Records the account `credential`, a key of the configuration, resolves to now. Refused
/// where nothing waits for it: an account that hasn't changed, or a credential not used yet.
pub async fn accept(
    config: &Config,
    data: &DataDir,
    registry: &Registry,
    pacing: &Pacing,
    credential: &str,
) -> Result<Accepted, Error> {
    if !config.credentials.contains_key(credential) {
        return Err(Error::Usage(format!(
            "no credential {credential:?} in the configuration"
        )));
    }
    let mut run = Run::open(config, data, registry, pacing).await?;
    run.accept_account(credential).await
}
