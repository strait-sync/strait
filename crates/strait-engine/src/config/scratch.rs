// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The scratch namespace of an instance, which its connector's probe writes in (NEU-19): it is
//! outside every destination, and, as Strait never writes to a source, every source.

use strait_sdk::protocol::Namespace;

use super::{Config, Instance};
use crate::{ConfigError, ConfigRule, Error};

impl Config {
    pub(super) fn validate_scratch_namespaces(&self) -> Result<(), Error> {
        for (key, instance) in &self.instances {
            let Some(scratch) = &instance.scratch_namespace else {
                continue;
            };
            if scratch.trim_matches('/').is_empty()
                || self
                    .synced_on(instance)
                    .any(|synced| holds(&synced, scratch))
            {
                return Err(Error::Config(ConfigError::key(
                    format!("instances.{key}"),
                    ConfigRule::ScratchNamespace(scratch.clone()),
                )));
            }
        }
        Ok(())
    }

    /// The namespaces of the syncs' sources and destinations on an instance, whichever of the
    /// file's instances names it.
    fn synced_on<'a>(&'a self, instance: &'a Instance) -> impl Iterator<Item = Namespace> + 'a {
        let sources = self
            .syncs
            .values()
            .map(|sync| (&sync.source.credential, sync.source.namespace()));
        let destinations = self.syncs.values().flat_map(|sync| {
            let destinations = sync.destinations.values();
            destinations.map(|destination| (&destination.credential, destination.namespace()))
        });
        sources
            .chain(destinations)
            .filter(|(credential, _)| self.instance_of(credential).1.url == instance.url)
            .map(|(_, namespace)| namespace)
    }
}

/// Whether `namespace` holds what is written in `scratch`: they are one, or `scratch` is a
/// subgroup of it, as GitLab nests them. Forges compare names without case.
fn holds(namespace: &Namespace, scratch: &str) -> bool {
    let segments = |path: &str| -> Vec<String> {
        let path = path.trim_matches('/').to_lowercase();
        path.split('/').map(str::to_string).collect()
    };
    segments(scratch).starts_with(&segments(&namespace.login))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(scratch: &str) -> Result<Config, Error> {
        Config::parse(&format!(
            r#"
            [instances.lab]
            kind = "gitlab"
            url = "https://gitlab.example"

            [instances.again]
            kind = "gitlab"
            url = "https://gitlab.example/"
            scratch_namespace = "{scratch}"

            [credentials.lab]
            instance = "lab"
            kind = "token"
            token_env = "LAB"

            [syncs.main]
            source = {{ credential = "lab", org = "acme" }}

            [syncs.main.destinations.home]
            credential = "lab"
            org = "mirrors/acme"
            "#
        ))
    }

    /// NEU-19: outside every destination, and every source.
    #[test]
    fn a_scratch_namespace_is_outside_what_is_synced() {
        for outside in [
            "scratch",
            "mirrors/scratch",
            "mirrors",
            "mirrors/acme-scratch",
        ] {
            let config = parsed(outside).unwrap();
            let scratch = config.instances["again"].scratch_namespace.as_deref();
            assert_eq!(scratch, Some(outside));
        }
        for inside in [
            "mirrors/acme",
            "Mirrors/ACME/proofs",
            "acme",
            "acme/x",
            "",
            "/",
        ] {
            let error = parsed(inside).unwrap_err().to_string();
            assert!(
                error.contains("instances.again") && error.contains("scratch_namespace"),
                "{inside}: {error}"
            );
        }
    }
}
