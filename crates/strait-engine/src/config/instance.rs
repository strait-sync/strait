// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `[instances.<id>]`: the forges Strait talks to, with the origins their credentials are
//! presented to, the budgets their requests are held to and their backoff (CLI-6).

use std::collections::BTreeMap;

use jiff::SignedDuration;
use schemars::JsonSchema;
use serde::Deserialize;
use strait_sdk::request::url_with_segments;
use url::Url;

use super::schema::{AnyTable, BaseUrl, Duration, Share};
use super::written::{duration, some_duration};
use crate::pacing::backoff::Schedule;
use crate::pacing::budget::{BucketLimits, InstanceBudgets, Reserve, Window};
use crate::{ConfigError, ConfigRule, Error};

/// The `kind` of a GitLab instance, whose personal namespaces wait for a test (SCOPE-25).
pub(super) const GITLAB: &str = "gitlab";
/// The `kind` of a Forgejo instance, which sends no rate-limit headers (FJ-4).
const FORGEJO: &str = "forgejo";
/// The `kind` of a GitHub instance, which recommends at most 15 Git reads a second (GIT-7).
const GITHUB: &str = "github";

/// A forge instance, keyed by its instance id (CLI-6). A key left out takes its default.
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Instance {
    /// The forge it runs: `github`, `forgejo` or `gitlab`.
    #[schemars(extend("examples" = [GITHUB, FORGEJO, GITLAB]))]
    pub kind: String,
    /// Its root URL, such as `https://github.com`.
    #[schemars(with = "BaseUrl")]
    pub url: Url,
    /// The origins the instance's credentials are presented to. By default github.com's
    /// three for `https://github.com`, the origin of `url` otherwise (CLI-6).
    #[serde(default)]
    pub origins: Vec<String>,
    /// Whether the instance tolerates repeated full listings: by default not on GitLab.com
    /// and Codeberg, and so everywhere else (ENG-11).
    // See `Instance::repeated_listings`.
    pub repeated_listings: Option<bool>,
    /// The share of every rate-limit window Strait never spends (ENG-3).
    #[serde(default, deserialize_with = "reserve")]
    #[schemars(with = "Share", extend("default" = 0.2))]
    pub reserve: Reserve,
    /// Budgets per bucket, over what the forge's headers say (ENG-2, FJ-4).
    // See `Instance::bucket`.
    #[serde(default)]
    pub budgets: BTreeMap<String, BucketKeys>,
    /// How long Strait waits before it goes back to a forge that failed (ENG-13).
    #[serde(default)]
    pub backoff: BackoffKeys,
    /// The namespace neutralisation is proven in, outside every source and destination: none by
    /// default, so no scratch proofs (NEU-19).
    pub scratch_namespace: Option<String>,
    /// A plugin's own settings (PROTO-16): empty by default.
    #[serde(default)]
    #[schemars(with = "AnyTable")]
    pub settings: toml::Table,
}

/// A bucket's budget: a key left out takes the bucket's default.
// `[instances.<id>.budgets.<bucket>]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BucketKeys {
    /// The windows the bucket's requests are held to, each a limit over a period.
    pub windows: Option<Vec<WindowKeys>>,
    /// Whether the bucket's requests go one at a time.
    pub serial: Option<bool>,
}

/// One window, `{ limit, period }`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WindowKeys {
    /// The most requests in any `period`.
    #[schemars(range(min = 1))]
    pub limit: u64,
    /// The window's length.
    #[serde(deserialize_with = "duration")]
    #[schemars(with = "Duration")]
    pub period: SignedDuration,
}

/// An instance's backoff: a key left out takes its default.
// `[instances.<id>.backoff]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BackoffKeys {
    /// The first wait, which doubles on each failure.
    #[serde(default, deserialize_with = "some_duration")]
    #[schemars(with = "Duration", extend("default" = "30s"))]
    pub initial: Option<SignedDuration>,
    /// The longest wait.
    #[serde(default, deserialize_with = "some_duration")]
    #[schemars(with = "Duration", extend("default" = "30m"))]
    pub max: Option<SignedDuration>,
}

fn reserve<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Reserve, D::Error> {
    Reserve::new(f64::deserialize(deserializer)?).map_err(serde::de::Error::custom)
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

    /// The root of the instance's API, the only place a GitHub App's JWT is sent under
    /// (PROTO-23): the configuration says where it is, never a connector (ADR 0011).
    /// github.com's has an origin of its own; on any other GitHub it shares the host (GH-7),
    /// and elsewhere it is `url`'s root.
    pub(crate) fn api_root(&self) -> Url {
        match self.kind.as_str() {
            GITHUB if self.url.host_str() == Some("github.com") => {
                Url::parse("https://api.github.com/").expect("a valid URL")
            }
            GITHUB => url_with_segments(&self.url, ["api", "v3", ""]),
            _ => url_with_segments(&self.url, [""]),
        }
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
