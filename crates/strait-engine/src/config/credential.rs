// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A credential's keys (CLI-7): the instance it is for, its kind, and where its secret is
//! read from. The secret itself is never in the file (CLI-11).

use std::path::PathBuf;

use serde::Deserialize;

use crate::secret::Secret;
use crate::{ConfigError, ConfigRule, Error};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credential {
    pub instance: String,
    pub kind: String,
    pub token_file: Option<PathBuf>,
    pub token_env: Option<String>,
}

impl Credential {
    /// Refuses a credential that doesn't name its secret exactly once.
    pub(super) fn validate(&self, key: &str) -> Result<(), Error> {
        if self.token_file.is_some() == self.token_env.is_some() {
            return Err(Error::Config(ConfigError::key(
                format!("credentials.{key}"),
                ConfigRule::OneTokenSource,
            )));
        }
        Ok(())
    }

    /// Reads the secret the credential references. A file's trailing newline isn't part of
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
            _ => unreachable!("validated: exactly one of token_file and token_env"),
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
