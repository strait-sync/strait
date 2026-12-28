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

pub(crate) trait ConfigStore {
    /// Records the keys of a configuration. One whose namespace no probe accepted yet takes
    /// what the file says now.
    fn record_config_keys(&mut self, keys: &ConfigKeys) -> Result<()>;
    /// The syncs and the destinations whose namespace a probe accepted, as it was then, and
    /// the instances those are on: the keys a file may no longer change (CLI-12).
    fn known_config_keys(&self) -> Result<ConfigKeys>;
    /// Records the namespace a first probe accepted: its configured kind and login, and the
    /// numeric id and node id the probe read (ST-20). A namespace that has its id keeps it,
    /// and the kind and login beside it.
    fn record_namespace(
        &mut self,
        of: &NamespaceOf,
        configured: &Namespace,
        probed: &ProbedNamespace,
    ) -> Result<()>;
}
