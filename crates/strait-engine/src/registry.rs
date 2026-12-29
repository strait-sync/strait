// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The connectors the engine can start, by instance kind. Core connectors are workspace
//! crates linked in at compile time, and the binary registers them: no dynamic loading of any
//! kind (PROTO-18). A connector in another process is one the engine talks to over the wire
//! (PROTO-21).

use std::collections::BTreeMap;
use std::sync::Arc;

use strait_sdk::protocol::Manifest;
use strait_sdk::wire::{self, Session};
use strait_sdk::{Connector, ConnectorContext};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::Error;

/// Starts a connector for one instance and credential.
type Start = Arc<dyn Fn(ConnectorContext) -> Arc<dyn Connector> + Send + Sync>;

#[derive(Clone)]
pub(crate) struct Entry {
    pub(crate) manifest: Manifest,
    pub(crate) start: Start,
}

/// The connectors this process can start.
#[derive(Clone, Default)]
pub struct Registry {
    entries: BTreeMap<String, Entry>,
}

impl Registry {
    pub fn new() -> Self {
        Registry::default()
    }

    /// Adds a connector linked into this binary, under the kind its manifest names.
    pub fn with(
        self,
        manifest: fn() -> Manifest,
        start: fn(ConnectorContext) -> Arc<dyn Connector>,
    ) -> Self {
        self.add(manifest(), Arc::new(start))
    }

    /// Adds the connector at the other end of a session, under the kind its manifest names,
    /// and warns of each surface it speaks an older major of (PROTO-11).
    pub fn with_session(self, session: Session) -> Self {
        for deprecation in session.deprecations() {
            tracing::warn!("{deprecation}");
        }
        let manifest = session.manifest().clone();
        self.add(
            manifest,
            Arc::new(move |context| session.connector(context)),
        )
    }

    fn add(mut self, manifest: Manifest, start: Start) -> Self {
        let kind = manifest.id.clone();
        self.entries.insert(kind, Entry { manifest, start });
        self
    }

    pub(crate) fn get(&self, kind: &str) -> Option<&Entry> {
        self.entries.get(kind)
    }

    /// Serves the connector named `name` over a stream, until its other end closes (`strait
    /// connector serve`).
    pub async fn serve(
        &self,
        name: &str,
        input: impl AsyncRead + Unpin,
        output: impl AsyncWrite + Unpin + Send + 'static,
    ) -> Result<(), Error> {
        let Some(entry) = self.get(name) else {
            let names: Vec<_> = self.entries.keys().map(String::as_str).collect();
            return Err(Error::Usage(format!(
                "no connector is named {name:?}: there are {}",
                names.join(", ")
            )));
        };
        let start = |context| (entry.start)(context);
        wire::serve(entry.manifest.clone(), start, input, output)
            .await
            .map_err(Error::Served)
    }
}
