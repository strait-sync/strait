// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The configuration file: one TOML file, the deployment's only declarative input (CLI-1).
//!
//! The keys so far: the deployment keys of CLI-5, instances with every key of CLI-6,
//! credentials, and syncs with one source and their destinations, each a namespace named
//! with `org` or `user` (ADR 0017). Secrets are referenced, never inline: an unknown key, an
//! inline `token` or `private_key` among them, is refused.
//!
//! The user guide lists every key, and only those, in `docs/guide/src/configuration.md`: a
//! key added or removed here changes its tables, or the `guide` test fails. The JSON Schema
//! editors check the file against is generated from these types ([`schema()`]), and says of
//! a value what parsing it does.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jiff::SignedDuration;
use schemars::JsonSchema;
use serde::Deserialize;
use strait_sdk::model::Visibility;

use crate::{ConfigError, ConfigRule, Error};

pub mod credential;
pub mod deployment;
mod instance;
mod schema;
mod scratch;
pub mod selection;
mod sync;
mod written;

pub(crate) use credential::App;
pub use credential::Credential;
pub use deployment::LogFormat;
use instance::GITLAB;
pub(crate) use instance::origins_error;
pub use instance::{BackoffKeys, BucketKeys, Instance, WindowKeys};
pub use schema::schema;
pub use selection::{Rule, Selection};
use sync::namespace;
pub(crate) use sync::path_for;
pub use sync::{Destination, Endpoint, Protections, Sync};
use written::some_duration;
pub use written::{KeepTips, parse_duration, parse_size};

/// Strait's configuration file (CLI-1). A key left out takes its default.
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Config {
    // The deployment keys (CLI-5): each takes its default, which its method in `deployment`
    // gives, when left out.
    /// How often every source is swept, never below `1m` (ENG-9).
    #[serde(default, deserialize_with = "some_duration")]
    #[schemars(with = "schema::Duration", extend("default" = "5m"))]
    pub cycle: Option<SignedDuration>,
    /// How long a renamed or deleted account may still show under its former login on the
    /// replicas (ENG-10).
    #[serde(default, deserialize_with = "some_duration")]
    #[schemars(with = "schema::Duration", extend("default" = "1h"))]
    pub attribution_bound: Option<SignedDuration>,
    /// How often relations between issues are asked for: `1h`, or `cycle` when it is longer. It
    /// is never below `cycle` (ENG-10).
    #[serde(default, deserialize_with = "some_duration")]
    #[schemars(with = "schema::Duration", extend("default" = "1h"))]
    pub relation_probe_interval: Option<SignedDuration>,
    /// How often the labels, milestones and releases of a repository are listed in full
    /// (ENG-10).
    #[serde(
        default,
        rename = "collection_listing_interval",
        deserialize_with = "some_duration"
    )]
    #[schemars(with = "schema::Duration", extend("default" = "1h"))]
    pub collection_listing: Option<SignedDuration>,
    /// How long before an object that kept failing, or a refused ref, is tried again (ENG-14).
    #[serde(default, deserialize_with = "some_duration")]
    #[schemars(with = "schema::Duration", extend("default" = "24h"))]
    pub rejected_retry_interval: Option<SignedDuration>,
    /// How long after its last completed sweep a sync is stale: three times `cycle` by default
    /// (ADR 0016).
    #[serde(default, deserialize_with = "some_duration")]
    #[schemars(with = "schema::Duration")]
    pub stale_after: Option<SignedDuration>,
    /// How long a condition stays degraded before it needs action (ADR 0016).
    #[serde(default, deserialize_with = "some_duration")]
    #[schemars(with = "schema::Duration", extend("default" = "24h"))]
    pub escalate_after: Option<SignedDuration>,
    /// How long before a token expires Strait warns of it (ADR 0010).
    #[serde(default, deserialize_with = "some_duration")]
    #[schemars(with = "schema::Duration", extend("default" = "30d"))]
    pub expiry_warning: Option<SignedDuration>,
    /// How long the sync log keeps an entry (ST-28).
    #[serde(default, deserialize_with = "some_duration")]
    #[schemars(with = "schema::Duration", extend("default" = "90d"))]
    pub log_retention: Option<SignedDuration>,
    /// How long the sync log keeps the content an entry overwrote (ST-28).
    #[serde(default, deserialize_with = "some_duration")]
    #[schemars(with = "schema::Duration", extend("default" = "30d"))]
    pub log_content_retention: Option<SignedDuration>,
    /// How the process log is written (ADR 0016).
    #[serde(default)]
    #[schemars(extend("default" = "text"))]
    pub log_format: LogFormat,
    /// Where the bare Git caches live: `git` in the data directory by default (GIT-4).
    pub git_cache_dir: Option<PathBuf>,
    /// The socket the daemon listens on: `control.sock` in the data directory by default
    /// (ADR 0010).
    pub control_socket: Option<PathBuf>,
    /// The forges Strait talks to, by an id you choose and never change (CLI-6, CLI-12).
    #[serde(default)]
    pub instances: BTreeMap<String, Instance>,
    /// The credentials the syncs use, by a name you choose (CLI-7).
    #[serde(default)]
    pub credentials: BTreeMap<String, Credential>,
    /// The syncs, by a name you choose: a source namespace each, and the destinations it is
    /// copied to (CLI-8).
    #[serde(default)]
    pub syncs: BTreeMap<String, Sync>,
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
        self.validate_deployment()?;
        for (key, credential) in &self.credentials {
            if !self.instances.contains_key(&credential.instance) {
                return Err(Error::Config(ConfigError::key(
                    format!("credentials.{key}"),
                    ConfigRule::NoInstance(credential.instance.clone()),
                )));
            }
            credential.validate(key)?;
        }
        for (key, instance) in &self.instances {
            let origins = instance
                .origins()
                .map_err(|error| origins_error(key, error))?;
            let api = instance.api_root().origin();
            let apps =
                |credential: &Credential| credential.instance == *key && credential.app().is_some();
            if self.credentials.values().any(apps) && !origins.contains(&api) {
                let error = format!(
                    "{} isn't among them, and a github-app credential is presented there",
                    api.ascii_serialization()
                );
                return Err(origins_error(key, error));
            }
            for (bucket, keys) in &instance.budgets {
                for window in keys.windows.iter().flatten() {
                    if window.limit == 0 || window.period <= SignedDuration::ZERO {
                        return Err(Error::Config(ConfigError::key(
                            format!("instances.{key}.budgets.{bucket}"),
                            ConfigRule::BudgetWindow,
                        )));
                    }
                }
            }
            let schedule = instance.backoff();
            if schedule.initial <= SignedDuration::ZERO || schedule.max < schedule.initial {
                return Err(Error::Config(ConfigError::key(
                    format!("instances.{key}.backoff"),
                    ConfigRule::BackoffSchedule,
                )));
            }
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
                    return Err(Error::Config(ConfigError::key(
                        path,
                        ConfigRule::NoCredential(credential.clone()),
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
                    return Err(Error::Config(ConfigError::key(
                        path,
                        ConfigRule::OneNamespace,
                    )));
                }
            }
            for (name, destination) in &sync.destinations {
                let (_, instance, _) = self.instance_of(&destination.credential);
                if instance.kind == GITLAB && destination.user.is_some() {
                    return Err(Error::Config(ConfigError::key(
                        format!("syncs.{key}.destinations.{name}"),
                        ConfigRule::GitLabUser,
                    )));
                }
                for (repository, path) in &destination.paths {
                    let at = || format!("syncs.{key}.destinations.{name}.paths");
                    let named = match repository.strip_prefix("id:") {
                        Some(id) => !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()),
                        None => repository.split_once('/').is_some_and(|(owner, name)| {
                            !owner.is_empty() && !name.is_empty() && !name.contains('/')
                        }),
                    };
                    if !named {
                        return Err(Error::Config(ConfigError::key(
                            at(),
                            ConfigRule::PathRepository(repository.clone()),
                        )));
                    }
                    if path.is_empty() || path.contains('/') {
                        return Err(Error::Config(ConfigError::key(
                            at(),
                            ConfigRule::PathName(path.clone()),
                        )));
                    }
                }
                // Publishing on Codeberg is a person's explicit act, never a default
                // (ENG-60, SCOPE-2).
                if instance.is_codeberg() && destination.ceiling != Some(Visibility::Public) {
                    return Err(Error::Config(ConfigError::key(
                        format!("syncs.{key}.destinations.{name}"),
                        ConfigRule::CodebergCeiling,
                    )));
                }
            }
        }
        self.validate_scratch_namespaces()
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
/// may hold an inline secret. An inline `token` or `private_key`, refused as an unknown field
/// in whichever table it sits, says where the secret goes instead: a credential's reference
/// (CLI-11).
fn parse_error(text: &str, error: &toml::de::Error) -> Error {
    let line = error.span().map(|span| {
        text.as_bytes()[..span.start.min(text.len())]
            .iter()
            .filter(|b| **b == b'\n')
            .count()
            + 1
    });
    let message = error.message();
    let message = if message.starts_with("unknown field `token`,") {
        "an inline `token` is refused: a credential names a file holding it with \
         `token_file`, or an environment variable with `token_env`"
    } else if message.starts_with("unknown field `private_key`,") {
        "an inline `private_key` is refused: a credential names the file holding it with \
         `private_key_file`"
    } else {
        message
    };
    let message = message.to_string();
    Error::Config(ConfigError::Parse { line, message })
}

#[cfg(test)]
mod tests {
    use jiff::SignedDuration;
    use strait_sdk::protocol::{Namespace, NamespaceKind};

    use super::*;
    use crate::pacing::backoff::Schedule;
    use crate::pacing::budget::{BucketLimits, Reserve, Window};

    pub(super) const VALID: &str = r#"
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
        assert!(protections.lock_issues, "the others stay on");

        let text =
            format!("{VALID}\n[syncs.main.destinations.home.protections]\nlock_issues = false\n");
        let config = Config::parse(&text).unwrap();
        assert!(
            !config.syncs["main"].destinations["home"]
                .protections
                .lock_issues
        );

        let text = format!("{VALID}\n[syncs.main.destinations.home.protections]\nlocks = false\n");
        let error = Config::parse(&text).unwrap_err().to_string();
        assert!(error.contains("unknown field `locks`"), "{error}");
    }

    #[test]
    fn a_path_override_names_a_repository_by_its_full_name_or_its_id() {
        let text = format!(
            "{VALID}paths = {{ \"Acme/Widgets\" = \"gizmos\", \"id:42\" = \"sprockets\" }}\n"
        );
        let config = Config::parse(&text).unwrap();
        let destination = &config.syncs["main"].destinations["home"];
        assert_eq!(destination.path_for("7", "acme/widgets"), Some("gizmos"));
        assert_eq!(
            destination.path_for("42", "acme/widgets"),
            Some("sprockets")
        );
        assert_eq!(destination.path_for("7", "acme/gadgets"), None);

        for (refused, rule) in [
            ("{ widgets = \"gizmos\" }", "names no repository"),
            ("{ \"id:x\" = \"gizmos\" }", "names no repository"),
            ("{ \"acme/widgets\" = \"replicas/gizmos\" }", "isn't a path"),
            ("{ \"acme/widgets\" = \"\" }", "isn't a path"),
        ] {
            let text = format!("{VALID}paths = {refused}\n");
            let error = Config::parse(&text).unwrap_err().to_string();
            assert!(
                error.contains("syncs.main.destinations.home.paths") && error.contains(rule),
                "{refused}: {error}"
            );
        }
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
    fn sizes_take_a_number_and_a_binary_unit() {
        assert_eq!(parse_size("512B"), Ok(512));
        assert_eq!(parse_size("64KiB"), Ok(64 << 10));
        assert_eq!(parse_size("500MiB"), Ok(500 << 20));
        assert_eq!(parse_size("5GiB"), Ok(5 << 30));
        assert_eq!(parse_size("2TiB"), Ok(2 << 40));
        assert_eq!(parse_size("0"), Ok(0));
        for refused in [
            "",
            "GiB",
            "5GB",
            "5 GiB",
            "1.5GiB",
            "-1GiB",
            "5",
            "99999999TiB",
        ] {
            assert!(parse_size(refused).is_err(), "{refused}");
        }
    }

    /// CLI-8, CLI-9, GIT-22, GIT-24: each source namespace may download 5 GiB of LFS
    /// objects a month unless its sync says otherwise, and a destination takes LFS objects
    /// unless it has `lfs = false`.
    #[test]
    fn the_lfs_allowance_is_5_gib_and_lfs_on_unless_set() {
        let config = Config::parse(VALID).unwrap();
        assert_eq!(config.syncs["main"].lfs_allowance, 5 << 30);
        assert!(config.syncs["main"].destinations["home"].lfs);

        let text = VALID
            .replace(
                "source = { credential = \"gh\", org = \"acme\" }",
                "source = { credential = \"gh\", org = \"acme\" }\nlfs_allowance = \"200MiB\"",
            )
            .replace(
                "org = \"acme-replicas\"",
                "org = \"acme-replicas\"\nlfs = false",
            );
        let config = Config::parse(&text).unwrap();
        assert_eq!(config.syncs["main"].lfs_allowance, 200 << 20);
        assert!(!config.syncs["main"].destinations["home"].lfs);

        let text = VALID.replace(
            "source = { credential = \"gh\", org = \"acme\" }",
            "source = { credential = \"gh\", org = \"acme\" }\nlfs_allowance = \"5GB\"",
        );
        let error = Config::parse(&text).unwrap_err().to_string();
        assert!(error.contains("isn't a size"), "{error}");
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
                forking_off: true,
                branch_protection: true,
                lock_issues: true,
                create_private: None,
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
        assert!(
            error.contains("line 18: an inline `token` is refused"),
            "{error}"
        );
        assert!(
            error.contains("`token_file`") && error.contains("`token_env`"),
            "{error}"
        );
        assert!(!error.contains("ghp_inline"), "{error}");
    }

    #[test]
    fn an_inline_token_outside_a_credential_is_sent_to_one() {
        let text = VALID.replace(
            "credential = \"fj\"\n",
            "credential = \"fj\"\ntoken = \"ghp_inline\"\n",
        );
        let error = Config::parse(&text).unwrap_err().to_string();
        assert!(error.contains("an inline `token` is refused"), "{error}");
        assert!(error.contains("a credential names"), "{error}");
        assert!(!error.contains("ghp_inline"), "{error}");
    }

    #[test]
    fn a_misspelt_token_reference_is_an_unknown_field() {
        let text = VALID.replace("token_env = ", "token_envv = ");
        let error = Config::parse(&text).unwrap_err().to_string();
        assert!(error.contains("unknown field `token_envv`"), "{error}");
    }

    #[test]
    fn references_must_resolve() {
        let text = VALID.replace("credential = \"fj\"", "credential = \"nope\"");
        assert!(Config::parse(&text).is_err());
        let text = VALID.replace("instance = \"home\"", "instance = \"nowhere\"");
        assert!(Config::parse(&text).is_err());
    }

    /// Every key of CLI-6 left out takes its stated default.
    #[test]
    fn every_instance_key_left_out_takes_its_default() {
        let config = Config::parse(VALID).unwrap();
        for instance in config.instances.values() {
            assert!(instance.repeated_listings());
            assert_eq!(instance.reserve, Reserve::new(0.2).unwrap());
            assert_eq!(
                instance.backoff(),
                Schedule {
                    initial: SignedDuration::from_secs(30),
                    max: SignedDuration::from_mins(30),
                }
            );
            assert_eq!(instance.scratch_namespace, None);
            assert!(instance.settings.is_empty());
            assert!(instance.budgets.is_empty());
        }

        // GitHub's limits come from its headers: no configured window but Git's, which
        // sends none: 15 reads a second.
        let github = &config.instances["github"];
        for bucket in ["rest", "graphql", "search"] {
            assert_eq!(github.bucket(bucket), BucketLimits::default(), "{bucket}");
        }
        assert_eq!(
            github.bucket("git"),
            BucketLimits {
                windows: vec![Window {
                    limit: 15,
                    period: SignedDuration::from_secs(1)
                }],
                serial: false,
            }
        );
        // Forgejo's `api`: 5,000 an hour, serial; its `git`: no limit.
        let forgejo = &config.instances["home"];
        assert_eq!(
            forgejo.bucket("api"),
            BucketLimits {
                windows: vec![Window {
                    limit: 5_000,
                    period: SignedDuration::from_hours(1)
                }],
                serial: true,
            }
        );
        assert_eq!(forgejo.bucket("git"), BucketLimits::default());

        // Repeated listings are off by default on GitLab.com and Codeberg only.
        for (url, expected) in [
            ("https://gitlab.com", false),
            ("https://codeberg.org/", false),
            ("https://gitlab.example", true),
        ] {
            // A Codeberg destination must state its ceiling; any other may.
            let text =
                VALID.replace("https://forgejo.example:3000/", url) + "ceiling = \"public\"\n";
            let config = Config::parse(&text).unwrap();
            assert_eq!(
                config.instances["home"].repeated_listings(),
                expected,
                "{url}"
            );
        }
    }

    #[test]
    fn gitlab_com_gets_its_free_plans_limits_and_no_other_gitlab_does() {
        let gitlab = |url: &str| {
            let text = VALID.replace(
                "kind = \"forgejo\"\n        url = \"https://forgejo.example:3000/\"",
                &format!("kind = \"gitlab\"\n        url = \"{url}\""),
            );
            Config::parse(&text).unwrap().instances["home"].clone()
        };
        let window = |limit, period| Window { limit, period };
        let com = gitlab("https://gitlab.com");
        assert_eq!(
            com.bucket("api").windows,
            [
                window(100, SignedDuration::from_mins(1)),
                window(5_000, SignedDuration::from_hours(1)),
            ]
        );
        assert_eq!(
            com.bucket("uploads").windows,
            [window(300, SignedDuration::from_mins(1))]
        );
        assert_eq!(com.bucket("git"), BucketLimits::default());
        let own = gitlab("https://gitlab.example");
        for bucket in ["api", "git", "uploads"] {
            assert_eq!(own.bucket(bucket), BucketLimits::default(), "{bucket}");
        }
    }

    #[test]
    fn every_instance_key_is_configurable() {
        let text = VALID.replace(
            "url = \"https://forgejo.example:3000/\"",
            "url = \"https://codeberg.org/\"
            repeated_listings = true
            reserve = 0.1
            scratch_namespace = \"strait-scratch\"
            budgets.api = { windows = [{ limit = 10, period = \"1h\" }, { limit = 2, period = \"1s\" }] }
            budgets.git = { serial = true }
            backoff = { initial = \"5s\" }
            settings = { anything = [1, \"two\"] }",
        ) + "ceiling = \"public\"\n";
        let config = Config::parse(&text).unwrap();
        let home = &config.instances["home"];
        assert!(home.repeated_listings());
        assert_eq!(home.reserve, Reserve::new(0.1).unwrap());
        assert_eq!(home.scratch_namespace.as_deref(), Some("strait-scratch"));
        assert_eq!(
            home.bucket("api"),
            BucketLimits {
                windows: vec![
                    Window {
                        limit: 10,
                        period: SignedDuration::from_hours(1)
                    },
                    Window {
                        limit: 2,
                        period: SignedDuration::from_secs(1)
                    },
                ],
                serial: true,
            },
            "serial keeps Forgejo's default"
        );
        assert_eq!(
            home.bucket("git"),
            BucketLimits {
                windows: Vec::new(),
                serial: true
            }
        );
        assert_eq!(
            home.backoff(),
            Schedule {
                initial: SignedDuration::from_secs(5),
                max: SignedDuration::from_mins(30),
            }
        );
        assert!(home.settings.contains_key("anything"));
    }

    #[test]
    fn instance_keys_out_of_range_are_refused() {
        for (keys, expected) in [
            ("reserve = 1.0", "a reserve is a share in [0, 1)"),
            ("reserve = -0.5", "a reserve is a share in [0, 1)"),
            (
                "budgets.api = { windows = [{ limit = 0, period = \"1h\" }] }",
                "instances.home.budgets.api: a window takes a limit of at least 1",
            ),
            (
                "budgets.api = { windows = [{ limit = 1, period = \"0\" }] }",
                "instances.home.budgets.api: a window takes a limit of at least 1",
            ),
            (
                "budgets.api = { windows = [{ limit = 1, period = \"1x\" }] }",
                "isn't a duration",
            ),
            ("budgets.api = { limit = 1 }", "unknown field `limit`"),
            (
                "backoff = { initial = \"1h\" }",
                "instances.home.backoff: initial must be longer than 0",
            ),
            (
                "backoff = { initial = \"0\" }",
                "instances.home.backoff: initial must be longer than 0",
            ),
        ] {
            let text = VALID.replace(
                "url = \"https://forgejo.example:3000/\"",
                &format!("url = \"https://forgejo.example:3000/\"\n{keys}"),
            );
            let error = Config::parse(&text).unwrap_err().to_string();
            assert!(error.contains(expected), "{keys}: {error}");
        }
    }
}
