// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The account behind a credential, as its probe reads it: recorded at first use, and
//! checked at every probe since, since a token rotated for someone else's may see fewer
//! repositories, which would read as deletions (ST-17, CLI-14, ADR 0010). And the warning
//! before its token expires.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use jiff::{SignedDuration, Timestamp};
use strait_sdk::protocol::{Outcome, Probe, Side};

use super::namespaces::check_probe;
use super::{Connected, Run};
use crate::credential::Accepted;
use crate::pacing::budget::Account;
use crate::pacing::exchange::NoToken;
use crate::store::AccountStore;
use crate::{ConfiguredNamespace, Error, NamespaceError};

/// How often a token about to expire is warned of, however short the cycle.
const WARNED_EVERY: SignedDuration = SignedDuration::from_hours(24);

/// When each credential was last warned of in this process, which the queues share.
#[derive(Clone, Default)]
pub(crate) struct ExpiryWarnings(Rc<RefCell<BTreeMap<String, Timestamp>>>);

impl ExpiryWarnings {
    /// Whether `credential` is due a warning, which counts as given.
    fn due(&self, credential: &str, now: Timestamp) -> bool {
        let mut warned = self.0.borrow_mut();
        let due = warned
            .get(credential)
            .is_none_or(|last| now.duration_since(*last) >= WARNED_EVERY);
        if due {
            warned.insert(credential.to_string(), now);
        }
        due
    }
}

/// What a credential answered about a namespace, and the account it is.
pub(super) struct Reached {
    pub(super) probe: Probe,
    pub(super) account: Account,
}

impl Run<'_> {
    /// Probes a namespace with its credential, whose account shares its budgets with every
    /// other credential of it from then on (ENG-1). The expiry of a GitHub App's token is
    /// the engine's own to add: no connector sees it (GH-9).
    pub(super) async fn reach(
        &mut self,
        connected: &Connected,
        named: &ConfiguredNamespace,
    ) -> Result<Reached, Error> {
        let not_probed =
            |outcome| Error::Namespace(NamespaceError::NotProbed(named.clone(), outcome));
        // First, so that an App that gets no token says why.
        let token = connected.transport.token_expires_at().await;
        let expires_at = token.map_err(|no| match no {
            NoToken::Transient(error) => not_probed(Outcome::from(error)),
            NoToken::Refused(error) => Error::App {
                credential: connected.credential_key.clone(),
                error,
            },
        })?;
        let probed = connected.connector.probe(&named.namespace).await;
        let mut probe = self.settle(connected, probed)?.map_err(not_probed)?;
        probe.expires_at = expires_at.or(probe.expires_at);
        let account = connected.account(&probe);
        self.pacing
            .budgets()
            .bind(&connected.instance, &connected.credential_key, account);
        Ok(Reached { probe, account })
    }

    /// Refuses a credential that now resolves to another account than the one recorded,
    /// which stops `run` until a person accepts it (CLI-14). Accounts are named by id, never
    /// by login.
    pub(super) fn check_account(
        &self,
        connected: &Connected,
        account: Account,
    ) -> Result<(), Error> {
        let (instance, credential) = (&connected.instance, &connected.credential_key);
        match self.store.credential_account(instance, credential)? {
            Some(recorded) if recorded != account.to_string() => Err(Error::AccountChanged {
                credential: credential.clone(),
                recorded,
                found: account.to_string(),
            }),
            _ => Ok(()),
        }
    }

    /// Records the account a credential resolves to, at its first use on a namespace that
    /// takes it, and, where it writes, that Strait writes as it (ST-17).
    pub(super) fn record_account(
        &mut self,
        connected: &Connected,
        side: Side,
        reached: &Reached,
    ) -> Result<(), Error> {
        let (instance, credential) = (&connected.instance, &connected.credential_key);
        self.store
            .record_credential_account(instance, credential, &reached.account.to_string())?;
        if side == Side::Destination {
            self.store
                .record_written_as(instance, &reached.probe.account)?;
        }
        Ok(())
    }

    /// Warns of a token that expires within `expiry_warning` (ADR 0010), daily at most. A
    /// GitHub App's is the engine's to renew.
    pub(super) fn warn_of_expiry(&self, connected: &Connected, probe: &Probe) {
        let Some(expires_at) = probe.expires_at.filter(|_| !connected.transport.renews()) else {
            return;
        };
        let (credential, now) = (&connected.credential_key, self.clock.now());
        let left = expires_at.duration_since(now);
        if left <= self.config.expiry_warning() && self.expiry_warnings.due(credential, now) {
            tracing::warn!(
                %credential,
                %expires_at,
                days_left = left.as_hours().max(0) / 24,
                "the credential's token expires soon: replace it before then"
            );
        }
    }
}

impl Run<'_> {
    /// Records the account a credential resolves to now in place of the one recorded, where
    /// it is another (CLI-14, CLI-22). It is asked on every namespace the credential is for:
    /// an account a personal one refuses isn't accepted, since `run` would refuse it next;
    /// one that doesn't answer is no reason to refuse it, as long as another does.
    pub(crate) async fn accept_account(&mut self, credential: &str) -> Result<Accepted, Error> {
        let connected = self.connect(credential)?;
        let recorded = self
            .store
            .credential_account(&connected.instance, credential)?;
        let Some(before) = recorded else {
            return Err(Error::Usage(format!(
                "credentials.{credential} wasn't used yet: nothing waits to be accepted, and \
                 `strait run` records its account at first use"
            )));
        };
        let (mut now, mut failed) = (None, None);
        for named in self.namespaces_of(credential) {
            match self.reach(&connected, &named).await {
                Ok(reached) => {
                    let checked = check_probe(&named, credential, &reached.probe);
                    if let Err(Error::Namespace(NamespaceError::OtherAccount { .. })) = checked {
                        checked?;
                    }
                    now = Some(reached.account.to_string());
                }
                Err(error) => failed = failed.or(Some(error)),
            }
        }
        self.record_pacing()?;
        let Some(now) = now else {
            return Err(failed.unwrap_or_else(|| {
                Error::Usage(format!(
                    "no sync uses credentials.{credential}: nothing waits to be accepted"
                ))
            }));
        };
        if now == before {
            return Err(Error::Usage(format!(
                "credentials.{credential} still resolves to the account recorded ({before}): \
                 nothing waits to be accepted"
            )));
        }
        self.store
            .record_credential_account(&connected.instance, credential, &now)?;
        Ok(Accepted {
            credential: credential.to_string(),
            before,
            now,
        })
    }

    /// The namespaces of the syncs a credential reads or writes.
    fn namespaces_of(&self, credential: &str) -> Vec<ConfiguredNamespace> {
        let mut named = Vec::new();
        for (key, sync) in &self.config.syncs {
            if sync.source.credential == credential {
                named.push(ConfiguredNamespace {
                    side: Side::Source,
                    key: format!("syncs.{key}.source"),
                    namespace: sync.source.namespace(),
                });
            }
            for (name, destination) in &sync.destinations {
                if destination.credential == credential {
                    named.push(ConfiguredNamespace {
                        side: Side::Destination,
                        key: format!("syncs.{key}.destinations.{name}"),
                        namespace: destination.namespace(),
                    });
                }
            }
        }
        named
    }
}

impl Connected {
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
    fn a_credential_is_warned_of_daily() {
        let warnings = ExpiryWarnings::default();
        let start = Timestamp::from_second(1_000_000).unwrap();
        let after = |hours| start + SignedDuration::from_hours(hours);
        assert!(warnings.due("gh", start));
        assert!(!warnings.clone().due("gh", after(23)));
        assert!(warnings.due("fj", after(23)));
        assert!(warnings.due("gh", after(24)));
        assert!(!warnings.due("gh", after(25)));
    }
}
