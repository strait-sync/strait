// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Scheduled work: the slots that fall due at their cadence (ENG-10). Each slot's next-due
//! time per scope is kept in the sync state, so that `run --once` from cron honours the
//! cadences too (ST-18).
//!
//! A slot that falls due is bounded work: it must be done before the next one is due, and the
//! reconciliation pass sooner, for its bound to hold. The daily `ls-remote` of each repository keeps its own time in the repository's record of
//! its refs, when they were last checked (GIT-6).

use std::fmt;

use jiff::{SignedDuration, Timestamp};
use strait_sdk::model::ObjectKind;

use crate::config::Config;

/// Within how long a deletion is found, whether or not a sweep shows it (ADR 0008).
pub(crate) const DELETION_BOUND: SignedDuration = SignedDuration::from_hours(24);

/// The reconciliation pass's cadence. An issue deleted right after one pass is found by the
/// next, so passes are less than the deletion bound apart, by the time one that fell due has
/// to run (ENG-10).
pub(crate) const RECONCILIATION_INTERVAL: SignedDuration = SignedDuration::from_hours(23);

/// How soon the deletions of a source's issues are found, whatever its sweeps miss (ADR 0008).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeletionBound {
    /// Within this long: the reconciliation pass runs.
    Within(SignedDuration),
    /// Those the fast paths miss never are: the instance tolerates no repeated full listing,
    /// and its connector can't list keys only, so the reconciliation pass doesn't run
    /// (ENG-11).
    NotDetected,
}

impl fmt::Display for DeletionBound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DeletionBound::Within(bound) => write!(f, "{bound:#}"),
            DeletionBound::NotDetected => f.write_str("not detected"),
        }
    }
}

/// How often each repository's refs are listed with `ls-remote`, whether or not its
/// `pushedAt` moved (ENG-10, GIT-6).
pub(crate) const LS_REMOTE_INTERVAL: SignedDuration = SignedDuration::from_hours(24);

/// A cadence and the scope it runs over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Slot {
    /// The relation probe, per sync and its source namespace, which the sweep carries out when
    /// told it is due.
    RelationProbe,
    /// Collection listings past their first 100 items, per sync and its source namespace,
    /// which the sweep carries out alike.
    CollectionListing,
    /// Actor checks, per source instance, at a quarter of the attribution bound.
    ActorCheck,
    /// The reconciliation pass per (repository, kind), spread across the day.
    Reconciliation(ObjectKind),
}

impl Slot {
    /// The slot's name in the sync state.
    pub(crate) fn name(self) -> String {
        match self {
            Slot::RelationProbe => "relation_probe".into(),
            Slot::CollectionListing => "collection_listing".into(),
            Slot::ActorCheck => "actor_check".into(),
            Slot::Reconciliation(kind) => format!("reconciliation.{}", kind.as_str()),
        }
    }

    pub(crate) fn interval(self, config: &Config) -> SignedDuration {
        match self {
            Slot::RelationProbe => config.relation_probe_interval(),
            Slot::CollectionListing => config.collection_listing_interval(),
            Slot::ActorCheck => config.actor_check_interval(),
            Slot::Reconciliation(_) => RECONCILIATION_INTERVAL,
        }
    }

    /// When the work that fell due at `due` is to be done by (ENG-8): before it falls due
    /// again, and the reconciliation pass while the deletion bound still holds.
    pub(crate) fn deadline(self, due: Timestamp, interval: SignedDuration) -> Timestamp {
        match self {
            Slot::Reconciliation(_) => due + (DELETION_BOUND - interval),
            _ => due + interval,
        }
    }

    /// What the next-due time of a sync's work over `scope` is kept under. Each sync runs a
    /// reconciliation pass of its own, as the relations it shows are those it read (ENG-58),
    /// and a probe and a listing of its own, as what they find moves its own cursor alone
    /// (ENG-19); what an Actor check finds is every sync's.
    pub(crate) fn kept_under(self, sync: &str, scope: &str) -> String {
        match self {
            Slot::RelationProbe | Slot::CollectionListing | Slot::Reconciliation(_) => {
                format!("{sync}/{scope}")
            }
            Slot::ActorCheck => scope.to_string(),
        }
    }

    /// When a scope's slot first falls due: at once, or, for the reconciliation pass, at an
    /// offset within its interval that the scope hashes to, so that passes spread across
    /// the day rather than run in one burst (ENG-10).
    pub(crate) fn first_due(
        self,
        instance: &str,
        scope: &str,
        now: Timestamp,
        interval: SignedDuration,
    ) -> Timestamp {
        match self {
            Slot::Reconciliation(_) => {
                let seconds = interval.as_secs().max(1) as u64;
                let key = format!("{instance}\n{scope}\n{}", self.name());
                let offset = fnv1a(key.as_bytes()) % seconds;
                now + SignedDuration::from_secs(offset as i64)
            }
            _ => now,
        }
    }
}

/// When a slot that was due at `due` and ran at `now` is next due: one interval on, so that
/// the cadence doesn't drift with the cycle; or one interval from now when that has passed
/// already, so that a slot missed for a while runs once, not once per interval missed.
pub(crate) fn next_due(due: Timestamp, now: Timestamp, interval: SignedDuration) -> Timestamp {
    let next = due + interval;
    if next > now { next } else { now + interval }
}

/// A hash that stays the same across builds, unlike the standard library's.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(minutes: i64) -> Timestamp {
        Timestamp::from_second(1_780_000_000 + minutes * 60).unwrap()
    }

    #[test]
    fn a_deletion_bound_is_stated_as_its_time_or_as_not_detected() {
        let within = DeletionBound::Within(DELETION_BOUND);
        assert_eq!(within.to_string(), "24h");
        assert_eq!(DeletionBound::NotDetected.to_string(), "not detected");
    }

    #[test]
    fn every_cadence_takes_its_interval_from_the_configuration() {
        let config = Config::parse("").unwrap();
        let hours = SignedDuration::from_hours;
        assert_eq!(Slot::RelationProbe.interval(&config), hours(1));
        assert_eq!(Slot::CollectionListing.interval(&config), hours(1));
        assert_eq!(
            Slot::ActorCheck.interval(&config),
            SignedDuration::from_mins(15)
        );
        assert_eq!(
            Slot::Reconciliation(ObjectKind::Issue).interval(&config),
            hours(23)
        );
        let config = Config::parse(
            r#"
            attribution_bound = "2h"
            relation_probe_interval = "3h"
            collection_listing_interval = "6h"
            "#,
        )
        .unwrap();
        assert_eq!(
            Slot::ActorCheck.interval(&config),
            SignedDuration::from_mins(30)
        );
        assert_eq!(Slot::RelationProbe.interval(&config), hours(3));
        assert_eq!(Slot::CollectionListing.interval(&config), hours(6));
    }

    /// ENG-10: a pass done by its deadline finds what was deleted right after the one before
    /// within the 24 hours.
    #[test]
    fn a_reconciliation_pass_is_to_be_done_a_day_after_the_one_before_fell_due() {
        let config = Config::parse("").unwrap();
        let deadline = |slot: Slot| slot.deadline(at(0), slot.interval(&config));
        let pass = Slot::Reconciliation(ObjectKind::Issue);
        let next = next_due(at(0), at(0), pass.interval(&config));
        assert_eq!(pass.deadline(next, pass.interval(&config)), at(24 * 60));
        assert_eq!(deadline(Slot::ActorCheck), at(15));
    }

    #[test]
    fn a_slot_is_next_due_one_interval_on_or_from_now_when_that_passed() {
        let hour = SignedDuration::from_hours(1);
        // Ran two minutes late: the cadence keeps its time.
        assert_eq!(next_due(at(60), at(62), hour), at(120));
        // Missed for three hours: due once, an hour from now.
        assert_eq!(next_due(at(60), at(240), hour), at(300));
    }

    #[test]
    fn reconciliation_passes_spread_across_the_day_and_keep_their_place() {
        let day = RECONCILIATION_INTERVAL;
        let slot = Slot::Reconciliation(ObjectKind::Issue);
        let firsts: Vec<_> = (0..50)
            .map(|repository| slot.first_due("github", &repository.to_string(), at(0), day))
            .collect();
        assert!(firsts.iter().all(|due| *due >= at(0) && *due < at(24 * 60)));
        let hours: std::collections::BTreeSet<_> = firsts
            .iter()
            .map(|due| due.duration_since(at(0)).as_hours())
            .collect();
        assert!(hours.len() > 12, "the passes bunch up: {hours:?}");
        // The same scope falls due at the same offset in every process.
        assert_eq!(slot.first_due("github", "7", at(0), day), firsts[7]);
        // The other cadences fall due at once.
        assert_eq!(
            Slot::RelationProbe.first_due("github", "acme", at(0), day),
            at(0)
        );
    }
}
