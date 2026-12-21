// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Capabilities: the engine plans on manifest ∩ probe ∩ configuration (ENG-35). Each
//! capability varies at the scope its connector's manifest states, the instance by default
//! (PROTO-30, ADR 0014). A probe's result is recorded per scope with its hash, and what it
//! found lower than full as rows; a refusal, or a field a write's read-back found dropped,
//! downgrades its capability for its scope, recorded once (ENG-37). A downgrade is lifted
//! only by a probe whose result hash differs from the one recorded with it, or by
//! `strait retry` in its scope, and the copies whose rendering depends on it are queued
//! again (ENG-38). The rows outlive a restart (ST-A3).
//!
//! The namespace probe runs at each sweep. The container probes, one per replica a
//! destination holds, run at start, when the instance's version or the account changes, and
//! daily, as their (instance, credential) last found it; and for a replica that joins with
//! none recorded, one Strait didn't create (ENG-36). No probe reads a replica's content:
//! the engine never runs a drift check (ENG-34, SCOPE-6).

use jiff::SignedDuration;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{
    CapabilityLevel, CapabilityScopeKind, LowerCapability, NamespaceKind, Outcome, ProbeContainer,
    ProbedContainer, ReplicaKey,
};

use super::namespaces::Declared;
use super::{Destination, Run};
use crate::store::{CapabilityStore, Lowered, Probed, Scope, Trigger};
use crate::sync_log::{Entry, Kind};
use crate::{ConfiguredNamespace, Error, NamespaceError};

/// How long the container probes' result stands before they run again (ENG-36).
const DAILY: SignedDuration = SignedDuration::from_hours(24);

/// The capability an instance that keeps repositories private lacks: widening a replica,
/// named as the field a written item drops (FJ-18).
pub(crate) const WIDENING: &str = "repository.visibility";
/// A replica's settings and its archiving, which take Admin on it (FJ-6).
pub(crate) const SETTINGS: &str = "replica_settings";
pub(crate) const ARCHIVING: &str = "repository.archived";
/// An issue's milestone, rendered on its fields line where the replica keeps none
/// (ENG-48).
pub(crate) const MILESTONE: &str = "issue.milestone";

/// Why an outcome lowered a capability.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Why<'a> {
    /// A write's read-back found the field dropped.
    Dropped,
    /// The destination refused it, naming the token scopes lacking, if any.
    Refused { token_scopes: &'a [String] },
}

impl Destination {
    /// The scopes a capability of this destination may be lowered in, the widest first:
    /// its instance, its namespace once probed, and `replica` when there is one.
    pub(crate) fn scopes(&self, replica: Option<&str>) -> Vec<String> {
        let instance = &self.connected.instance;
        let mut scopes = vec![
            Scope::Instance {
                instance: instance.clone(),
            }
            .key(),
        ];
        if let Some(id) = self.namespace_id {
            scopes.push(
                Scope::Namespace {
                    instance: instance.clone(),
                    id,
                }
                .key(),
            );
        }
        if let Some(key) = replica {
            scopes.push(
                Scope::Repository {
                    instance: instance.clone(),
                    key: key.to_string(),
                }
                .key(),
            );
        }
        scopes
    }

    /// The scope `capability` varies at, as the destination connector's manifest states
    /// it, or `default` where it states none: for `replica`, or the namespace where there is
    /// none, and the instance where the namespace's id isn't known yet.
    pub(crate) fn scope_of(
        &self,
        capability: &str,
        replica: Option<&str>,
        default: CapabilityScopeKind,
    ) -> Scope {
        let declared = self
            .connected
            .connector
            .manifest()
            .capabilities
            .into_iter()
            .find(|declared| declared.name == capability)
            .map_or(default, |declared| declared.scope);
        let instance = self.connected.instance.clone();
        match (declared, replica, self.namespace_id) {
            (CapabilityScopeKind::Repository, Some(key), _) => Scope::Repository {
                instance,
                key: key.to_string(),
            },
            (CapabilityScopeKind::Instance, _, _) | (_, _, None) => Scope::Instance { instance },
            (_, _, Some(id)) => Scope::Namespace { instance, id },
        }
    }
}

/// A probe's capabilities lower than full, as rows hold them.
fn lowered(lower: &[LowerCapability]) -> Vec<Lowered> {
    lower
        .iter()
        .map(|lower| Lowered {
            capability: lower.capability.clone(),
            value: match lower.level {
                CapabilityLevel::Degraded => "degraded",
                CapabilityLevel::NotHeld => "not_held",
            }
            .to_string(),
            reason: lower.reason.to_string(),
            lacking: None,
        })
        .collect()
}

impl Run<'_> {
    /// Whether `capability` is lower than full on `destination`, for `replica` when there
    /// is one, in any scope that holds it.
    pub(crate) fn lowered(
        &self,
        destination: &Destination,
        replica: Option<&str>,
        capability: &str,
    ) -> Result<bool, Error> {
        Ok(self
            .store
            .lowered(&destination.scopes(replica), capability)?)
    }

    /// Downgrades `capability` on `destination` for an outcome, for its scope (ENG-37):
    /// recorded and logged once, and the copies depending on it queued again, to be
    /// rewritten with the field's rendering or without the field. Whether it was full
    /// before.
    pub(crate) fn downgrade(
        &mut self,
        destination: &Destination,
        replica: Option<&str>,
        capability: &str,
        why: Why<'_>,
    ) -> Result<bool, Error> {
        let (default, reason, lacking) = match why {
            Why::Dropped => (CapabilityScopeKind::Instance, "dropped", None),
            Why::Refused { token_scopes } => (
                CapabilityScopeKind::Organization,
                "refused",
                (!token_scopes.is_empty()).then(|| token_scopes.join(" ")),
            ),
        };
        let scope = destination.scope_of(capability, replica, default);
        let row = Lowered {
            capability: capability.to_string(),
            value: "downgraded".to_string(),
            reason: reason.to_string(),
            lacking: lacking.clone(),
        };
        if !self.store.downgrade(&scope.key(), &row, self.clock.now())? {
            return Ok(false);
        }
        self.log_capability(&scope, capability, None, Some("downgraded"))?;
        let lacking = lacking.map_or(String::new(), |scopes| {
            format!(", the token lacking {scopes}")
        });
        tracing::warn!(
            scope = %scope.key(),
            destination = %destination.id.destination,
            "the capability {capability} is downgraded: {reason}{lacking}"
        );
        self.rerender(&scope, capability)?;
        Ok(true)
    }

    /// After a destination's namespace probe: refuses an account that can neither own nor
    /// create a repository in an organization (FJ-6); records the result for the instance
    /// and the namespace, which may lift a downgrade; and runs the container probes when
    /// they are due.
    pub(super) async fn probed(
        &mut self,
        destination: &mut Destination,
        named: &ConfiguredNamespace,
        declared: &Declared,
    ) -> Result<(), Error> {
        let probe = &declared.probe;
        if named.namespace.kind == NamespaceKind::Organization
            && probe.namespace_owner == Some(false)
            && probe.can_create == Some(false)
        {
            return Err(Error::Namespace(NamespaceError::NoRole(named.clone())));
        }
        destination.namespace_id = probe.namespace.as_ref().map(|namespace| namespace.id);
        let Some(id) = destination.namespace_id else {
            return Ok(());
        };
        let instance = destination.connected.instance.clone();
        let now = self.clock.now();
        let (wide, narrow): (Vec<_>, Vec<_>) = probe.lower.iter().cloned().partition(|lower| {
            matches!(
                destination.scope_of(&lower.capability, None, CapabilityScopeKind::Instance),
                Scope::Instance { .. }
            )
        });
        // Each scope's hash covers what the probe found of it alone, so that what changed
        // at one scope lifts nothing at another.
        let instance_hash = strait_sdk::fingerprint::of(&serde_json::json!({
            "version": probe.version,
            "visibilities": probe.visibilities,
            "repository_size_limit": probe.repository_size_limit,
            "push_size_limit": probe.push_size_limit,
            "object_formats": probe.object_formats,
            "lfs": probe.lfs,
            "attachments": probe.attachments,
            "title_limit": probe.title_limit,
            "degraded": probe.degraded,
            "keys_only": probe.keys_only,
            "drift_check": probe.drift_check,
            "lower": wide,
        }));
        let namespace_hash = strait_sdk::fingerprint::of(&serde_json::json!({
            "account": probe.account.id,
            "namespace_owner": probe.namespace_owner,
            "can_create": probe.can_create,
            "lower": narrow,
        }));
        for (scope, hash, lower) in [
            (
                Scope::Instance {
                    instance: instance.clone(),
                },
                instance_hash,
                wide,
            ),
            (Scope::Namespace { instance, id }, namespace_hash, narrow),
        ] {
            let probed = self
                .store
                .probed(&scope.key(), &hash, &lowered(&lower), now)?;
            self.changed(&scope, probed)?;
        }
        self.probe_containers(destination, named, declared).await
    }

    /// Runs the container probes of `destination` when they are due (ENG-36): for every
    /// replica it holds at start, a new version or account, and daily; otherwise for a
    /// replica with none recorded. A replica the account can't push to refuses the
    /// destination (FJ-6).
    async fn probe_containers(
        &mut self,
        destination: &Destination,
        named: &ConfiguredNamespace,
        declared: &Declared,
    ) -> Result<(), Error> {
        let connected = &destination.connected;
        let now = self.clock.now();
        let last = self
            .store
            .trigger(&connected.instance, &connected.credential_key)?;
        let probe = &declared.probe;
        let due = last.as_ref().is_none_or(|last| {
            last.version != probe.version
                || last.account != probe.account.id
                || now.duration_since(last.containers_at) >= DAILY
        });
        for replica in self.store.held(&destination.id)? {
            let scope = Scope::Repository {
                instance: connected.instance.clone(),
                key: replica.key.clone(),
            };
            if !due && self.store.has_probe(&scope.key())? {
                continue;
            }
            let probed = connected
                .connector
                .probe_container(ProbeContainer {
                    namespace: destination.namespace.clone(),
                    repository: replica.path.clone(),
                })
                .await;
            let probed = match self.settle(connected, probed)? {
                Ok(probed) => probed,
                // A replica gone or lost is found by the write that needs it (ENG-32).
                Err(Outcome::NotFound | Outcome::NoAccess) => continue,
                Err(outcome) => {
                    return Err(Error::Namespace(NamespaceError::NotProbed(
                        named.clone(),
                        outcome,
                    )));
                }
            };
            self.container_probed(destination, named, &replica, &scope, probed)?;
        }
        if due {
            let trigger = Trigger {
                version: probe.version.clone(),
                account: probe.account.id,
                containers_at: now,
            };
            self.store
                .set_trigger(&connected.instance, &connected.credential_key, &trigger)?;
        }
        Ok(())
    }

    fn container_probed(
        &mut self,
        destination: &Destination,
        named: &ConfiguredNamespace,
        replica: &ReplicaKey,
        scope: &Scope,
        probed: ProbedContainer,
    ) -> Result<(), Error> {
        if probed.push == Some(false) {
            return Err(Error::Namespace(NamespaceError::NoPush {
                at: named.clone(),
                replica: format!("{}/{}", replica.path.owner, replica.path.name),
            }));
        }
        let hash = strait_sdk::fingerprint::of(&probed);
        let lower: Vec<_> = probed
            .lower
            .iter()
            .filter(|lower| {
                matches!(
                    destination.scope_of(
                        &lower.capability,
                        Some(&replica.key),
                        CapabilityScopeKind::Repository
                    ),
                    Scope::Repository { .. }
                )
            })
            .cloned()
            .collect();
        let probed = self
            .store
            .probed(&scope.key(), &hash, &lowered(&lower), self.clock.now())?;
        self.changed(scope, probed)
    }

    /// A replica Strait just created: its creator holds every role on it (FJ-6), so its
    /// capabilities are known without a probe, until the next container probes.
    pub(crate) fn created_container(
        &mut self,
        destination: &Destination,
        replica: &ReplicaKey,
    ) -> Result<(), Error> {
        let scope = Scope::Repository {
            instance: destination.connected.instance.clone(),
            key: replica.key.clone(),
        };
        Ok(self.store.known(&scope.key(), self.clock.now())?)
    }

    /// Logs what a probe's result changed in a scope, and queues again what depends on it.
    fn changed(&mut self, scope: &Scope, probed: Probed) -> Result<(), Error> {
        for capability in &probed.lifted {
            self.log_capability(scope, capability, Some("downgraded"), None)?;
            tracing::info!(
                scope = %scope.key(),
                "the capability {capability} is lifted: a probe found another result"
            );
            self.rerender(scope, capability)?;
        }
        for (lowered, before) in &probed.lowered {
            let capability = &lowered.capability;
            self.log_capability(scope, capability, before.as_deref(), Some(&lowered.value))?;
            tracing::info!(
                scope = %scope.key(),
                "the capability {capability} is {}: {}",
                lowered.value.replace('_', " "),
                lowered.reason.replace('_', " ")
            );
            self.rerender(scope, capability)?;
        }
        for (capability, before) in &probed.upgraded {
            self.log_capability(scope, capability, Some(before), None)?;
            tracing::info!(
                scope = %scope.key(),
                "the capability {capability} is full again: a probe found it"
            );
            self.rerender(scope, capability)?;
        }
        Ok(())
    }

    /// One capability entry, naming the scope instead of an object (ADR 0014): its value
    /// before and after, none for full.
    pub(crate) fn log_capability(
        &mut self,
        scope: &Scope,
        capability: &str,
        before: Option<&str>,
        after: Option<&str>,
    ) -> Result<(), Error> {
        let entry = Entry {
            scope: Some(scope.key()),
            field: Some(capability.to_string()),
            before: before.map(str::to_string),
            after: after.map(str::to_string),
            ..Entry::new(Kind::Capability, self.clock.now())
        };
        self.log.append(&entry).map_err(Error::Log)?;
        Ok(())
    }

    /// Queues again the copies whose rendering depends on `capability` within `scope`
    /// (ENG-38): its kind's, for a field or a whole kind, and a replica's settings.
    pub(crate) fn rerender(&mut self, scope: &Scope, capability: &str) -> Result<(), Error> {
        rerender(&mut self.store, scope, capability)
    }
}

/// [`Run::rerender`], on a store alone, for `strait retry`.
pub(crate) fn rerender(
    store: &mut impl CapabilityStore,
    scope: &Scope,
    capability: &str,
) -> Result<(), Error> {
    if capability == SETTINGS {
        store.resignpost(scope)?;
        return Ok(());
    }
    let kind = capability.split('.').next().unwrap_or_default();
    if let Some(kind) = ObjectKind::parse(kind)
        && kind != ObjectKind::Repository
    {
        store.requeue(scope, kind)?;
    }
    Ok(())
}
