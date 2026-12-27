// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Capability rows, one per (capability scope, capability), each lower than full: its
//! value, its source, since when and why, as an enum, never forge text; and per scope the
//! hash of its last probe result, which the lift rule compares (ST-16, ADR 0016). A
//! capability without a row is full. The rows of the neutralisation techniques are
//! [`super::techniques`]'s, and no result recorded here changes them.

use jiff::Timestamp;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::ReplicaKey;

use super::{DestinationId, Result};

/// A capability scope (ADR 0014): an instance, a namespace on it, or one replica there.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Scope {
    Instance {
        instance: String,
    },
    /// A destination namespace, by its id on the instance: an organization or a user.
    Namespace {
        instance: String,
        id: u64,
    },
    /// One replica, by its key on the instance.
    Repository {
        instance: String,
        key: String,
    },
}

impl Scope {
    /// The scope as its rows and the sync log name it: the instance's id alone, as before
    /// finer scopes, or the instance's id, the scope's kind and its id.
    pub(crate) fn key(&self) -> String {
        match self {
            Scope::Instance { instance } => instance.clone(),
            Scope::Namespace { instance, id } => format!("{instance}:namespace:{id}"),
            Scope::Repository { instance, key } => format!("{instance}:repository:{key}"),
        }
    }

    /// The scope a row's key names, read from its end: an instance's id may hold a `:`,
    /// a namespace's id and a replica's key don't. A key that names no finer scope is an
    /// instance's.
    pub(crate) fn parse(text: &str) -> Scope {
        let mut parts = text.rsplitn(3, ':');
        let (id, kind, instance) = (parts.next(), parts.next(), parts.next());
        match (instance, kind, id.map(|id| (id, id.parse::<u64>()))) {
            (Some(instance), Some("namespace"), Some((_, Ok(id)))) => Scope::Namespace {
                instance: instance.to_string(),
                id,
            },
            (Some(instance), Some("repository"), Some((key, _))) => Scope::Repository {
                instance: instance.to_string(),
                key: key.to_string(),
            },
            _ => Scope::Instance {
                instance: text.to_string(),
            },
        }
    }
}

/// Where a row's value comes from (ST-16).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    /// A probe found it lower than full: only another probe changes it.
    Probe,
    /// An outcome lowered it: lifted by a probe with another result, or `strait retry`.
    Outcome,
}

impl Source {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Source::Probe => "probe",
            Source::Outcome => "outcome",
        }
    }
}

/// A capability lower than full, as a row holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Lowered {
    pub(crate) capability: String,
    /// `downgraded` for an outcome's, or the level a probe reported: `degraded`,
    /// `not_held`.
    pub(crate) value: String,
    /// Why, from a closed set: an outcome's kind, or the reason a probe gave.
    pub(crate) reason: String,
    /// For a refusal, the token scopes the forge named, from its closed list.
    pub(crate) lacking: Option<String>,
}

/// One row, with its scope, source and since.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    pub(crate) scope: String,
    pub(crate) source: Source,
    pub(crate) since: Timestamp,
    pub(crate) lowered: Lowered,
}

/// What recording a probe's result for a scope changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Probed {
    /// Outcome downgrades the new result lifted (ENG-38).
    pub(crate) lifted: Vec<String>,
    /// Capabilities the probe found lower than before, or lower for another reason, each
    /// with the value a probe recorded before, if any.
    pub(crate) lowered: Vec<(Lowered, Option<String>)>,
    /// Capabilities a probe found lower before and full now, each with that value.
    pub(crate) upgraded: Vec<(String, String)>,
}

pub(crate) trait CapabilityStore {
    /// The row of a capability in one scope, if it is lower than full there.
    fn capability(&self, scope: &str, capability: &str) -> Result<Option<Row>>;

    /// Whether a capability is lower than full in any of `scopes` (ST-16).
    fn lowered(&self, scopes: &[String], capability: &str) -> Result<bool>;

    /// Downgrades a capability of a scope for an outcome, from `since`, recorded with the
    /// scope's last probe hash; whether it was full there before or lower for another
    /// reason, which is when the loss is logged (ADR 0014). A probe's row stays as it is.
    fn downgrade(&mut self, scope: &str, lowered: &Lowered, since: Timestamp) -> Result<bool>;

    /// What recording a probe's result for a scope would change, without recording it, so
    /// that the changes are logged first (ADR 0014).
    fn probe_changes(&self, scope: &str, hash: &str, lower: &[Lowered]) -> Result<Probed>;

    /// Records a probe's result for a scope, `recorded` as its hash and the result: and what
    /// it found lower than full. A hash other than the one an outcome downgrade was recorded with lifts it;
    /// one recorded before any probe of the scope takes this one, and stays (ENG-38).
    fn probed(
        &mut self,
        scope: &str,
        recorded: (&str, &str),
        lower: &[Lowered],
        at: Timestamp,
    ) -> Result<Probed>;

    /// The last probe result recorded for a scope, if any.
    fn probe_result(&self, scope: &str) -> Result<Option<String>>;

    /// The hash of the last probe result recorded for a scope: none before a probe of it.
    fn probe_hash(&self, scope: &str) -> Result<Option<String>>;

    /// Records that a scope's capabilities are known without a probe, as a replica Strait
    /// created, whose creator holds every role on it (FJ-6): its first probe takes its
    /// hash then, lifting nothing.
    fn known(&mut self, scope: &str, at: Timestamp) -> Result<()>;

    /// Whether a scope was probed or known before.
    fn has_probe(&self, scope: &str) -> Result<bool>;

    /// Every outcome downgrade, for `strait retry`.
    fn outcome_rows(&self) -> Result<Vec<Row>>;

    /// Lifts an outcome downgrade; whether there was one.
    fn lift(&mut self, scope: &str, capability: &str) -> Result<bool>;

    /// Queues again every copy of `kind` written within `scope`, by any sync's
    /// destination there, for its next drain to render it anew (ENG-38): it is up to date
    /// again once written with today's capabilities.
    fn requeue(&mut self, scope: &Scope, kind: ObjectKind) -> Result<usize>;

    /// Forgets which source name the replicas within `scope` were signposted for, so that
    /// their settings are written again (ENG-62).
    fn resignpost(&mut self, scope: &Scope) -> Result<usize>;

    /// The replicas a destination holds and writes to: `provisioning` or `replicating`.
    fn held(&self, destination: &DestinationId) -> Result<Vec<ReplicaKey>>;

    /// The scopes within a destination, for `strait retry --destination`: its namespace,
    /// once a probe read its id, and each of its replicas whatever their state.
    fn within(&self, destination: &DestinationId) -> Result<Vec<Scope>>;
}
