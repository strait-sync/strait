// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The configuration file: one TOML file, the deployment's only declarative input (CLI-1).
//!
//! The keys of this first tracer only: instances, credentials, and syncs with one source and
//! their destinations, each a namespace named with `org` or `user` (ADR 0017). Secrets are
//! referenced, never inline: an unknown key, an inline `token` among them, is refused.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jiff::SignedDuration;
use serde::Deserialize;
use strait_sdk::protocol::{Namespace, NamespaceKind};
use url::Url;

use crate::Error;
use crate::secret::Secret;

/// The `kind` of a GitLab instance, whose personal namespaces wait for a test (SCOPE-25).
const GITLAB: &str = "gitlab";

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

/// A source: a namespace on a forge, reached with a credential (CLI-8).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Endpoint {
    pub credential: String,
    /// An organization's login; exactly one of `org` and `user` is set.
    pub org: Option<String>,
    /// A user's login, for their personal namespace.
    pub user: Option<String>,
}

/// A destination: a namespace on a forge, reached with a credential, and how Strait
/// protects the replicas it creates there (CLI-9).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Destination {
    pub credential: String,
    /// An organization's login, or a GitLab group's path; exactly one of `org` and `user`
    /// is set.
    pub org: Option<String>,
    /// A user's login, for their personal namespace.
    pub user: Option<String>,
    #[serde(default)]
    pub protections: Protections,
    /// How long a tip a drift correction overwrote stays on a replica: 90 days by default,
    /// `0` to keep none (GIT-16).
    #[serde(default = "KeepTips::overwritten")]
    pub keep_overwritten_tips: KeepTips,
    /// How long a tip a source force push or deletion replaced stays on a replica: none by
    /// default, `true` for 90 days, or a duration (GIT-17).
    #[serde(default)]
    pub keep_rewritten_tips: KeepTips,
}

/// How long kept tips of one kind stay on a replica; `None` keeps none (GIT-16, GIT-17).
/// Written as a duration (`"90d"`), `0` or `false` for none, or `true` for 90 days.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeepTips(pub Option<SignedDuration>);

impl KeepTips {
    /// What `true` means, and how long overwritten tips stay by default.
    pub const DEFAULT: SignedDuration = SignedDuration::from_hours(90 * 24);

    fn overwritten() -> KeepTips {
        KeepTips(Some(KeepTips::DEFAULT))
    }
}

impl<'de> Deserialize<'de> for KeepTips {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Written {
            Flag(bool),
            Number(i64),
            Text(String),
        }
        let keep = match Written::deserialize(deserializer)? {
            Written::Flag(true) => Some(KeepTips::DEFAULT),
            Written::Flag(false) | Written::Number(0) => None,
            Written::Number(_) => {
                return Err(serde::de::Error::custom(
                    "a duration takes a unit, such as \"90d\"; 0 keeps none",
                ));
            }
            Written::Text(text) => {
                let duration = parse_duration(&text).map_err(serde::de::Error::custom)?;
                (!duration.is_zero()).then_some(duration)
            }
        };
        Ok(KeepTips(keep))
    }
}

/// A duration as the file writes it: a number and a unit, `s`, `m`, `h` or `d`, such as
/// `30s` or `90d`; `0` alone is none (CLI-4).
pub fn parse_duration(text: &str) -> Result<SignedDuration, String> {
    if text == "0" {
        return Ok(SignedDuration::ZERO);
    }
    let invalid =
        || format!("{text:?} isn't a duration such as \"30s\", \"5m\", \"1h\" or \"90d\"");
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .filter(|at| *at > 0)
        .ok_or_else(invalid)?;
    let (number, unit) = text.split_at(split);
    let number: i64 = number.parse().map_err(|_| invalid())?;
    let seconds = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        _ => return Err(invalid()),
    };
    number
        .checked_mul(seconds)
        .map(SignedDuration::from_secs)
        .ok_or_else(invalid)
}

impl Endpoint {
    /// The namespace the source names.
    pub fn namespace(&self) -> Namespace {
        namespace(&self.org, &self.user).expect("validated: exactly one of org and user")
    }
}

impl Destination {
    /// The namespace the destination names.
    pub fn namespace(&self) -> Namespace {
        namespace(&self.org, &self.user).expect("validated: exactly one of org and user")
    }
}

/// The namespace `org` or `user` names, if exactly one of them is set.
fn namespace(org: &Option<String>, user: &Option<String>) -> Option<Namespace> {
    match (org, user) {
        (Some(login), None) => Some(Namespace {
            kind: NamespaceKind::Organization,
            login: login.clone(),
        }),
        (None, Some(login)) => Some(Namespace {
            kind: NamespaceKind::User,
            login: login.clone(),
        }),
        _ => None,
    }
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
            let namespaces = std::iter::once((
                format!("syncs.{key}.source"),
                &sync.source.org,
                &sync.source.user,
            ))
            .chain(sync.destinations.iter().map(|(name, destination)| {
                (
                    format!("syncs.{key}.destinations.{name}"),
                    &destination.org,
                    &destination.user,
                )
            }));
            for (path, org, user) in namespaces {
                if namespace(org, user).is_none() {
                    return Err(Error::Config(format!(
                        "{path}: set exactly one of org and user"
                    )));
                }
            }
            for (name, destination) in &sync.destinations {
                let (_, instance, _) = self.instance_of(&destination.credential);
                if instance.kind == GITLAB && destination.user.is_some() {
                    return Err(Error::Config(format!(
                        "syncs.{key}.destinations.{name}: a user namespace on a GitLab \
                         destination isn't supported yet; use a group with org"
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
    fn kept_tips_are_overwritten_for_90_days_and_rewritten_never_by_default() {
        let destination = &Config::parse(VALID).unwrap().syncs["main"].destinations["home"];
        assert_eq!(
            destination.keep_overwritten_tips,
            KeepTips(Some(SignedDuration::from_hours(90 * 24)))
        );
        assert_eq!(destination.keep_rewritten_tips, KeepTips(None));

        let keep = |lines: &str| {
            let text = format!("{VALID}{lines}\n");
            let config = Config::parse(&text)?;
            let destination = &config.syncs["main"].destinations["home"];
            Ok::<_, Error>((
                destination.keep_overwritten_tips,
                destination.keep_rewritten_tips,
            ))
        };
        let days = |n: i64| KeepTips(Some(SignedDuration::from_hours(n * 24)));
        assert_eq!(
            keep("keep_overwritten_tips = 0\nkeep_rewritten_tips = true").unwrap(),
            (KeepTips(None), days(90))
        );
        assert_eq!(
            keep("keep_overwritten_tips = \"7d\"\nkeep_rewritten_tips = \"12h\"").unwrap(),
            (days(7), KeepTips(Some(SignedDuration::from_hours(12))))
        );
        assert_eq!(
            keep("keep_overwritten_tips = \"0\"\nkeep_rewritten_tips = false").unwrap(),
            (KeepTips(None), KeepTips(None))
        );
        for refused in [
            "keep_overwritten_tips = 90",
            "keep_overwritten_tips = \"90\"",
            "keep_rewritten_tips = \"3w\"",
        ] {
            assert!(keep(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn durations_take_a_number_and_a_unit() {
        assert_eq!(parse_duration("30s"), Ok(SignedDuration::from_secs(30)));
        assert_eq!(parse_duration("5m"), Ok(SignedDuration::from_mins(5)));
        assert_eq!(parse_duration("1h"), Ok(SignedDuration::from_hours(1)));
        assert_eq!(parse_duration("90d"), Ok(SignedDuration::from_hours(2_160)));
        assert_eq!(parse_duration("0"), Ok(SignedDuration::ZERO));
        for refused in ["", "d", "1.5h", "-1d", "1 d", "10"] {
            assert!(parse_duration(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn a_valid_file_parses() {
        let config = Config::parse(VALID).unwrap();
        let sync = &config.syncs["main"];
        assert_eq!(sync.source.org.as_deref(), Some("acme"));
        assert_eq!(
            sync.destinations["home"].org.as_deref(),
            Some("acme-replicas")
        );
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
    fn a_source_and_a_destination_each_name_an_organization_or_a_user() {
        let text = VALID
            .replace(r#"org = "acme" }"#, r#"user = "ada" }"#)
            .replace(r#"org = "acme-replicas""#, r#"user = "ada-replicas""#);
        let config = Config::parse(&text).unwrap();
        let sync = &config.syncs["main"];
        assert_eq!(
            sync.source.namespace(),
            Namespace {
                kind: NamespaceKind::User,
                login: "ada".into()
            }
        );
        assert_eq!(
            sync.destinations["home"].namespace(),
            Namespace {
                kind: NamespaceKind::User,
                login: "ada-replicas".into()
            }
        );
        let config = Config::parse(VALID).unwrap();
        assert_eq!(
            config.syncs["main"].source.namespace().kind,
            NamespaceKind::Organization
        );
    }

    #[test]
    fn a_source_with_both_or_neither_of_org_and_user_is_refused() {
        for (from, to) in [
            (r#"org = "acme" }"#, r#"org = "acme", user = "ada" }"#),
            (r#", org = "acme" }"#, " }"),
        ] {
            let error = Config::parse(&VALID.replace(from, to))
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("syncs.main.source: set exactly one of org and user"),
                "{error}"
            );
        }
    }

    #[test]
    fn a_destination_with_both_or_neither_of_org_and_user_is_refused() {
        for to in ["org = \"acme-replicas\"\nuser = \"ada\"", ""] {
            let text = VALID.replace(r#"org = "acme-replicas""#, to);
            let error = Config::parse(&text).unwrap_err().to_string();
            assert!(
                error.contains("syncs.main.destinations.home: set exactly one of org and user"),
                "{error}"
            );
        }
    }

    #[test]
    fn a_user_on_a_gitlab_destination_is_refused_until_its_test_lands() {
        let gitlab = VALID.replace(
            "kind = \"forgejo\"\n        url = \"https://forgejo.example:3000/\"",
            "kind = \"gitlab\"\n        url = \"https://gitlab.example/\"",
        );
        assert!(gitlab.contains("\"gitlab\""));
        Config::parse(&gitlab).expect("a group on GitLab is an org");
        let text = gitlab.replace(r#"org = "acme-replicas""#, r#"user = "ada""#);
        let error = Config::parse(&text).unwrap_err().to_string();
        assert!(
            error.contains("syncs.main.destinations.home: a user namespace on a GitLab"),
            "{error}"
        );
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
