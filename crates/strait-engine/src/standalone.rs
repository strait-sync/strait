// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A connector started on its own, as a run starts it: the same transport, pacing and
//! credentials, and no sync. The conformance kit's live runs drive one (KIT-14), and see its
//! requests between it and the transport.

use std::path::Path;
use std::sync::Arc;

use jiff::Timestamp;
use strait_sdk::Connector;
use strait_sdk::protocol::{Manifest, RepositoryPath, Side};
use strait_sdk::transport::HttpService;

use crate::Error;
use crate::config::Config;
use crate::git::Git;
use crate::pacing::Pacing;
use crate::pacing::transport::{self, Http};
use crate::registry::Registry;
use crate::replicate::{Connected, Connecting};

/// Starts the connectors of one configuration, all on the same pacing.
pub struct Starter<'a> {
    config: &'a Config,
    registry: &'a Registry,
    pacing: &'a Pacing,
    http: Http,
}

impl<'a> Starter<'a> {
    pub fn new(config: &'a Config, registry: &'a Registry, pacing: &'a Pacing) -> Self {
        Starter {
            config,
            registry,
            pacing,
            http: transport::http(),
        }
    }

    /// What the connector of an instance kind says of itself, if one is registered.
    pub fn manifest(&self, kind: &str) -> Option<&'a Manifest> {
        self.registry.get(kind).map(|entry| &entry.manifest)
    }

    /// Starts the connector of the credential named `credential`, whose requests all go through
    /// what `around` makes of its transport.
    pub fn start(
        &self,
        credential: &str,
        around: impl FnOnce(HttpService) -> HttpService,
    ) -> Result<Standalone, Error> {
        if !self.config.credentials.contains_key(credential) {
            return Err(Error::Usage(format!(
                "the configuration has no credential {credential:?}"
            )));
        }
        let connecting = Connecting {
            config: self.config,
            registry: self.registry,
            pacing: self.pacing,
            http: &self.http,
        };
        let connected = connecting.connect_through(credential, None, around)?;
        Ok(Standalone { connected })
    }
}

/// A connector started for one credential, and what else that credential reaches.
pub struct Standalone {
    connected: Connected,
}

impl Standalone {
    pub fn connector(&self) -> Arc<dyn Connector> {
        self.connected.connector()
    }

    /// Has the credential's requests, the connector's and Git's included, wait for a forge or a
    /// budget no longer than until `at`: one held past it fails at once, as `rate_limited`.
    /// Without it they wait as long as they are asked to (ENG-5).
    pub fn wait_until(&self, at: Timestamp) {
        self.connected.wait_until(at);
    }

    /// The credential's transport, for requests that aren't the connector's: paced with its
    /// own, on the buckets its manifest names.
    pub fn transport(&self) -> HttpService {
        self.connected.transport().clone().service()
    }

    /// The same, whose requests never present the credential.
    pub fn anonymous(&self) -> HttpService {
        self.connected.transport().clone().anonymous()
    }

    /// Pushes refs of a local repository, as refspecs, over what a repository of the forge
    /// holds.
    pub async fn push(
        &self,
        to: &RepositoryPath,
        side: Side,
        from: &Path,
        refspecs: &[&str],
    ) -> Result<(), Error> {
        let remote = self.connected.git_remote(to, side).await?;
        let git = Git::new();
        git.push_refs(from, &remote.url, remote.auth.as_ref(), refspecs)
            .await
    }
}
