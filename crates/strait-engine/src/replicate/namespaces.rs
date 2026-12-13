// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The namespaces of a sync, probed before anything is read or written, and the rules a
//! probe's answer must meet (GH-9, FJ-6, ADR 0017).

use strait_sdk::protocol::{Namespace, NamespaceKind, Probe, ProbedNamespace, Side};

use super::{Connected, Run};
use crate::Error;
use crate::pacing::budget::Account;
use crate::store::{ConfigStore, NamespaceOf};

impl Run<'_> {
    /// Probes a namespace with its credential and applies the rules (GH-9, FJ-6): it must
    /// answer, be of the configured kind, and a personal namespace must be the credential's
    /// own account. Its kind, login and id are recorded at the first probe (ST-20).
    pub(super) async fn probe(
        &mut self,
        connected: &Connected,
        named: &Named<'_>,
        of: NamespaceOf,
    ) -> Result<(ProbedNamespace, Limits), Error> {
        let probed = connected.connector.probe(named.namespace).await;
        let probe = self
            .settle(connected, probed)?
            .map_err(|outcome| Error::Namespace(format!("{named} wasn't probed: {outcome}")))?;
        // Credentials of one account share its budgets (ENG-1). Every credential kind so
        // far is a user's token; an App installation will bind as an installation.
        self.pacing.budgets().bind(
            &connected.instance,
            &connected.credential_key,
            Account::User(probe.account.id),
        );
        let limits = Limits {
            size: probe.repository_size_limit,
            title: probe.title_limit.map(|limit| limit.get()),
        };
        let probed = check_probe(named, &connected.credential_key, probe)?;
        self.store.record_namespace(&of, named.namespace, &probed)?;
        Ok((probed, limits))
    }
}

/// A namespace of a sync, by the configuration key that names it.
pub(super) struct Named<'a> {
    pub(super) side: Side,
    /// `syncs.<key>.source` or `syncs.<key>.destinations.<key>`.
    pub(super) path: &'a str,
    pub(super) namespace: &'a Namespace,
}

/// The namespace as a process log may name it: by its configuration key, and by its login
/// only for an organization. A user's login identifies a person, and a log line never
/// carries one (ADR 0016).
impl std::fmt::Display for Named<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.namespace.kind {
            NamespaceKind::Organization => {
                write!(f, "{} (org {:?})", self.path, self.namespace.login)
            }
            NamespaceKind::User => write!(f, "{} (user)", self.path),
        }
    }
}

/// What a probe's answer allows (GH-9, FJ-6, CLI-11): a namespace that answers to the
/// configured login, of the configured kind; and for a personal namespace, a credential
/// whose account is that namespace, since a personal source is read only with its own
/// user's credential and a personal destination written only with its owner's, a site
/// administrator's refused too (ADR 0017). An account is named by its id, never its login.
fn check_probe(
    named: &Named<'_>,
    credential: &str,
    probe: Probe,
) -> Result<ProbedNamespace, Error> {
    let kind = named.namespace.kind;
    let Some(namespace) = probe.namespace else {
        return Err(Error::Namespace(format!(
            "{named} doesn't resolve; nothing was changed"
        )));
    };
    if namespace.kind != kind {
        return Err(Error::Namespace(format!(
            "{}: {} names {}, not {}: name it with {}",
            named.path,
            kind.config_key(),
            with_article(namespace.kind),
            with_article(kind),
            namespace.kind.config_key(),
        )));
    }
    if kind == NamespaceKind::User && probe.account.id != namespace.id {
        let rule = match named.side {
            Side::Source => "is read only with that user's own credential",
            Side::Destination => "is written only with its owner's own credential",
        };
        return Err(Error::Namespace(format!(
            "{named} {rule}, and credentials.{credential} is another account (id {})",
            probe.account.id
        )));
    }
    Ok(namespace)
}

fn with_article(kind: NamespaceKind) -> &'static str {
    match kind {
        NamespaceKind::Organization => "an organization",
        NamespaceKind::User => "a user",
    }
}

/// What a destination's probe reports it takes.
pub(crate) struct Limits {
    pub(super) size: Option<u64>,
    pub(super) title: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe(account: u64, namespace: Option<(NamespaceKind, u64)>) -> Probe {
        Probe {
            account: strait_sdk::protocol::Account {
                id: account,
                login: format!("account-{account}"),
            },
            namespace: namespace.map(|(kind, id)| ProbedNamespace {
                kind,
                login: "ada".into(),
                id,
                node_id: None,
            }),
            repository_size_limit: None,
            title_limit: None,
        }
    }

    fn configured(kind: NamespaceKind) -> Namespace {
        Namespace {
            kind,
            login: "ada".into(),
        }
    }

    fn named<'a>(side: Side, namespace: &'a Namespace) -> Named<'a> {
        let path = match side {
            Side::Source => "syncs.main.source",
            Side::Destination => "syncs.main.destinations.home",
        };
        Named {
            side,
            path,
            namespace,
        }
    }

    #[test]
    fn a_personal_namespace_is_reached_only_with_its_own_account() {
        use NamespaceKind::User;
        let ada = configured(User);
        for side in [Side::Source, Side::Destination] {
            let own = check_probe(&named(side, &ada), "c", probe(7, Some((User, 7))));
            assert_eq!(own.unwrap().id, 7);

            // Another account, a site administrator's included, is refused.
            let error = check_probe(&named(side, &ada), "c", probe(1, Some((User, 7))))
                .unwrap_err()
                .to_string();
            let expected = match side {
                Side::Source => {
                    "syncs.main.source (user) is read only with that user's own credential, \
                     and credentials.c is another account (id 1)"
                }
                Side::Destination => {
                    "syncs.main.destinations.home (user) is written only with its owner's own \
                     credential, and credentials.c is another account (id 1)"
                }
            };
            assert_eq!(error, expected);
            assert!(
                !error.contains("ada") && !error.contains("account-1"),
                "no login"
            );
        }
    }

    #[test]
    fn an_organization_is_reached_with_any_account_that_can() {
        use NamespaceKind::Organization;
        let acme = configured(Organization);
        let probed = check_probe(
            &named(Side::Source, &acme),
            "c",
            probe(1, Some((Organization, 7))),
        );
        assert_eq!(probed.unwrap().kind, Organization);
    }

    #[test]
    fn a_namespace_of_the_other_kind_is_refused() {
        use NamespaceKind::{Organization, User};
        let error = check_probe(
            &named(Side::Source, &configured(Organization)),
            "c",
            probe(7, Some((User, 7))),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            "syncs.main.source: org names a user, not an organization: name it with user"
        );
        let error = check_probe(
            &named(Side::Destination, &configured(User)),
            "c",
            probe(7, Some((Organization, 7))),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            "syncs.main.destinations.home: user names an organization, not a user: name it \
             with org"
        );
    }

    #[test]
    fn a_namespace_that_doesnt_resolve_is_named_by_its_key_and_an_organization_by_its_name() {
        let error = check_probe(
            &named(Side::Destination, &configured(NamespaceKind::User)),
            "c",
            probe(7, None),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            "syncs.main.destinations.home (user) doesn't resolve; nothing was changed"
        );
        let error = check_probe(
            &named(Side::Source, &configured(NamespaceKind::Organization)),
            "c",
            probe(7, None),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            "syncs.main.source (org \"ada\") doesn't resolve; nothing was changed"
        );
    }
}
