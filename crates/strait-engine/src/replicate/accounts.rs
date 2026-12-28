// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The account behind a credential, as its probe reads it: recorded at first use, and
//! checked at every probe since, since a token rotated for someone else's may see fewer
//! repositories, which would read as deletions (ST-17, CLI-14, ADR 0010). And the warning
//! before its token expires.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use strait_sdk::protocol::{Outcome, Probe, Role, Side};

use super::namespaces::check_probe;
use super::{Connected, Run};
use crate::pacing::Pacing;
use crate::pacing::budget::Account;
use crate::store::AccountStore;
use crate::{ConfiguredNamespace, Error, NamespaceError};

/// The credentials whose token is about to expire, as far as this process has said, which the
/// queues share. Like any condition, it is said when it begins and when it clears (ADR 0016).
#[derive(Clone, Default)]
pub(crate) struct ExpiryWarnings(Rc<RefCell<BTreeSet<String>>>);

impl ExpiryWarnings {
    /// Notes whether `credential` expires `soon`, and says whether that is news.
    fn changes(&self, credential: &str, soon: bool) -> bool {
        let mut warned = self.0.borrow_mut();
        match soon {
            true => warned.insert(credential.to_string()),
            false => warned.remove(credential),
        }
    }
}

impl Run<'_> {
    /// Probes a namespace with its credential, whose account shares its budgets with every
    /// other credential of it from then on (ENG-1).
    pub(super) async fn reach(
        &mut self,
        connected: &Connected,
        named: &ConfiguredNamespace,
    ) -> Result<Probe, Error> {
        let probed = connected.probe(named).await?;
        let probe = self
            .settle(connected, probed)?
            .map_err(|outcome| not_probed(named, outcome))?;
        connected.share_budgets(self.pacing, &probe);
        Ok(probe)
    }

    /// Refuses a credential that now resolves to another account than the one recorded,
    /// which stops `run` until a person accepts it (CLI-14). It waits for them unless the
    /// namespace takes no such account: accepted, `run` would only refuse it there.
    pub(super) fn check_account(
        &mut self,
        connected: &Connected,
        named: &ConfiguredNamespace,
        probe: &Probe,
    ) -> Result<(), Error> {
        let mut changed = connected.check_account(&self.store, named, probe);
        if let Err(Error::AccountChanged {
            found,
            refused: None,
            waits,
            ..
        }) = &mut changed
        {
            let now = self.clock.now();
            self.store.record_found_account(
                &connected.instance,
                &connected.credential_key,
                *found,
                now,
            )?;
            *waits = true;
        }
        changed
    }

    /// Records the account a credential resolves to, once a namespace takes it, and, where it
    /// writes, that Strait writes as it (ST-17).
    pub(super) fn record_account(
        &mut self,
        connected: &Connected,
        side: Side,
        probe: &Probe,
    ) -> Result<(), Error> {
        let (instance, credential) = (&connected.instance, &connected.credential_key);
        self.store
            .record_credential_account(instance, credential, connected.account(probe))?;
        if side == Side::Destination {
            self.store.record_written_as(instance, &probe.account)?;
        }
        Ok(())
    }

    /// Warns of a token that expires within `expiry_warning` (ADR 0010), and says when it no
    /// longer does. A GitHub App's is the engine's to renew.
    pub(super) fn warn_of_expiry(&self, connected: &Connected, probe: &Probe) {
        let (credential, now) = (&connected.credential_key, self.clock.now());
        let renewed = connected.transport.installation().is_some();
        let expires_at = probe.expires_at.filter(|expires_at| {
            !renewed && expires_at.duration_since(now) <= self.config.expiry_warning()
        });
        if !self
            .expiry_warnings
            .changes(credential, expires_at.is_some())
        {
            return;
        }
        match expires_at {
            Some(expires_at) => tracing::warn!(
                %credential,
                %expires_at,
                days_left = expires_at.duration_since(now).as_hours().max(0) / 24,
                "the credential's token expires soon: replace it before then"
            ),
            None => tracing::warn!(%credential, "the credential's token no longer expires soon"),
        }
    }
}

/// A namespace whose probe didn't answer.
pub(crate) fn not_probed(named: &ConfiguredNamespace, outcome: Outcome) -> Error {
    Error::Namespace(NamespaceError::NotProbed(named.clone(), outcome))
}

impl Connected {
    /// Probes a namespace with the credential, and records nothing: refused before a request
    /// where the connector doesn't take its side. The expiry of a GitHub App's token is the
    /// engine's own to add: no connector sees it (GH-9, ADR 0011).
    pub(crate) async fn probe(
        &self,
        named: &ConfiguredNamespace,
    ) -> Result<Result<Probe, Outcome>, Error> {
        let manifest = self.connector.manifest();
        let role = match named.side {
            Side::Source => Role::Source,
            Side::Destination => Role::Destination,
        };
        if !manifest.roles.contains(&role) {
            return Err(Error::Namespace(NamespaceError::OtherSide {
                at: named.clone(),
                kind: manifest.id,
            }));
        }
        // Before the probe, so that an App that gets no token says why.
        let token = self.transport.token_expires_at().await;
        let expires_at =
            token.map_err(|no| self.no_token(no, |outcome| not_probed(named, outcome)))?;
        let probed = self.connector.probe(&named.namespace).await;
        Ok(probed.map(|mut probe| {
            probe.expires_at = expires_at.or(probe.expires_at);
            probe
        }))
    }

    /// Refuses the account behind the credential when it isn't the one `store` recorded.
    pub(crate) fn check_account(
        &self,
        store: &impl AccountStore,
        named: &ConfiguredNamespace,
        probe: &Probe,
    ) -> Result<(), Error> {
        let credential = &self.credential_key;
        let account = self.account(probe);
        let recorded = match store.credential_account(&self.instance, credential)? {
            Some(recorded) if recorded.account != account => recorded,
            _ => return Ok(()),
        };
        let refused = match check_probe(named, credential, probe) {
            Err(Error::Namespace(refused @ NamespaceError::OtherAccount { .. })) => {
                Some(Box::new(refused))
            }
            _ => None,
        };
        Err(Error::AccountChanged {
            credential: credential.clone(),
            recorded: recorded.account,
            found: account,
            refused,
            waits: recorded.found == Some(account),
        })
    }

    /// Has the credential share its budgets with every other of the account a probe found.
    pub(crate) fn share_budgets(&self, pacing: &Pacing, probe: &Probe) {
        let account = self.account(probe);
        pacing
            .budgets()
            .bind(&self.instance, &self.credential_key, account);
    }

    /// The account a probe shows the credential to be: a GitHub App's is its installation,
    /// which has budgets of its own (ENG-1), and any other the token's user.
    fn account(&self, probe: &Probe) -> Account {
        match self.transport.installation() {
            Some(installation) => Account::Installation(installation),
            None => Account::User(probe.account.id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_about_to_expire_is_news_once_until_it_no_longer_is() {
        let warnings = ExpiryWarnings::default();
        assert!(!warnings.changes("gh", false));
        assert!(warnings.changes("gh", true));
        assert!(!warnings.clone().changes("gh", true), "the queues share it");
        assert!(warnings.changes("fj", true));
        assert!(warnings.changes("gh", false), "replaced");
        assert!(warnings.changes("gh", true));
    }
}
