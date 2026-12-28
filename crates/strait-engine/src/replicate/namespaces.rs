// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The namespaces of a sync, probed before anything is read or written, and the rules a
//! probe's answer must meet (GH-9, FJ-6, ADR 0017).

use std::collections::BTreeSet;

use strait_sdk::model::{ObjectKind, Visibility};
use strait_sdk::protocol::{
    AttachmentLimits, CapabilityLevel, CapabilityReason, NamespaceKind, Probe, ProbedNamespace,
    Side,
};

use super::capabilities::WIDENING;
use super::{Connected, Run};
use crate::store::{ConfigStore, NamespaceOf};
use crate::{ConfiguredNamespace, Error, NamespaceError, known};

impl Run<'_> {
    /// Probes a namespace with its credential and applies the rules (GH-9, FJ-6): it must
    /// answer, be of the configured kind, and a personal namespace must be the credential's
    /// own account, which must be the one recorded (CLI-14). Its kind, login and id are
    /// recorded at the first probe (ST-20), and it must have that id from then on when its
    /// login changes (CLI-12).
    pub(super) async fn probe(
        &mut self,
        connected: &Connected,
        named: &ConfiguredNamespace,
        of: NamespaceOf,
    ) -> Result<(ProbedNamespace, Declared), Error> {
        let probe = &self.reach(connected, named).await?;
        self.check_account(connected, named, probe)?;
        let declared = Declared {
            namespace_owner: probe.namespace_owner == Some(true),
            size: probe.repository_size_limit,
            push: probe.push_size_limit.map(|limit| limit.get()),
            object_formats: probe.object_formats.clone(),
            title: probe.title_limit.map(|limit| limit.get()),
            asset: probe.asset_size_limit.map(|limit| limit.get()),
            attachments: probe.attachments.clone(),
            readable: kind_fields(
                probe
                    .readable
                    .iter()
                    .map(|readable| (readable.kind, &readable.fields)),
            ),
            degraded: kind_fields(probe.degraded.iter().map(|of| (of.kind, &of.fields))),
            rendered: kind_fields(probe.rendered.iter().map(|of| (of.kind, &of.fields))),
            visibilities: probe.visibilities.clone(),
            lfs_server: probe.lfs,
            probe: probe.clone(),
        };
        let probed = check_probe(named, &connected.credential_key, probe)?;
        known::check_id(&self.store, &of, named, &probed)?;
        // A destination's is recorded once its role is checked too.
        if named.side == Side::Source {
            self.record_account(connected, named.side, probe)?;
        }
        self.warn_of_expiry(connected, probe);
        self.store
            .record_namespace(&of, &named.namespace, &probed)?;
        Ok((probed, declared))
    }
}

/// A probe's fields by kind, as pairs.
fn kind_fields<'a>(
    declared: impl Iterator<Item = (ObjectKind, &'a Vec<String>)>,
) -> BTreeSet<(ObjectKind, String)> {
    declared
        .flat_map(|(kind, fields)| fields.iter().map(move |field| (kind, field.clone())))
        .collect()
}

/// What a probe's answer allows (GH-9, FJ-6, CLI-11): a namespace that answers to the
/// configured login, of the configured kind; and for a personal namespace, a credential
/// whose account is that namespace, since a personal source is read only with its own
/// user's credential and a personal destination written only with its owner's, a site
/// administrator's refused too (ADR 0017). An account is named by its id, never its login.
pub(crate) fn check_probe(
    named: &ConfiguredNamespace,
    credential: &str,
    probe: &Probe,
) -> Result<ProbedNamespace, Error> {
    let kind = named.namespace.kind;
    let Some(namespace) = probe.namespace.clone() else {
        return Err(Error::Namespace(NamespaceError::Unresolved(named.clone())));
    };
    if namespace.kind != kind {
        return Err(Error::Namespace(NamespaceError::OtherKind {
            at: named.clone(),
            found: namespace.kind,
        }));
    }
    if kind == NamespaceKind::User && probe.account.id != namespace.id {
        return Err(Error::Namespace(NamespaceError::OtherAccount {
            at: named.clone(),
            credential: credential.to_string(),
            account: probe.account.id,
        }));
    }
    Ok(namespace)
}

/// What a destination asks of the account's role: one that can neither own nor create a
/// repository in an organization is refused (FJ-6), and so is one that can't change a
/// repository's visibility under a ceiling above private (GL-7, CLI-11).
pub(crate) fn check_role(
    named: &ConfiguredNamespace,
    ceiling: Visibility,
    probe: &Probe,
) -> Result<(), Error> {
    let role = || probe.role.clone().map(Box::new);
    if named.namespace.kind == NamespaceKind::Organization
        && probe.namespace_owner == Some(false)
        && probe.can_create == Some(false)
    {
        return Err(Error::Namespace(NamespaceError::NoRole {
            at: named.clone(),
            role: role(),
        }));
    }
    // An account whose role keeps it from changing a visibility could widen no replica,
    // nor narrow one a person widened: it is taken where every replica is private.
    let cannot_change_visibility = probe.lower.iter().any(|lower| {
        lower.capability == WIDENING
            && lower.level == CapabilityLevel::NotHeld
            && lower.reason == CapabilityReason::Role
    });
    if cannot_change_visibility && ceiling != Visibility::Private {
        return Err(Error::Namespace(NamespaceError::NoOwner {
            at: named.clone(),
            ceiling,
            role: role(),
        }));
    }
    Ok(())
}

/// What a probe declares of its instance besides the namespace: on a destination, whether
/// the account owns the namespace and the limits of what it takes; on a source, the fields
/// of each kind it reads (ENG-26).
pub(crate) struct Declared {
    pub(super) namespace_owner: bool,
    pub(super) size: Option<u64>,
    pub(super) push: Option<u64>,
    pub(super) object_formats: Vec<strait_sdk::model::ObjectFormat>,
    pub(super) title: Option<u64>,
    pub(super) asset: Option<u64>,
    pub(super) attachments: Option<AttachmentLimits>,
    readable: BTreeSet<(ObjectKind, String)>,
    /// On a destination, the fields of each kind it holds degraded whatever their value
    /// (ADR 0014).
    pub(super) degraded: BTreeSet<(ObjectKind, String)>,
    /// On a destination, those the engine writes on the fields line instead (ENG-48).
    pub(super) rendered: BTreeSet<(ObjectKind, String)>,
    /// On a destination, the visibilities a replica can take there, narrowest first
    /// (ENG-60).
    pub(super) visibilities: Vec<strait_sdk::model::Visibility>,
    /// On a destination, whether its instance runs an LFS server: unknown when the probe
    /// read nothing on it (GIT-24).
    pub(super) lfs_server: Option<bool>,
    /// The probe's whole answer, which its capabilities are recorded from (ENG-35).
    pub(super) probe: Probe,
}

impl Declared {
    /// The fields of `kind` the source declared readable.
    pub(super) fn readable(&self, kind: ObjectKind) -> BTreeSet<String> {
        self.readable
            .iter()
            .filter(|(of, _)| *of == kind)
            .map(|(_, field)| field.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use strait_sdk::protocol::{Namespace, Side};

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
            namespace_owner: None,
            can_create: None,
            role: None,
            expires_at: None,
            tier: None,
            bucket_limits: Vec::new(),
            asset_size_limit: None,
            version: None,
            keys_only: None,
            drift_check: None,
            lower: Vec::new(),
            repository_size_limit: None,
            push_size_limit: None,
            object_formats: Vec::new(),
            lfs: None,
            attachments: None,
            title_limit: None,
            visibilities: Vec::new(),
            readable: Vec::new(),
            degraded: Vec::new(),
            rendered: Vec::new(),
        }
    }

    fn configured(kind: NamespaceKind) -> Namespace {
        Namespace {
            kind,
            login: "ada".into(),
        }
    }

    fn named(side: Side, namespace: &Namespace) -> ConfiguredNamespace {
        let path = match side {
            Side::Source => "syncs.main.source",
            Side::Destination => "syncs.main.destinations.home",
        };
        ConfiguredNamespace {
            side,
            key: path.to_string(),
            namespace: namespace.clone(),
        }
    }

    #[test]
    fn a_personal_namespace_is_reached_only_with_its_own_account() {
        use NamespaceKind::User;
        let ada = configured(User);
        for side in [Side::Source, Side::Destination] {
            let own = check_probe(&named(side, &ada), "c", &probe(7, Some((User, 7))));
            assert_eq!(own.unwrap().id, 7);

            // Another account, a site administrator's included, is refused.
            let error = check_probe(&named(side, &ada), "c", &probe(1, Some((User, 7))))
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
            &probe(1, Some((Organization, 7))),
        );
        assert_eq!(probed.unwrap().kind, Organization);
    }

    #[test]
    fn a_namespace_of_the_other_kind_is_refused() {
        use NamespaceKind::{Organization, User};
        let error = check_probe(
            &named(Side::Source, &configured(Organization)),
            "c",
            &probe(7, Some((User, 7))),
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
            &probe(7, Some((Organization, 7))),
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
            &probe(7, None),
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
            &probe(7, None),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            "syncs.main.source (org \"ada\") doesn't resolve; nothing was changed"
        );
    }
}
