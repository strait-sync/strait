// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The configuration keys the state knows, and the namespaces their probes accepted
//! (ST-20).

use strait_sdk::protocol::{Namespace, ProbedNamespace};

use super::{DestinationId, Result};

/// The configuration keys the state knows (ST-20).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ConfigKeys {
    /// Instance id and kind.
    pub(crate) instances: Vec<(String, String)>,
    /// Sync key, source instance and source namespace.
    pub(crate) syncs: Vec<(String, String, Namespace)>,
    /// Destination, its instance and its namespace.
    pub(crate) destinations: Vec<(DestinationId, String, Namespace)>,
}

/// Whose namespace: a sync's source, or a destination's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NamespaceOf {
    Source(String),
    Destination(DestinationId),
}

/// A namespace as its first accepted probe recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KnownNamespace {
    pub(crate) instance: String,
    pub(crate) namespace: Namespace,
    pub(crate) id: u64,
}

pub(crate) trait ConfigStore {
    /// Records the keys of a configuration. One whose namespace no probe accepted yet takes
    /// what the file says now.
    fn record_config_keys(&mut self, keys: &ConfigKeys) -> Result<()>;
    /// The syncs and the destinations whose namespace a probe accepted, as it was then, and
    /// the instances those are on: the keys a file may no longer change (CLI-12).
    fn known_config_keys(&self) -> Result<ConfigKeys>;
    /// The namespace a probe accepted for a sync or a destination; none before one did.
    fn known_namespace(&self, of: &NamespaceOf) -> Result<Option<KnownNamespace>>;
    /// Records the namespace a first probe accepted: its configured kind and login, and the
    /// numeric id and node id the probe read (ST-20). From then on it keeps its id, and the
    /// login follows a rename of the namespace with that id alone.
    fn record_namespace(
        &mut self,
        of: &NamespaceOf,
        configured: &Namespace,
        probed: &ProbedNamespace,
    ) -> Result<()>;
}
