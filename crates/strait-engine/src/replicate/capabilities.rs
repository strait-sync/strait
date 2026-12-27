// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Capabilities: the engine plans on manifest ∩ probe ∩ configuration (ENG-35). Each
//! capability varies at the scope its connector's manifest states (PROTO-30, ADR 0014);
//! where it states none, a dropped field varies at the instance, and a kind a token's scope
//! refused at the organization, as the token's scopes do. A probe's result is recorded per scope with its hash, and what it
//! found lower than full as rows; a refusal, or a field a write's read-back found dropped,
//! downgrades its capability for its scope, recorded once (ENG-37). A downgrade is lifted
//! only by a probe whose result hash differs from the one recorded with it, or by
//! `strait retry` in its scope, and the copies whose rendering depends on it are queued
//! again (ENG-38). The rows outlive a restart (ST-A3).
//!
//! The namespace probe runs at each sweep. The container probes, one per replica a
//! destination holds, run at start, when the instance's version or the account changes, and
//! daily, as this process last ran them for the destination; and for a replica that joins
//! with none recorded, one Strait didn't create (ENG-36). No probe reads a replica's
//! content: the engine never runs a drift check (ENG-34, SCOPE-6).

use std::collections::BTreeSet;

use jiff::{SignedDuration, Timestamp};
use serde::Serialize;
use strait_sdk::field_mask::SET_AT_CREATE;
use strait_sdk::model::{ObjectKind, Visibility};
use strait_sdk::protocol::{
    CapabilityLevel, CapabilityReason, CapabilityScopeKind, LowerCapability, NamespaceKind,
    Outcome, Probe, ProbeContainer, ProbedContainer, ReplicaKey,
};

use super::{Destination, Run};
use crate::store::{CapabilityStore, Lowered, Probed, Scope, Source};
use crate::sync_log::{Entry, Kind};
use crate::{Error, NamespaceError};

/// How long the result of the container probes, and of the techniques', stands before they run
/// again (ENG-36).
pub(super) const DAILY: SignedDuration = SignedDuration::from_hours(24);

/// The capability an instance that keeps repositories private lacks: widening a replica,
/// named as the field a written item drops (FJ-18).
pub(crate) const WIDENING: &str = "repository.visibility";
/// A replica's settings and its archiving, which take Admin on it (FJ-6).
pub(crate) const SETTINGS: &str = "replica_settings";
pub(crate) const ARCHIVING: &str = "repository.archived";
/// An issue's milestone, rendered on its fields line where the replica keeps none
/// (ENG-48).
pub(crate) const MILESTONE: &str = "issue.milestone";

/// An issue's number, which a copy takes from its source where the destination gives it to
/// the account (GL-21).
const NUMBER: &str = "issue.number";

/// The value of a capability a probe found not held.
const NOT_HELD: &str = "not_held";
/// The value of a capability an outcome lowered.
pub(crate) const DOWNGRADED: &str = "downgraded";

/// The last round of a destination's container probes in this process: what it ran on
/// (ENG-36), and how far it went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Round {
    pub(crate) version: Option<String>,
    pub(crate) account: u64,
    pub(crate) at: Timestamp,
    /// The replicas it probed so far, by key, while it isn't done: a round the queue's time
    /// cut short goes on from there.
    left_at: Option<BTreeSet<String>>,
}

/// Whether `result` leaves out a value `last` holds: a field it reads as null, or lacks.
/// A list left out is empty, as the protocol omits an empty one: a value, not unread.
fn unread(result: &serde_json::Value, last: &serde_json::Value) -> bool {
    let (Some(result), Some(last)) = (result.as_object(), last.as_object()) else {
        return false;
    };
    last.iter().any(|(field, value)| {
        !value.is_null()
            && !value.is_array()
            && result.get(field).is_none_or(serde_json::Value::is_null)
    })
}

/// A value whose absence is an answer of its own, such as no limit: a result holds it as a
/// list of none or one, so that [`unread`] never takes it for a value the probe missed.
fn answered<T>(value: &Option<T>) -> &[T] {
    value.as_slice()
}

/// Why an outcome lowered a capability.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Why<'a> {
    /// A write's read-back found the field dropped.
    Dropped,
    /// The destination refused it, naming the token scopes lacking, if any.
    Refused { token_scopes: &'a [String] },
}

impl Destination {
    /// Whether the destination's connector names `capability` in its manifest.
    fn names(&self, capability: &str) -> bool {
        let manifest = self.connected.connector.manifest();
        manifest
            .capabilities
            .iter()
            .any(|declared| declared.name == capability)
    }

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

    /// The destination's organization, or namespace, once its probe read its id; its
    /// instance before.
    pub(crate) fn organization(&self) -> Scope {
        let instance = self.connected.instance.clone();
        match self.namespace_id {
            Some(id) => Scope::Namespace { instance, id },
            None => Scope::Instance { instance },
        }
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
                CapabilityLevel::NotHeld => NOT_HELD,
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

    /// Whether a copy created in `replica` takes `capability` at its create, as no later write
    /// can set it: the destination's connector names it, and it is full (GL-8).
    fn set_at_create(
        &self,
        destination: &Destination,
        replica: &str,
        capability: &str,
    ) -> Result<bool, Error> {
        Ok(destination.names(capability)
            && !self.lowered(destination, Some(replica), capability)?)
    }

    /// The fields of `rendered`, of an object of `kind`, that its create in `replica` sets
    /// and no later write does: its source's number and date (GL-21, GL-26).
    pub(super) fn fields_at_create(
        &self,
        destination: &Destination,
        replica: &str,
        kind: ObjectKind,
        rendered: &impl Serialize,
    ) -> Result<Vec<String>, Error> {
        // A plain struct of the protocol: it always serializes.
        let rendered = serde_json::to_value(rendered).unwrap_or_default();
        let mut fields = Vec::new();
        for field in SET_AT_CREATE {
            if rendered.get(field).is_some_and(|value| !value.is_null())
                && self.set_at_create(destination, replica, &format!("{kind}.{field}"))?
            {
                fields.push(field.to_string());
            }
        }
        Ok(fields)
    }

    /// Whether an issue created in `replica` takes its source's number, as on GitLab with
    /// Owner: a rejected or deleted one leaves a gap there, and no stub (ENG-81, ENG-92).
    /// Elsewhere numbers follow the order of creation.
    pub(super) fn numbers_issues(
        &self,
        destination: &Destination,
        replica: &str,
    ) -> Result<bool, Error> {
        self.set_at_create(destination, replica, NUMBER)
    }

    /// Whether `destination` takes a kind at all: its probe may find it not held, as a kind
    /// its connector doesn't write is. A replica is complete without it, and its copies stay
    /// queued in the state until a probe lifts that (ENG-38, PROTO-30).
    pub(crate) fn takes(&self, destination: &Destination, kind: ObjectKind) -> Result<bool, Error> {
        for scope in destination.scopes(None) {
            let row = self.store.capability(&scope, kind.as_str())?;
            if row.is_some_and(|row| row.lowered.value == NOT_HELD) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Downgrades `capability` on `destination` for an outcome, for its scope (ENG-37):
    /// logged first, so that a downgrade is never left without its entry, then the copies
    /// depending on it queued again, to be rewritten with the field's rendering or without
    /// it, and recorded once. A field dropped varies at the scope the manifest states, the
    /// instance where it states none; a kind a token's scope refused, at the organization,
    /// as the token's scopes do; and one refused for a role, at the scope the manifest
    /// states, the replica where it states none. Whether it was full before.
    pub(crate) fn downgrade(
        &mut self,
        destination: &Destination,
        replica: Option<&str>,
        capability: &str,
        why: Why<'_>,
    ) -> Result<bool, Error> {
        let (scope, reason, lacking) = match why {
            Why::Dropped => (
                destination.scope_of(capability, replica, CapabilityScopeKind::Instance),
                "dropped",
                None,
            ),
            Why::Refused { token_scopes: [] } => (
                destination.scope_of(capability, replica, CapabilityScopeKind::Repository),
                "refused",
                None,
            ),
            Why::Refused { token_scopes } => (
                destination.organization(),
                "refused",
                Some(token_scopes.join(" ")),
            ),
        };
        let row = Lowered {
            capability: capability.to_string(),
            value: DOWNGRADED.to_string(),
            reason: reason.to_string(),
            lacking: lacking.clone(),
        };
        // A probe's row stays as it is, and an outcome's as it was recorded.
        if let Some(held) = self.store.capability(&scope.key(), capability)?
            && (held.source == Source::Probe || held.lowered == row)
        {
            return Ok(false);
        }
        self.log_capability(&scope, capability, None, Some(DOWNGRADED))?;
        let lacking = lacking.map_or(String::new(), |scopes| {
            format!(", the token lacking {scopes}")
        });
        tracing::warn!(
            scope = %scope.key(),
            destination = %destination.id.destination,
            "the capability {capability} is downgraded: {reason}{lacking}"
        );
        self.rerender(&scope, capability)?;
        self.store.downgrade(&scope.key(), &row, self.clock.now())?;
        Ok(true)
    }

    /// After a destination's namespace probe: refuses an account that can neither own nor
    /// create a repository in an organization (FJ-6), or can't change a repository's
    /// visibility under a ceiling above private (GL-7), and records the result for the
    /// instance and the namespace, which may lift a downgrade.
    pub(super) fn probed(&mut self, destination: &Destination, probe: &Probe) -> Result<(), Error> {
        if destination.namespace.kind == NamespaceKind::Organization
            && probe.namespace_owner == Some(false)
            && probe.can_create == Some(false)
        {
            return Err(Error::Namespace(NamespaceError::NoRole {
                at: destination.named(),
                role: probe.role.clone().map(Box::new),
            }));
        }
        // An account whose role keeps it from changing a visibility could widen no replica,
        // nor narrow one a person widened: it is taken where every replica is private.
        let cannot_change_visibility = probe.lower.iter().any(|lower| {
            lower.capability == WIDENING
                && lower.level == CapabilityLevel::NotHeld
                && lower.reason == CapabilityReason::Role
        });
        if cannot_change_visibility && destination.ceiling != Visibility::Private {
            return Err(Error::Namespace(NamespaceError::NoOwner {
                at: destination.named(),
                ceiling: destination.ceiling,
                role: probe.role.clone().map(Box::new),
            }));
        }
        let Some(id) = destination.namespace_id else {
            return Ok(());
        };
        let instance = destination.connected.instance.clone();
        let (wide, narrow): (Vec<_>, Vec<_>) = probe.lower.iter().cloned().partition(|lower| {
            matches!(
                destination.scope_of(&lower.capability, None, CapabilityScopeKind::Instance),
                Scope::Instance { .. }
            )
        });
        // Each scope's result covers what the probe found of it alone, so that what changed
        // at one scope lifts nothing at another.
        let instance_result = serde_json::json!({
            "version": probe.version,
            "visibilities": probe.visibilities,
            "push_size_limit": probe.push_size_limit,
            "object_formats": probe.object_formats,
            "lfs": probe.lfs,
            "attachments": probe.attachments,
            "asset_size_limit": answered(&probe.asset_size_limit),
            "title_limit": probe.title_limit,
            "degraded": probe.degraded,
            "keys_only": probe.keys_only,
            "drift_check": probe.drift_check,
            "lower": wide,
        });
        // The token's expiry and the buckets' limits are left out: neither is a capability,
        // and a new token or another rate limit lifts no downgrade.
        let namespace_result = serde_json::json!({
            "account": probe.account.id,
            "namespace_owner": probe.namespace_owner,
            "can_create": probe.can_create,
            "role": probe.role.as_ref().map(|role| answered(&role.held)),
            // A forge may tell the tier, and the limit that goes with it, to an owner alone:
            // an account that loses that role loses both, and the rest is recorded still.
            "tier": answered(&probe.tier),
            "repository_size_limit": answered(&probe.repository_size_limit),
            "lower": narrow,
        });
        self.record(
            &Scope::Instance {
                instance: instance.clone(),
            },
            instance_result,
            &wide,
        )?;
        self.record(
            &Scope::Namespace { instance, id },
            namespace_result,
            &narrow,
        )?;
        Ok(())
    }

    /// Records a probe's result for `scope` (ENG-38): its changes logged first, what depends
    /// on them queued again, then the result and its hash, which may lift an outcome's
    /// downgrade. A result that leaves out a value the last one read, such as a version a
    /// failed request didn't return, leaves the scope as it was: unread isn't changed.
    fn record(
        &mut self,
        scope: &Scope,
        result: serde_json::Value,
        lower: &[LowerCapability],
    ) -> Result<(), Error> {
        let key = scope.key();
        let last = self
            .store
            .probe_result(&key)?
            .and_then(|last| serde_json::from_str::<serde_json::Value>(&last).ok());
        if let Some(last) = &last
            && unread(&result, last)
        {
            tracing::debug!(scope = %key, "the probe read less than the last: kept as it was");
            return Ok(());
        }
        let hash = strait_sdk::fingerprint::of(&result);
        let lower = lowered(lower);
        let changes = self.store.probe_changes(&key, &hash, &lower)?;
        self.changed(scope, &changes)?;
        self.store
            .probed(&key, (&hash, &result.to_string()), &lower, self.clock.now())?;
        Ok(())
    }

    /// Runs the container probes of `destination` when they are due (ENG-36): for every
    /// replica it holds at start, when the instance's version or the account changes, and
    /// daily; otherwise for a replica with no probe recorded. A replica the account can't
    /// push to refuses the destination (FJ-6). A round cut short goes on where it stopped.
    pub(super) async fn probe_containers(
        &mut self,
        destination: &Destination,
    ) -> Result<(), Error> {
        let connected = &destination.connected;
        let Some(account) = destination.account.as_ref().map(|account| account.id) else {
            return Ok(());
        };
        let now = self.clock.now();
        let last = self.container_probes.get(&destination.id);
        // A version the probe couldn't read isn't a new one.
        let version = destination
            .version
            .clone()
            .or_else(|| last.and_then(|last| last.version.clone()));
        let same = last.filter(|last| {
            last.version == version
                && last.account == account
                && now.duration_since(last.at) < DAILY
        });
        let round = match same {
            Some(last) => last.clone(),
            None => Round {
                version,
                account,
                at: now,
                left_at: Some(BTreeSet::new()),
            },
        };
        self.container_probes.insert(destination.id.clone(), round);
        for replica in self.store.held(&destination.id)? {
            let scope = Scope::Repository {
                instance: connected.instance.clone(),
                key: replica.key.clone(),
            };
            let round = &self.container_probes[&destination.id];
            let done = match &round.left_at {
                Some(probed) => probed.contains(&replica.key),
                None => self.store.has_probe(&scope.key())?,
            };
            if done {
                continue;
            }
            if self.stopping() {
                return Ok(());
            }
            let probed = connected
                .connector
                .probe_container(ProbeContainer {
                    namespace: destination.namespace.clone(),
                    replica: replica.clone(),
                })
                .await;
            let probed = match self.settle(connected, probed)? {
                Ok(probed) => probed,
                // A replica gone or lost is found by the write that needs it (ENG-32), and
                // probed again at the next trigger.
                Err(Outcome::NotFound | Outcome::NoAccess) => {
                    self.store.known(&scope.key(), now)?;
                    self.round_reached(destination, replica.key);
                    continue;
                }
                Err(outcome) => {
                    return Err(Error::Namespace(NamespaceError::NotProbed(
                        destination.named(),
                        outcome,
                    )));
                }
            };
            if probed.push == Some(false) {
                return Err(Error::Namespace(NamespaceError::NoPush {
                    at: destination.named(),
                    replica: format!("{}/{}", replica.path.owner, replica.path.name),
                    role: probed.role.map(Box::new),
                }));
            }
            self.container_probed(destination, &replica, &probed)?;
            self.round_reached(destination, replica.key);
        }
        if let Some(round) = self.container_probes.get_mut(&destination.id) {
            round.left_at = None;
        }
        Ok(())
    }

    /// The round of container probes under way, if one is, went past `replica`.
    fn round_reached(&mut self, destination: &Destination, replica: String) {
        let round = self.container_probes.get_mut(&destination.id);
        if let Some(probed) = round.and_then(|round| round.left_at.as_mut()) {
            probed.insert(replica);
        }
    }

    /// Records what a container probe found of a replica the account can write to.
    pub(super) fn container_probed(
        &mut self,
        destination: &Destination,
        replica: &ReplicaKey,
        probed: &ProbedContainer,
    ) -> Result<(), Error> {
        let scope = Scope::Repository {
            instance: destination.connected.instance.clone(),
            key: replica.key.clone(),
        };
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
        // A plain struct of the protocol: it always serializes.
        let result = serde_json::to_value(probed).unwrap_or_default();
        self.record(&scope, result, &lower)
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

    /// Logs what a probe's result changes in a scope, and queues again what depends on it.
    fn changed(&mut self, scope: &Scope, probed: &Probed) -> Result<(), Error> {
        for capability in &probed.lifted {
            self.log_capability(scope, capability, Some(DOWNGRADED), None)?;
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
    /// before and after, none for full, or for a technique with no row (NEU-20).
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
    /// (ENG-38): its kind's, for a field or a whole kind, and a replica's settings. A copy
    /// that exists depends on nothing its create alone sets.
    pub(crate) fn rerender(&mut self, scope: &Scope, capability: &str) -> Result<(), Error> {
        if capability == SETTINGS {
            self.store.resignpost(scope)?;
            return Ok(());
        }
        let (kind, field) = capability.split_once('.').unwrap_or((capability, ""));
        if SET_AT_CREATE.contains(&field) {
            return Ok(());
        }
        if let Some(kind) = ObjectKind::parse(kind)
            && kind != ObjectKind::Repository
        {
            self.store.requeue(scope, kind)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::unread;

    #[test]
    fn a_value_the_last_result_read_and_this_one_lacks_is_unread() {
        let last = json!({"version": "17.0.3", "lfs": true, "lower": [{"capability": "x"}]});
        // A failed read of the version: null, or left out.
        assert!(unread(&json!({"version": null, "lfs": true}), &last));
        assert!(unread(&json!({"lfs": true}), &last));
        // A list left out is empty, and another value is a change, not a gap.
        assert!(!unread(&json!({"version": "17.0.4", "lfs": false}), &last));
        // What the last result never read can't go unread.
        assert!(!unread(
            &json!({"version": "17.0.3", "lfs": true}),
            &json!({"version": null})
        ));
    }
}
