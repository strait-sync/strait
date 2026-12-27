// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The configuration file: one TOML file, the deployment's only declarative input (CLI-1).
//!
//! The keys so far: the deployment keys of CLI-5, instances with every key of CLI-6,
//! credentials, and syncs with one source and their destinations, each a namespace named
//! with `org` or `user` (ADR 0017). Secrets are referenced, never inline: an unknown key, an
//! inline `token` among them, is refused.
//!
//! The user guide lists every key, and only those, in `docs/guide/src/configuration.md`: a
//! key added or removed here changes its tables, or the `guide` test fails.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use strait_sdk::model::Visibility;
use strait_sdk::protocol::{Namespace, NamespaceKind};
use url::Url;

use crate::pacing::backoff::Schedule;
use crate::pacing::budget::{BucketLimits, InstanceBudgets, Reserve, Window};
use crate::secret::Secret;
use crate::{ConfigError, ConfigRule, Error};

pub mod deployment;
mod scratch;
pub mod selection;

pub use deployment::LogFormat;
pub use selection::{Rule, Selection};

/// The `kind` of a GitLab instance, whose personal namespaces wait for a test (SCOPE-25).
const GITLAB: &str = "gitlab";
/// The `kind` of a Forgejo instance, which sends no rate-limit headers (FJ-4).
const FORGEJO: &str = "forgejo";
/// The `kind` of a GitHub instance, which recommends at most 15 Git reads a second (GIT-7).
const GITHUB: &str = "github";

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The deployment keys (CLI-5): each takes its default, which its method in
    /// [`deployment`] gives, when left out.
    #[serde(default, deserialize_with = "some_duration")]
    pub cycle: Option<SignedDuration>,
    #[serde(default, deserialize_with = "some_duration")]
    pub attribution_bound: Option<SignedDuration>,
    #[serde(default, deserialize_with = "some_duration")]
    pub relation_probe_interval: Option<SignedDuration>,
    #[serde(
        default,
        rename = "collection_listing_interval",
        deserialize_with = "some_duration"
    )]
    pub collection_listing: Option<SignedDuration>,
    #[serde(default, deserialize_with = "some_duration")]
    pub rejected_retry_interval: Option<SignedDuration>,
    #[serde(default, deserialize_with = "some_duration")]
    pub stale_after: Option<SignedDuration>,
    #[serde(default, deserialize_with = "some_duration")]
    pub escalate_after: Option<SignedDuration>,
    #[serde(default, deserialize_with = "some_duration")]
    pub expiry_warning: Option<SignedDuration>,
    #[serde(default, deserialize_with = "some_duration")]
    pub log_retention: Option<SignedDuration>,
    #[serde(default, deserialize_with = "some_duration")]
    pub log_content_retention: Option<SignedDuration>,
    #[serde(default)]
    pub log_format: LogFormat,
    /// Where the bare caches live, `<data dir>/git` by default (GIT-4).
    pub git_cache_dir: Option<PathBuf>,
    pub control_socket: Option<PathBuf>,
    #[serde(default)]
    pub instances: BTreeMap<String, Instance>,
    #[serde(default)]
    pub credentials: BTreeMap<String, Credential>,
    #[serde(default)]
    pub syncs: BTreeMap<String, Sync>,
}

/// A forge instance, keyed by its instance id (CLI-6). A key left out takes its default.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Instance {
    pub kind: String,
    pub url: Url,
    /// The origins the instance's credentials are presented to. By default github.com's
    /// three for `https://github.com`, the origin of `url` otherwise (CLI-6).
    #[serde(default)]
    pub origins: Vec<String>,
    /// Whether the instance tolerates repeated full listings: by default not on GitLab.com
    /// and Codeberg, and so everywhere else (ENG-11). See [`Instance::repeated_listings`].
    pub repeated_listings: Option<bool>,
    /// The share of every window never spent, `0.2` by default (ENG-3).
    #[serde(default, deserialize_with = "reserve")]
    pub reserve: Reserve,
    /// Budgets per bucket, over what the forge's headers say (ENG-2, FJ-4). See
    /// [`Instance::bucket`].
    #[serde(default)]
    pub budgets: BTreeMap<String, BucketKeys>,
    /// The backoff of the instance's origins, `30s` doubling to `30m` by default (ENG-13).
    #[serde(default)]
    pub backoff: BackoffKeys,
    /// The namespace neutralisation is proven in, outside every source and destination: none by
    /// default, so no scratch proofs (NEU-19).
    pub scratch_namespace: Option<String>,
    /// A plugin's own settings (PROTO-16): empty by default.
    #[serde(default)]
    pub settings: toml::Table,
}

/// `[instances.<id>.budgets.<bucket>]`: a key left out takes the bucket's default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BucketKeys {
    pub windows: Option<Vec<WindowKeys>>,
    pub serial: Option<bool>,
}

/// One window, `{ limit, period }`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowKeys {
    pub limit: u64,
    #[serde(deserialize_with = "duration")]
    pub period: SignedDuration,
}

/// `[instances.<id>.backoff]`: a key left out takes its default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackoffKeys {
    #[serde(default, deserialize_with = "some_duration")]
    pub initial: Option<SignedDuration>,
    #[serde(default, deserialize_with = "some_duration")]
    pub max: Option<SignedDuration>,
}

fn reserve<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Reserve, D::Error> {
    Reserve::new(f64::deserialize(deserializer)?).map_err(serde::de::Error::custom)
}

fn duration<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<SignedDuration, D::Error> {
    parse_duration(&String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
}

fn some_duration<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<SignedDuration>, D::Error> {
    duration(deserializer).map(Some)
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
    /// The bytes of LFS objects Strait may download from the source namespace in one
    /// billing month, 5 GiB by default: GitHub bills them to the namespace, whose own
    /// developers draw on the same quota (CLI-8, GIT-22).
    #[serde(default = "Sync::default_lfs_allowance", deserialize_with = "size")]
    pub lfs_allowance: u64,
    #[serde(default)]
    pub destinations: BTreeMap<String, Destination>,
}

impl Sync {
    /// Half GitHub Free's monthly LFS bandwidth (ADR 0010).
    pub const DEFAULT_LFS_ALLOWANCE: u64 = 5 << 30;

    fn default_lfs_allowance() -> u64 {
        Sync::DEFAULT_LFS_ALLOWANCE
    }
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
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Destination {
    pub credential: String,
    /// An organization's login, or a GitLab group's path; exactly one of `org` and `user`
    /// is set.
    pub org: Option<String>,
    /// A user's login, for their personal namespace.
    pub user: Option<String>,
    /// The loosest visibility the replicas take, `private` unless set; a Codeberg
    /// destination must set it, to `public` (ENG-60). See [`Destination::ceiling`].
    pub ceiling: Option<Visibility>,
    /// The repositories it selects: by default every repository but forks, and on Codeberg
    /// public repositories only (ENG-58). See [`Destination::selection`].
    pub include: Option<Vec<Rule>>,
    pub exclude: Option<Vec<Rule>>,
    /// Whether a new repository the selection matches is provisioned without being asked
    /// (ENG-58).
    #[serde(default = "on")]
    pub auto_join: bool,
    #[serde(default)]
    pub protections: Protections,
    /// Whether its replicas take LFS objects: off, none is copied, LFS is turned off on the
    /// replica and pointers are pushed as plain files, a degradation. Fixed for a replica
    /// when it is created (CLI-9, GIT-24).
    #[serde(default = "on")]
    pub lfs: bool,
    /// How long a tip a drift correction overwrote stays on a replica: 90 days by default,
    /// `0` to keep none (GIT-16).
    #[serde(default = "KeepTips::overwritten")]
    pub keep_overwritten_tips: KeepTips,
    /// How long a tip a source force push or deletion replaced stays on a replica: none by
    /// default, `true` for 90 days, or a duration (GIT-17).
    #[serde(default)]
    pub keep_rewritten_tips: KeepTips,
    /// A replica's path on the destination, by its repository's full name on the source or
    /// `id:<n>`: it wins over the one Strait would choose (ENG-66). See
    /// [`Destination::path_for`].
    #[serde(default)]
    pub paths: BTreeMap<String, String>,
    /// Whether a replica whose source repository was deleted or transferred out is archived
    /// as it goes `orphaned` (ENG-63).
    #[serde(default)]
    pub archive_orphaned: bool,
}

impl Destination {
    /// The path an override names for a source repository (see [`path_for`]).
    pub fn path_for(&self, id: &str, full_name: &str) -> Option<&str> {
        path_for(&self.paths, id, full_name)
    }
}

/// The path `paths` names for a source repository, by its id or, compared without case as
/// the forges compare names, its full name; an id wins over a name.
pub(crate) fn path_for<'a>(
    paths: &'a BTreeMap<String, String>,
    id: &str,
    full_name: &str,
) -> Option<&'a str> {
    let by_id = paths.get(&format!("id:{id}"));
    let by_name = || {
        paths
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(full_name))
            .map(|(_, path)| path)
    };
    by_id.or_else(by_name).map(String::as_str)
}

/// A switch on unless set off.
fn on() -> bool {
    true
}

/// How long kept tips of one kind stay on a replica; `None` keeps none (GIT-16, GIT-17).
/// Written as a duration (`"90d"`), `0` or `false` for none, or `true` for 90 days.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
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

fn size<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    parse_size(&String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
}

/// A size as the file writes it: a number and a binary unit, `B`, `KiB`, `MiB`, `GiB` or
/// `TiB`, such as `500MiB` or `5GiB`; `0` alone is none (CLI-4).
pub fn parse_size(text: &str) -> Result<u64, String> {
    if text == "0" {
        return Ok(0);
    }
    let invalid = || format!("{text:?} isn't a size such as \"500MiB\" or \"5GiB\"");
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .filter(|at| *at > 0)
        .ok_or_else(invalid)?;
    let (number, unit) = text.split_at(split);
    let number: u64 = number.parse().map_err(|_| invalid())?;
    let shift = match unit {
        "B" => 0,
        "KiB" => 10,
        "MiB" => 20,
        "GiB" => 30,
        "TiB" => 40,
        _ => return Err(invalid()),
    };
    number.checked_mul(1 << shift).ok_or_else(invalid)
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
/// destination (ENG-67, ENG-68, CLI-9). `forking_off` and `branch_protection` are GitLab's:
/// they change nothing on a destination that has neither.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Protections {
    /// The source's URL where the replica shows a link: Forgejo's website field, GitLab's
    /// custom issue tracker.
    pub signposting: bool,
    /// CI, packages, the wiki and pull or merge requests off.
    pub features_off: bool,
    /// Forking off, where the destination has a switch for it (GL-15).
    pub forking_off: bool,
    /// The default branch's protection kept, opened to Strait's own force pushes, where the
    /// destination protects one; switched off, it is left as the destination made it
    /// (GL-15).
    pub branch_protection: bool,
    /// Every synced issue locked, with the fixed signposting reason where the destination
    /// takes one; switched off, a copy is locked only as its source is (ENG-68, FJ-22).
    pub lock_issues: bool,
    /// Whether a replica is created private and widened last: on unless set, but on
    /// Codeberg (GIT-30). See [`Destination::create_private`].
    pub create_private: Option<bool>,
}

impl Default for Protections {
    fn default() -> Self {
        Protections {
            signposting: true,
            features_off: true,
            forking_off: true,
            branch_protection: true,
            lock_issues: true,
            create_private: None,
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
        self.validate_deployment()?;
        for (key, credential) in &self.credentials {
            if !self.instances.contains_key(&credential.instance) {
                return Err(Error::Config(ConfigError::key(
                    format!("credentials.{key}"),
                    ConfigRule::NoInstance(credential.instance.clone()),
                )));
            }
            if credential.token_file.is_some() == credential.token_env.is_some() {
                return Err(Error::Config(ConfigError::key(
                    format!("credentials.{key}"),
                    ConfigRule::OneTokenSource,
                )));
            }
        }
        for (key, instance) in &self.instances {
            instance
                .origins()
                .map_err(|error| origins_error(key, error))?;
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
/// may hold an inline secret. An inline `token`, refused as an unknown field in whichever
/// table it sits, says where the secret goes instead: a credential's reference (CLI-11).
fn parse_error(text: &str, error: &toml::de::Error) -> Error {
    let line = error.span().map(|span| {
        text.as_bytes()[..span.start.min(text.len())]
            .iter()
            .filter(|b| **b == b'\n')
            .count()
            + 1
    });
    let message = if error.message().starts_with("unknown field `token`,") {
        "an inline `token` is refused: a credential names a file holding it with \
         `token_file`, or an environment variable with `token_env`"
            .to_string()
    } else {
        error.message().to_string()
    };
    Error::Config(ConfigError::Parse { line, message })
}

/// An instance's `origins` that don't parse, by the key that names them.
pub(crate) fn origins_error(instance: &str, error: String) -> Error {
    Error::Config(ConfigError::key(
        format!("instances.{instance}.origins"),
        ConfigRule::Origins(error),
    ))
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

impl Instance {
    /// Whether the instance tolerates repeated full listings: as configured, otherwise not
    /// on GitLab.com and Codeberg, and so on every other host (CLI-6, CLI-10).
    pub fn repeated_listings(&self) -> bool {
        self.repeated_listings
            .unwrap_or_else(|| !matches!(self.url.host_str(), Some("gitlab.com" | "codeberg.org")))
    }

    /// How a bucket is budgeted beyond the forge's headers: as configured, otherwise its
    /// default. Forgejo sends no headers: its `api` gets 5,000 requests an hour, serial, and
    /// its `git` no limit until one is set (FJ-4). GitHub's `git` sends none either: it gets
    /// GitHub's recommended 15 Git reads a second, so that it holds even with Git commands
    /// in parallel (GIT-7). GitLab.com's `api` and `uploads` get the limits its Free plan
    /// has, only some of which its headers say (GL-5). Every other bucket's limits come from
    /// the forge's headers (ENG-2).
    pub fn bucket(&self, name: &str) -> BucketLimits {
        let gitlab_com = self.kind == GITLAB && self.url.host_str() == Some("gitlab.com");
        let default = match (self.kind.as_str(), name) {
            (GITLAB, "api") if gitlab_com => BucketLimits {
                windows: vec![
                    Window {
                        limit: 100,
                        period: SignedDuration::from_mins(1),
                    },
                    Window {
                        limit: 5_000,
                        period: SignedDuration::from_hours(1),
                    },
                ],
                serial: false,
            },
            (GITLAB, "uploads") if gitlab_com => BucketLimits {
                windows: vec![Window {
                    limit: 300,
                    period: SignedDuration::from_mins(1),
                }],
                serial: false,
            },
            (FORGEJO, "api") => BucketLimits {
                windows: vec![Window {
                    limit: 5_000,
                    period: SignedDuration::from_hours(1),
                }],
                serial: true,
            },
            (GITHUB, "git") => BucketLimits {
                windows: vec![Window {
                    limit: 15,
                    period: SignedDuration::from_secs(1),
                }],
                serial: false,
            },
            _ => BucketLimits::default(),
        };
        let Some(keys) = self.budgets.get(name) else {
            return default;
        };
        BucketLimits {
            windows: match &keys.windows {
                Some(windows) => windows
                    .iter()
                    .map(|window| Window {
                        limit: window.limit,
                        period: window.period,
                    })
                    .collect(),
                None => default.windows,
            },
            serial: keys.serial.unwrap_or(default.serial),
        }
    }

    /// The budgets of the instance's buckets, named by its connector's manifest, and its
    /// reserve.
    pub(crate) fn budgets(&self, buckets: &[String]) -> InstanceBudgets {
        InstanceBudgets {
            reserve: self.reserve,
            buckets: buckets
                .iter()
                .map(|bucket| (bucket.clone(), self.bucket(bucket)))
                .collect(),
        }
    }

    /// The backoff of the instance's origins (ENG-13).
    pub fn backoff(&self) -> Schedule {
        let default = Schedule::default();
        Schedule {
            initial: self.backoff.initial.unwrap_or(default.initial),
            max: self.backoff.max.unwrap_or(default.max),
        }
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
