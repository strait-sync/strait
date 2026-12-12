// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The configuration file: one TOML file, the deployment's only declarative input (CLI-1).
//!
//! The keys of this first tracer only: instances, credentials, and syncs with one source and
//! their destinations. Secrets are referenced, never inline: an unknown key, an inline
//! `token` among them, is refused.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use url::Url;

use crate::Error;
use crate::secret::Secret;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Where the bare caches live, `<data dir>/git` by default (GIT-4).
    pub git_cache_dir: Option<PathBuf>,
    #[serde(default)]
    pub instances: BTreeMap<String, Instance>,
    #[serde(default)]
    pub credentials: BTreeMap<String, Credential>,
    #[serde(default)]
    pub syncs: BTreeMap<String, Sync>,
}

/// A forge instance, keyed by its instance id.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Instance {
    pub kind: String,
    pub url: Url,
    /// The origins the instance's credentials are presented to. By default github.com's
    /// three for `https://github.com`, the origin of `url` otherwise (CLI-6).
    #[serde(default)]
    pub origins: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credential {
    pub instance: String,
    pub kind: String,
    pub token_file: Option<PathBuf>,
    pub token_env: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sync {
    pub source: Endpoint,
    #[serde(default)]
    pub destinations: BTreeMap<String, Destination>,
}

/// A source: an organization on a forge, reached with a credential.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Endpoint {
    pub credential: String,
    pub org: String,
}

/// A destination: an organization on a forge, reached with a credential, and how Strait
/// protects the replicas it creates there (CLI-9).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Destination {
    pub credential: String,
    pub org: String,
    #[serde(default)]
    pub protections: Protections,
}

/// The protections of the replicas Strait creates, each on unless switched off for the
/// destination (ENG-67, CLI-9). These are the ones a Forgejo replica of a repository gets;
/// `lock_issues`, `forking_off`, `branch_protection` and `create_private` come with the
/// objects and destinations they protect.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Protections {
    /// The source's URL where the replica shows a link: Forgejo's website field.
    pub signposting: bool,
    /// CI, packages, the wiki and pull requests off.
    pub features_off: bool,
}

impl Default for Protections {
    fn default() -> Self {
        Protections {
            signposting: true,
            features_off: true,
        }
    }
}

impl Config {
    /// Reads and validates the file at `path`.
    pub fn load(path: &Path) -> Result<Config, Error> {
        let text = std::fs::read_to_string(path)
            .map_err(Error::io(format!("reading {}", path.display())))?;
        Config::parse(&text)
    }

    /// Parses and validates a configuration's text.
    pub fn parse(text: &str) -> Result<Config, Error> {
        let config: Config = toml::from_str(text).map_err(|error| parse_error(text, &error))?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), Error> {
        for (key, credential) in &self.credentials {
            if !self.instances.contains_key(&credential.instance) {
                return Err(Error::Config(format!(
                    "credentials.{key}: no instance {:?}",
                    credential.instance
                )));
            }
            if credential.token_file.is_some() == credential.token_env.is_some() {
                return Err(Error::Config(format!(
                    "credentials.{key}: set exactly one of token_file and token_env"
                )));
            }
        }
        for (key, instance) in &self.instances {
            instance
                .origins()
                .map_err(|error| Error::Config(format!("instances.{key}.origins: {error}")))?;
        }
        for (key, sync) in &self.syncs {
            let credentials =
                std::iter::once((format!("syncs.{key}.source"), &sync.source.credential)).chain(
                    sync.destinations.iter().map(|(name, destination)| {
                        (
                            format!("syncs.{key}.destinations.{name}"),
                            &destination.credential,
                        )
                    }),
                );
            for (path, credential) in credentials {
                if !self.credentials.contains_key(credential) {
                    return Err(Error::Config(format!(
                        "{path}: no credential {credential:?}"
                    )));
                }
            }
        }
        Ok(())
    }

    /// The instance a credential belongs to.
    pub fn instance_of(&self, credential: &str) -> (&str, &Instance, &Credential) {
        let credential = &self.credentials[credential];
        let (id, instance) = self
            .instances
            .get_key_value(&credential.instance)
            .expect("validated: every credential names an instance");
        (id, instance, credential)
    }
}

/// A parse error by its message and line only: TOML's own rendering quotes the line, which
/// may hold an inline secret.
fn parse_error(text: &str, error: &toml::de::Error) -> Error {
    let line = error.span().map(|span| {
        text.as_bytes()[..span.start.min(text.len())]
            .iter()
            .filter(|b| **b == b'\n')
            .count()
            + 1
    });
    Error::Config(match line {
        Some(line) => format!("line {line}: {}", error.message()),
        None => error.message().to_string(),
    })
}

impl Instance {
    /// The origins this instance's credentials may be presented to.
    pub fn origins(&self) -> Result<Vec<url::Origin>, String> {
        if self.origins.is_empty() {
            if self.url.host_str() == Some("github.com") {
                return Ok(["github.com", "api.github.com", "uploads.github.com"]
                    .into_iter()
                    .map(|host| Url::parse(&format!("https://{host}")).unwrap().origin())
                    .collect());
            }
            return Ok(vec![self.url.origin()]);
        }
        self.origins
            .iter()
            .map(|origin| {
                let text = if origin.contains("://") {
                    origin.clone()
                } else {
                    format!("https://{origin}")
                };
                Url::parse(&text)
                    .map(|url| url.origin())
                    .map_err(|error| format!("{origin:?}: {error}"))
            })
            .collect()
    }
}

impl Credential {
    /// Reads the secret the credential references. A file's trailing newline isn't part of
    /// the token.
    pub(crate) fn secret(&self, key: &str) -> Result<Secret, Error> {
        let value = match (&self.token_file, &self.token_env) {
            (Some(path), None) => std::fs::read_to_string(path).map_err(Error::io(format!(
                "credentials.{key}: reading its token_file"
            )))?,
            (None, Some(name)) => std::env::var(name).map_err(|_| {
                Error::Config(format!(
                    "credentials.{key}: the environment variable {name} isn't set"
                ))
            })?,
            _ => unreachable!("validated: exactly one of token_file and token_env"),
        };
        let value = value.trim_end_matches(['\r', '\n']);
        if value.is_empty() {
            return Err(Error::Config(format!(
                "credentials.{key}: the token is empty"
            )));
        }
        Ok(Secret::new(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = r#"
        [instances.github]
        kind = "github"
        url = "https://github.com"

        [instances.home]
        kind = "forgejo"
        url = "https://forgejo.example:3000/"

        [credentials.gh]
        instance = "github"
        kind = "github-pat"
        token_file = "/run/secrets/gh"

        [credentials.fj]
        instance = "home"
        kind = "token"
        token_env = "FORGEJO_TOKEN"

        [syncs.main]
        source = { credential = "gh", org = "acme" }

        [syncs.main.destinations.home]
        credential = "fj"
        org = "acme-replicas"
    "#;

    #[test]
    fn a_protection_is_switched_off_per_destination() {
        let text =
            format!("{VALID}\n[syncs.main.destinations.home.protections]\nfeatures_off = false\n");
        let config = Config::parse(&text).unwrap();
        let protections = &config.syncs["main"].destinations["home"].protections;
        assert!(!protections.features_off);
        assert!(protections.signposting, "the others stay on");

        let text = format!("{VALID}\n[syncs.main.destinations.home.protections]\nlocks = false\n");
        let error = Config::parse(&text).unwrap_err().to_string();
        assert!(error.contains("unknown field `locks`"), "{error}");
    }

    #[test]
    fn a_valid_file_parses() {
        let config = Config::parse(VALID).unwrap();
        let sync = &config.syncs["main"];
        assert_eq!(sync.source.org, "acme");
        assert_eq!(sync.destinations["home"].org, "acme-replicas");
        assert_eq!(
            sync.destinations["home"].protections,
            Protections {
                signposting: true,
                features_off: true,
            },
            "every protection is on by default"
        );
        let (id, instance, _) = config.instance_of("fj");
        assert_eq!(id, "home");
        assert_eq!(instance.kind, "forgejo");
    }

    #[test]
    fn github_com_presents_credentials_to_its_three_origins() {
        let config = Config::parse(VALID).unwrap();
        let origins: Vec<_> = config.instances["github"]
            .origins()
            .unwrap()
            .into_iter()
            .map(|origin| origin.ascii_serialization())
            .collect();
        assert_eq!(
            origins,
            [
                "https://github.com",
                "https://api.github.com",
                "https://uploads.github.com"
            ]
        );
        let home: Vec<_> = config.instances["home"]
            .origins()
            .unwrap()
            .into_iter()
            .map(|origin| origin.ascii_serialization())
            .collect();
        assert_eq!(home, ["https://forgejo.example:3000"]);
    }

    #[test]
    fn an_inline_token_is_refused() {
        let text = VALID.replace("token_env = \"FORGEJO_TOKEN\"", "token = \"ghp_inline\"");
        let error = Config::parse(&text).unwrap_err().to_string();
        assert!(error.contains("line 18: unknown field `token`"), "{error}");
        assert!(!error.contains("ghp_inline"), "{error}");
    }

    #[test]
    fn a_credential_needs_exactly_one_secret_reference() {
        let both = VALID.replace(
            "token_env = \"FORGEJO_TOKEN\"",
            "token_env = \"FORGEJO_TOKEN\"\ntoken_file = \"/x\"",
        );
        assert!(Config::parse(&both).is_err());
        let neither = VALID.replace("token_env = \"FORGEJO_TOKEN\"", "");
        assert!(Config::parse(&neither).is_err());
    }

    #[test]
    fn references_must_resolve() {
        let text = VALID.replace("credential = \"fj\"", "credential = \"nope\"");
        assert!(Config::parse(&text).is_err());
        let text = VALID.replace("instance = \"home\"", "instance = \"nowhere\"");
        assert!(Config::parse(&text).is_err());
    }

    #[test]
    fn a_token_file_loses_its_trailing_newline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token");
        std::fs::write(&path, "s3cret\n").unwrap();
        let credential = Credential {
            instance: "x".into(),
            kind: "token".into(),
            token_file: Some(path),
            token_env: None,
        };
        assert_eq!(credential.secret("c").unwrap().expose(), "s3cret");
    }
}
