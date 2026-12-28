// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A credential's keys (CLI-7): the instance it is for, its kind, and where its secret is
//! read from, a token's or a GitHub App's private key. The secret itself is never in the
//! file (CLI-11).

use std::path::PathBuf;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::secret::Secret;
use crate::{ConfigError, ConfigRule, Error};

/// The `kind` of a GitHub App, whose tokens the engine gets itself with a JWT it signs
/// (PROTO-23). Every other kind is a token.
const GITHUB_APP: &str = "github-app";

/// What reaches a forge, by reference: never the secret itself (CLI-7).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("if" = for_an_app(), "then" = an_app(), "else" = a_token()))]
pub struct Credential {
    /// The id of the instance it belongs to.
    pub instance: String,
    /// What it is: `github-app` or `github-pat` on GitHub, `token` on Forgejo and GitLab.
    #[schemars(extend("examples" = ["github-app", "github-pat", "token"]))]
    pub kind: String,
    /// The file holding the token. A token takes exactly one of `token_file` and
    /// `token_env`.
    pub token_file: Option<PathBuf>,
    /// The environment variable holding the token.
    pub token_env: Option<String>,
    /// The GitHub App's id.
    pub app_id: Option<u64>,
    /// The id of the GitHub App's installation on the source's account.
    pub installation_id: Option<u64>,
    /// The file holding the GitHub App's private key.
    pub private_key_file: Option<PathBuf>,
}

/// What `Credential::validate` asks of the keys of each kind, as the schema says it.
fn for_an_app() -> Value {
    json!({ "properties": { "kind": { "const": GITHUB_APP } } })
}

fn an_app() -> Value {
    json!({
        "required": ["app_id", "installation_id", "private_key_file"],
        "not": any_of(["token_file", "token_env"]),
    })
}

fn a_token() -> Value {
    json!({
        "oneOf": [{ "required": ["token_file"] }, { "required": ["token_env"] }],
        "not": any_of(["app_id", "installation_id", "private_key_file"]),
    })
}

fn any_of<const KEYS: usize>(keys: [&str; KEYS]) -> Value {
    let any = keys.map(|key| json!({ "required": [key] }));
    json!({ "anyOf": any.to_vec() })
}

/// A GitHub App's installation, as a credential names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct App {
    pub(crate) app_id: u64,
    pub(crate) installation_id: u64,
    pub(crate) private_key_file: PathBuf,
}

impl Credential {
    /// Refuses a credential that doesn't name its secret exactly once, in the keys of its
    /// kind.
    pub(super) fn validate(&self, key: &str) -> Result<(), Error> {
        let refused = |rule| {
            Err(Error::Config(ConfigError::key(
                format!("credentials.{key}"),
                rule,
            )))
        };
        let token = self.token_file.is_some() || self.token_env.is_some();
        let app = [
            self.app_id.is_some(),
            self.installation_id.is_some(),
            self.private_key_file.is_some(),
        ];
        if self.kind == GITHUB_APP {
            return match self.app() {
                Some(_) if !token => Ok(()),
                _ => refused(ConfigRule::AppKeys),
            };
        }
        if app.contains(&true) {
            return refused(ConfigRule::NotAnApp);
        }
        if self.token_file.is_some() == self.token_env.is_some() {
            return refused(ConfigRule::OneTokenSource);
        }
        Ok(())
    }

    /// The App's installation the credential is, if it is one.
    pub(crate) fn app(&self) -> Option<App> {
        Some(App {
            app_id: self.app_id?,
            installation_id: self.installation_id?,
            private_key_file: self.private_key_file.clone()?,
        })
    }

    /// Reads the token the credential references. A file's trailing newline isn't part of
    /// the token.
    pub(crate) fn secret(&self, key: &str) -> Result<Secret, Error> {
        let value = match (&self.token_file, &self.token_env) {
            (Some(path), None) => std::fs::read_to_string(path).map_err(Error::io(format!(
                "credentials.{key}: reading its token_file"
            )))?,
            (None, Some(name)) => std::env::var(name).map_err(|_| {
                Error::Config(ConfigError::key(
                    format!("credentials.{key}"),
                    ConfigRule::TokenEnvUnset(name.clone()),
                ))
            })?,
            _ => {
                return Err(Error::Config(ConfigError::key(
                    format!("credentials.{key}"),
                    ConfigRule::OneTokenSource,
                )));
            }
        };
        let value = value.trim_end_matches(['\r', '\n']);
        if value.is_empty() {
            return Err(Error::Config(ConfigError::key(
                format!("credentials.{key}"),
                ConfigRule::EmptyToken,
            )));
        }
        Ok(Secret::new(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::config::tests::VALID;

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

    /// A configuration whose source is read with a GitHub App, with the keys given.
    fn app(keys: &str) -> Result<Config, Error> {
        Config::parse(&VALID.replace(
            "kind = \"github-pat\"\n        token_file = \"/run/secrets/gh\"",
            &format!("kind = \"github-app\"\n{keys}"),
        ))
    }

    const APP: &str = "app_id = 1234\ninstallation_id = 5678\nprivate_key_file = \"/run/key.pem\"";

    #[test]
    fn a_github_app_names_its_app_its_installation_and_its_key() {
        let config = app(APP).unwrap();
        let expected = App {
            app_id: 1234,
            installation_id: 5678,
            private_key_file: "/run/key.pem".into(),
        };
        assert_eq!(config.credentials["gh"].app(), Some(expected));
        assert_eq!(config.credentials["fj"].app(), None);
    }

    #[test]
    fn a_github_app_takes_its_three_keys_and_no_token() {
        for keys in APP.lines() {
            let error = app(&APP.replace(keys, "")).unwrap_err().to_string();
            assert!(
                error.contains("credentials.gh: a github-app credential sets app_id"),
                "without {keys}: {error}"
            );
        }
        for token in ["token_file = \"/x\"", "token_env = \"X\""] {
            let error = app(&format!("{APP}\n{token}")).unwrap_err().to_string();
            assert!(error.contains("and no token_file or token_env"), "{error}");
        }
    }

    #[test]
    fn a_token_takes_no_key_of_an_app() {
        for key in APP.lines() {
            let text = VALID.replace(
                "token_env = \"FORGEJO_TOKEN\"",
                &format!("token_env = \"FORGEJO_TOKEN\"\n{key}"),
            );
            let error = Config::parse(&text).unwrap_err().to_string();
            assert!(
                error.contains("credentials.fj: app_id, installation_id and private_key_file"),
                "{error}"
            );
        }
    }

    /// CLI-11: a key pasted in the file is refused without being quoted, and the refusal
    /// says where it goes.
    #[test]
    fn an_inline_private_key_is_refused() {
        let inline = APP.replace(
            "private_key_file = \"/run/key.pem\"",
            "private_key = \"-----BEGIN SENTINEL-----\"",
        );
        let error = app(&inline).unwrap_err().to_string();
        assert!(
            error.contains("an inline `private_key` is refused"),
            "{error}"
        );
        assert!(error.contains("`private_key_file`"), "{error}");
        assert!(!error.contains("SENTINEL"), "{error}");
    }

    /// PROTO-23: the App's JWT goes to the API origin, which must be one the instance's
    /// credentials may be presented to.
    #[test]
    fn an_apps_instance_presents_credentials_to_its_api_origin() {
        let origins = |origins: &str| {
            let text = VALID.replace(
                "url = \"https://github.com\"",
                &format!("url = \"https://github.com\"\norigins = {origins}"),
            );
            let app = format!("kind = \"github-app\"\n{APP}");
            let pat = "kind = \"github-pat\"\n        token_file = \"/run/secrets/gh\"";
            Config::parse(&text.replace(pat, &app))
        };
        assert!(origins("[\"github.com\", \"api.github.com\"]").is_ok());
        let error = origins("[\"github.com\"]").unwrap_err().to_string();
        assert!(
            error.contains("instances.github.origins: https://api.github.com isn't among them"),
            "{error}"
        );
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
            app_id: None,
            installation_id: None,
            private_key_file: None,
        };
        assert_eq!(credential.secret("c").unwrap().expose(), "s3cret");
    }
}
