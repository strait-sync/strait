// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The deployment keys at the top level of the file (CLI-5): the cycle and the cadences the
//! scheduler runs on (ENG-9, ENG-10), and the keys later work acts on, parsed now so that a
//! file setting them loads. A key left out takes its default.

use std::path::PathBuf;

use jiff::SignedDuration;
use schemars::JsonSchema;
use serde::Deserialize;

use super::Config;
use crate::{ConfigError, ConfigRule, Error};

/// How the process log is written (ADR 0016).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    #[default]
    Text,
    Json,
}

const fn hours(hours: i64) -> SignedDuration {
    SignedDuration::from_hours(hours)
}

impl Config {
    /// The polling cycle's default, and its floor (ENG-9).
    pub const CYCLE: SignedDuration = SignedDuration::from_mins(5);
    pub const MIN_CYCLE: SignedDuration = SignedDuration::from_mins(1);
    /// How long a rename or ghosting of an Actor may stay unrendered (ENG-10).
    pub const ATTRIBUTION_BOUND: SignedDuration = hours(1);
    /// The relation probe's default, unless the cycle is longer (ENG-10).
    pub const RELATION_PROBE_INTERVAL: SignedDuration = hours(1);
    /// The collection-listing cadence's default (ENG-10).
    pub const COLLECTION_LISTING_INTERVAL: SignedDuration = hours(1);
    pub const REJECTED_RETRY_INTERVAL: SignedDuration = hours(24);
    pub const ESCALATE_AFTER: SignedDuration = hours(24);
    pub const EXPIRY_WARNING: SignedDuration = hours(30 * 24);
    pub const LOG_RETENTION: SignedDuration = hours(90 * 24);
    pub const LOG_CONTENT_RETENTION: SignedDuration = hours(30 * 24);
    /// The longest duration a deployment key takes, which keeps every time Strait counts
    /// from it within range.
    pub const MAX_DURATION: SignedDuration = hours(3650 * 24);

    /// How often the sources are swept: a cycle never stretches (ENG-9).
    pub fn cycle(&self) -> SignedDuration {
        self.cycle.unwrap_or(Config::CYCLE)
    }

    pub fn attribution_bound(&self) -> SignedDuration {
        self.attribution_bound.unwrap_or(Config::ATTRIBUTION_BOUND)
    }

    /// How often Actor checks run: at a quarter of the attribution bound, so that a rename
    /// is rendered within it (ENG-10, ADR 0008).
    pub fn actor_check_interval(&self) -> SignedDuration {
        self.attribution_bound() / 4
    }

    /// How often relations are probed: `1h`, or the cycle when it is longer, since a probe
    /// never runs more often than the sweep (ENG-10).
    pub fn relation_probe_interval(&self) -> SignedDuration {
        self.relation_probe_interval
            .unwrap_or_else(|| Config::RELATION_PROBE_INTERVAL.max(self.cycle()))
    }

    /// How often collections are listed past their first 100 items: labels and releases
    /// beyond them are read only then (ENG-10, GH-15).
    pub fn collection_listing_interval(&self) -> SignedDuration {
        self.collection_listing
            .unwrap_or(Config::COLLECTION_LISTING_INTERVAL)
    }

    pub fn rejected_retry_interval(&self) -> SignedDuration {
        self.rejected_retry_interval
            .unwrap_or(Config::REJECTED_RETRY_INTERVAL)
    }

    /// How long after its last completed sweep a sync is stale: three cycles by default.
    pub fn stale_after(&self) -> SignedDuration {
        self.stale_after.unwrap_or_else(|| self.cycle() * 3)
    }

    pub fn escalate_after(&self) -> SignedDuration {
        self.escalate_after.unwrap_or(Config::ESCALATE_AFTER)
    }

    pub fn expiry_warning(&self) -> SignedDuration {
        self.expiry_warning.unwrap_or(Config::EXPIRY_WARNING)
    }

    pub fn log_retention(&self) -> SignedDuration {
        self.log_retention.unwrap_or(Config::LOG_RETENTION)
    }

    pub fn log_content_retention(&self) -> SignedDuration {
        self.log_content_retention
            .unwrap_or(Config::LOG_CONTENT_RETENTION)
    }

    /// Where the daemon listens, `<data dir>/control.sock` by default.
    pub fn control_socket(&self, data_dir: &std::path::Path) -> PathBuf {
        self.control_socket
            .clone()
            .unwrap_or_else(|| data_dir.join("control.sock"))
    }

    /// Every duration is longer than 0 and at most [`Config::MAX_DURATION`]; the cycle is
    /// never below a minute, and a relation probe set below the cycle would run more often
    /// than the sweep it follows (ENG-9, ENG-10).
    pub(super) fn validate_deployment(&self) -> Result<(), Error> {
        let durations = [
            ("cycle", self.cycle),
            ("attribution_bound", self.attribution_bound),
            ("relation_probe_interval", self.relation_probe_interval),
            ("collection_listing_interval", self.collection_listing),
            ("rejected_retry_interval", self.rejected_retry_interval),
            ("stale_after", self.stale_after),
            ("escalate_after", self.escalate_after),
            ("expiry_warning", self.expiry_warning),
            ("log_retention", self.log_retention),
            ("log_content_retention", self.log_content_retention),
        ];
        for (key, duration) in durations {
            let rule = match duration {
                Some(duration) if duration > Config::MAX_DURATION => ConfigRule::TooLong,
                Some(duration) if duration <= SignedDuration::ZERO && key != "cycle" => {
                    ConfigRule::Positive
                }
                _ => continue,
            };
            return Err(Error::Config(ConfigError::key(key, rule)));
        }
        if self.cycle() < Config::MIN_CYCLE {
            return Err(Error::Config(ConfigError::key("cycle", ConfigRule::Cycle)));
        }
        if self.relation_probe_interval() < self.cycle() {
            return Err(Error::Config(ConfigError::key(
                "relation_probe_interval",
                ConfigRule::BelowCycle,
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn parse(keys: &str) -> Result<Config, Error> {
        Config::parse(keys)
    }

    fn refused(keys: &str) -> String {
        parse(keys).unwrap_err().to_string()
    }

    #[test]
    fn every_deployment_key_left_out_takes_its_default() {
        let config = parse("").unwrap();
        let minutes = SignedDuration::from_mins;
        assert_eq!(config.cycle(), minutes(5));
        assert_eq!(config.attribution_bound(), hours(1));
        assert_eq!(config.actor_check_interval(), minutes(15));
        assert_eq!(config.relation_probe_interval(), hours(1));
        assert_eq!(config.collection_listing_interval(), hours(1));
        assert_eq!(config.rejected_retry_interval(), hours(24));
        assert_eq!(config.stale_after(), minutes(15));
        assert_eq!(config.escalate_after(), hours(24));
        assert_eq!(config.expiry_warning(), hours(30 * 24));
        assert_eq!(config.log_retention(), hours(90 * 24));
        assert_eq!(config.log_content_retention(), hours(30 * 24));
        assert_eq!(config.log_format, LogFormat::Text);
        assert_eq!(
            config.control_socket(Path::new("/var/lib/strait")),
            Path::new("/var/lib/strait/control.sock")
        );
    }

    #[test]
    fn a_deployment_key_set_takes_effect() {
        let config = parse(
            r#"
            cycle = "10m"
            attribution_bound = "2h"
            relation_probe_interval = "30m"
            collection_listing_interval = "6h"
            rejected_retry_interval = "12h"
            stale_after = "1h"
            escalate_after = "2d"
            expiry_warning = "7d"
            log_retention = "30d"
            log_content_retention = "1d"
            log_format = "json"
            control_socket = "/run/strait.sock"
            "#,
        )
        .unwrap();
        let minutes = SignedDuration::from_mins;
        assert_eq!(config.cycle(), minutes(10));
        assert_eq!(config.actor_check_interval(), minutes(30));
        assert_eq!(config.relation_probe_interval(), minutes(30));
        assert_eq!(config.collection_listing_interval(), hours(6));
        assert_eq!(config.rejected_retry_interval(), hours(12));
        assert_eq!(config.stale_after(), hours(1));
        assert_eq!(config.escalate_after(), hours(48));
        assert_eq!(config.expiry_warning(), hours(7 * 24));
        assert_eq!(config.log_retention(), hours(30 * 24));
        assert_eq!(config.log_content_retention(), hours(24));
        assert_eq!(config.log_format, LogFormat::Json);
        assert_eq!(
            config.control_socket(Path::new("/var/lib/strait")),
            Path::new("/run/strait.sock")
        );
    }

    #[test]
    fn a_cycle_below_a_minute_is_refused() {
        assert_eq!(
            refused(r#"cycle = "30s""#),
            "configuration: cycle: a cycle is never shorter than 1m"
        );
        assert_eq!(parse(r#"cycle = "1m""#).unwrap().cycle(), Config::MIN_CYCLE);
    }

    #[test]
    fn the_stale_bound_follows_the_cycle() {
        let config = parse(r#"cycle = "10m""#).unwrap();
        assert_eq!(config.stale_after(), SignedDuration::from_mins(30));
    }

    #[test]
    fn a_relation_probe_runs_no_more_often_than_the_cycle() {
        assert_eq!(
            refused(
                r#"
                cycle = "10m"
                relation_probe_interval = "5m"
                "#
            ),
            "configuration: relation_probe_interval: an interval is never shorter than the cycle"
        );
        // Left out, it rises to a cycle longer than its default.
        let config = parse(r#"cycle = "2h""#).unwrap();
        assert_eq!(config.relation_probe_interval(), hours(2));
    }

    #[test]
    fn an_attribution_bound_of_nothing_is_refused() {
        assert_eq!(
            refused(r#"attribution_bound = "0""#),
            "configuration: attribution_bound: a duration longer than 0"
        );
        assert_eq!(
            refused(r#"collection_listing_interval = "0""#),
            "configuration: collection_listing_interval: a duration longer than 0"
        );
    }

    #[test]
    fn a_duration_past_ten_years_is_refused() {
        assert_eq!(
            refused(r#"cycle = "9223372036854775807s""#),
            "configuration: cycle: a duration of at most 3650d"
        );
        assert_eq!(
            refused(r#"relation_probe_interval = "3651d""#),
            "configuration: relation_probe_interval: a duration of at most 3650d"
        );
        let config = parse(r#"log_retention = "3650d""#).unwrap();
        assert_eq!(config.log_retention(), Config::MAX_DURATION);
    }

    #[test]
    fn an_unknown_log_format_is_refused() {
        assert!(refused(r#"log_format = "xml""#).contains("unknown variant `xml`"));
    }
}
