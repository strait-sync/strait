// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The core connectors the engine can start, by instance kind. Core connectors are
//! workspace crates linked in at compile time, and the binary registers them: no dynamic
//! loading of any kind (PROTO-18).

use std::collections::BTreeMap;
use std::sync::Arc;

use strait_sdk::protocol::Manifest;
use strait_sdk::{Connector, ConnectorContext};

/// Starts a connector for one instance and credential.
pub type Start = fn(ConnectorContext) -> Arc<dyn Connector>;

#[derive(Clone, Copy)]
pub(crate) struct Entry {
    pub(crate) manifest: fn() -> Manifest,
    pub(crate) start: Start,
}

/// The connectors linked into this binary.
#[derive(Clone, Default)]
pub struct Registry {
    entries: BTreeMap<&'static str, Entry>,
}

impl Registry {
    pub fn new() -> Self {
        Registry::default()
    }

    /// Adds a connector, under the kind its manifest names.
    pub fn with(mut self, manifest: fn() -> Manifest, start: Start) -> Self {
        self.entries
            .insert(manifest().id, Entry { manifest, start });
        self
    }

    pub(crate) fn get(&self, kind: &str) -> Option<Entry> {
        self.entries.get(kind).copied()
    }
}
