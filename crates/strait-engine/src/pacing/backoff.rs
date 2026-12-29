// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The backoff of each instance origin (ENG-13, ADR 0015).
//!
//! A transient outcome, `unavailable` or `rate_limited`, backs off the origin it came from,
//! sources included: two destinations on one forge fail together, and so do a source and a
//! destination on one instance. The wait is the response's `Retry-After` when it has one,
//! otherwise exponential from 30 seconds to a 30-minute cap with full jitter, and never
//! less than 60 seconds for `rate_limited`, GitHub's guidance, so that a rate limit is
//! never retried blindly (ENG-5). A success resets it. The start of the current run of
//! failures outlives a restart, in the sync state; the current delay stays in memory.
//!
//! A write an origin answers a `500`, and that a read tells failed alone, backs nothing off:
//! its object is at fault. Several different ones in a row, with no write that went through
//! between them, are the origin's failure all the same: its reads answer, and it takes no
//! write, as with a full disk (ENG-13).

use std::collections::{BTreeMap, BTreeSet};
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use jiff::{SignedDuration, Timestamp};

/// An instance's backoff schedule: `[instances.<id>.backoff]`, `initial` and `max` (CLI-6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Schedule {
    pub initial: SignedDuration,
    pub max: SignedDuration,
}

impl Default for Schedule {
    fn default() -> Self {
        Schedule {
            initial: SignedDuration::from_secs(30),
            max: SignedDuration::from_mins(30),
        }
    }
}

impl Schedule {
    /// The longest wait after `failures` consecutive failures: `initial`, doubling with
    /// each, never past `max`.
    pub fn ceiling(&self, failures: u32) -> SignedDuration {
        let mut ceiling = self.initial;
        for _ in 1..failures {
            if ceiling >= self.max {
                break;
            }
            ceiling = ceiling.saturating_mul(2);
        }
        ceiling.min(self.max)
    }
}

/// The least a `rate_limited` without `Retry-After` waits (ENG-13, ENG-5).
pub const RATE_LIMITED_FLOOR: SignedDuration = SignedDuration::from_secs(60);

/// How many different writes in a row may get a `500` from an origin and still be at fault
/// alone: one more, and it is the origin that fails (ENG-13).
pub(crate) const MAX_FAILED_WRITES: usize = 4;

/// The transient outcome an origin answered (ENG-77).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    /// A `5xx`, a timeout, a network error, or a response the connector couldn't read.
    Unavailable,
    /// A `429`, or a limit the connector read, such as GitHub's secondary limit.
    RateLimited,
}

/// What a wait is drawn from, given its ceiling: a uniform draw in `[0, ceiling]`, full
/// jitter, in a deployment.
pub type Jitter = Arc<dyn Fn(SignedDuration) -> SignedDuration + Send + Sync>;

/// Full jitter: a uniform draw in `[0, ceiling]`.
pub fn full_jitter() -> Jitter {
    let draws = AtomicU64::new(0);
    let state = std::hash::RandomState::new();
    Arc::new(move |ceiling: SignedDuration| {
        let draw = state.hash_one(draws.fetch_add(1, Ordering::Relaxed));
        let nanos = u128::try_from(ceiling.as_nanos()).unwrap_or(0);
        let picked = (nanos * u128::from(draw)) >> 64;
        SignedDuration::from_nanos(i128::try_from(picked).unwrap_or(0) as i64)
    })
}

/// One origin's current run of failures.
#[derive(Debug, Clone)]
struct Failing {
    /// Consecutive failures in this process; `0` for a run restored from the state.
    failures: u32,
    /// When the run started, kept across restarts.
    since: Timestamp,
    /// Nothing is sent to the origin before this.
    until: Option<Timestamp>,
}

/// The writes an origin answered a `500`.
#[derive(Debug, Clone, Default)]
pub(crate) struct FailedWrites {
    /// How many times, for as long as this process runs.
    times: u64,
    /// The different ones since the last write it took.
    in_a_row: BTreeSet<u64>,
}

impl FailedWrites {
    /// Whether there was one more since `before`.
    pub(crate) fn more_than(&self, before: &FailedWrites) -> bool {
        self.times > before.times
    }
}

/// Every instance origin's backoff. Origins are keyed by their ASCII serialization.
pub(crate) struct Backoff {
    origins: Mutex<BTreeMap<String, Failing>>,
    /// The instance whose requests each failing origin answered.
    instances: Mutex<BTreeMap<String, String>>,
    failed_writes: Mutex<BTreeMap<String, FailedWrites>>,
    jitter: Jitter,
}

impl Backoff {
    pub(crate) fn new(jitter: Jitter) -> Self {
        Backoff {
            origins: Mutex::default(),
            instances: Mutex::default(),
            failed_writes: Mutex::default(),
            jitter,
        }
    }

    /// Records that `origin` answers `instance`'s requests.
    pub(crate) fn attribute(&self, origin: &str, instance: &str) {
        self.instances
            .lock()
            .unwrap()
            .insert(origin.to_string(), instance.to_string());
    }

    /// Until when an instance's requests wait for the backoff of an origin they go to.
    pub(crate) fn until_of_instance(&self, instance: &str) -> Option<Timestamp> {
        let instances = self.instances.lock().unwrap();
        let origins = self.origins.lock().unwrap();
        origins
            .iter()
            .filter(|(origin, _)| instances.get(*origin).is_some_and(|of| of == instance))
            .filter_map(|(_, failing)| failing.until)
            .max()
    }

    /// When the origin may be sent to again, if it is backing off.
    pub(crate) fn until(&self, origin: &str) -> Option<Timestamp> {
        self.origins.lock().unwrap().get(origin)?.until
    }

    /// Whether the origin is in a run of failures, one a restart took up included: nothing
    /// has succeeded there since the last.
    pub(crate) fn failing(&self, origin: &str) -> bool {
        self.origins.lock().unwrap().contains_key(origin)
    }

    /// Records a transient failure at `now`, and returns when the origin may be sent to
    /// again: after `retry_after` when the response named it, otherwise after a draw under
    /// the schedule's ceiling for this many consecutive failures, and for a rate limit
    /// never sooner than [`RATE_LIMITED_FLOOR`].
    pub(crate) fn fail(
        &self,
        origin: &str,
        schedule: &Schedule,
        now: Timestamp,
        failure: Failure,
        retry_after: Option<SignedDuration>,
    ) -> Timestamp {
        let mut origins = self.origins.lock().unwrap();
        let failing = origins.entry(origin.to_string()).or_insert(Failing {
            failures: 0,
            since: now,
            until: None,
        });
        failing.failures = failing.failures.saturating_add(1);
        let wait = retry_after
            .unwrap_or_else(|| {
                let draw = (self.jitter)(schedule.ceiling(failing.failures));
                match failure {
                    Failure::Unavailable => draw,
                    Failure::RateLimited => draw.max(RATE_LIMITED_FLOOR),
                }
            })
            .max(SignedDuration::ZERO);
        let until = now.saturating_add(wait).expect("a wait stays in range");
        // A wait already in force is never shortened.
        let until = failing.until.map_or(until, |earlier| earlier.max(until));
        failing.until = Some(until);
        until
    }

    /// A success: the origin's run of failures ends, and its backoff resets.
    pub(crate) fn succeed(&self, origin: &str) {
        self.origins.lock().unwrap().remove(origin);
    }

    /// Records a `500` that `origin` answered to `write`, a digest of it, and says whether the
    /// write alone may be at fault: not once more than [`MAX_FAILED_WRITES`] different ones got it
    /// with none taken between them.
    pub(crate) fn write_failed(&self, origin: &str, write: u64) -> bool {
        let mut origins = self.failed_writes.lock().unwrap();
        let failed = origins.entry(origin.to_string()).or_default();
        failed.times += 1;
        if failed.in_a_row.len() <= MAX_FAILED_WRITES {
            failed.in_a_row.insert(write);
        }
        failed.in_a_row.len() <= MAX_FAILED_WRITES
    }

    /// `origin` took a write: those that failed before it failed alone.
    pub(crate) fn took_write(&self, origin: &str) {
        if let Some(failed) = self.failed_writes.lock().unwrap().get_mut(origin) {
            failed.in_a_row.clear();
        }
    }

    /// The writes `origin` answered a `500`, as they stand now.
    pub(crate) fn failed_writes(&self, origin: &str) -> FailedWrites {
        let origins = self.failed_writes.lock().unwrap();
        origins.get(origin).cloned().unwrap_or_default()
    }

    /// Counts the writes that failed on `origin` since `before` for nothing: what they failed for
    /// is known, and isn't the origin's failure.
    pub(crate) fn excuse(&self, origin: &str, before: FailedWrites) {
        if let Some(failed) = self.failed_writes.lock().unwrap().get_mut(origin) {
            failed.in_a_row = before.in_a_row;
        }
    }

    /// When each origin's current run of failures started.
    pub(crate) fn starts(&self) -> BTreeMap<String, Timestamp> {
        self.origins
            .lock()
            .unwrap()
            .iter()
            .map(|(origin, failing)| (origin.clone(), failing.since))
            .collect()
    }

    /// Takes up the runs of failures a previous process recorded, keeping their starts. An
    /// origin already failing in this process keeps its own run.
    pub(crate) fn restore(&self, starts: BTreeMap<String, Timestamp>) {
        let mut origins = self.origins.lock().unwrap();
        for (origin, since) in starts {
            origins.entry(origin).or_insert(Failing {
                failures: 0,
                since,
                until: None,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "https://forge.example";

    fn at(second: i64) -> Timestamp {
        Timestamp::from_second(second).unwrap()
    }

    /// The whole ceiling, every time: the schedule as it stands, without its jitter.
    fn no_jitter() -> Jitter {
        Arc::new(|ceiling| ceiling)
    }

    #[test]
    fn the_ceiling_doubles_from_30_seconds_to_a_30_minute_cap() {
        let schedule = Schedule::default();
        let ceilings: Vec<_> = (1..=9)
            .map(|failures| schedule.ceiling(failures).as_secs())
            .collect();
        assert_eq!(ceilings, [30, 60, 120, 240, 480, 960, 1_800, 1_800, 1_800]);
        assert_eq!(schedule.ceiling(u32::MAX).as_secs(), 1_800);
    }

    #[test]
    fn consecutive_failures_wait_the_ceiling_and_a_success_resets_it() {
        let backoff = Backoff::new(no_jitter());
        let schedule = Schedule::default();
        let mut now = at(1_000);
        let mut waits = Vec::new();
        for _ in 0..8 {
            let until = backoff.fail(ORIGIN, &schedule, now, Failure::Unavailable, None);
            waits.push(until.duration_since(now).as_secs());
            assert_eq!(backoff.until(ORIGIN), Some(until));
            now = until;
        }
        assert_eq!(waits, [30, 60, 120, 240, 480, 960, 1_800, 1_800]);
        assert_eq!(
            backoff.starts()[ORIGIN],
            at(1_000),
            "the run's start is kept"
        );

        backoff.succeed(ORIGIN);
        assert_eq!(backoff.until(ORIGIN), None);
        assert!(backoff.starts().is_empty());
        let until = backoff.fail(ORIGIN, &schedule, now, Failure::Unavailable, None);
        assert_eq!(
            until.duration_since(now).as_secs(),
            30,
            "from 30 seconds again"
        );
        assert_eq!(backoff.starts()[ORIGIN], now);
    }

    /// ENG-13 with ENG-5: a rate limit without `Retry-After` waits at least 60 seconds,
    /// then the drawn backoff; one with `Retry-After` waits what it says.
    #[test]
    fn a_rate_limit_without_retry_after_waits_at_least_60_seconds() {
        let schedule = Schedule::default();
        let zero: Jitter = Arc::new(|_| SignedDuration::ZERO);
        let backoff = Backoff::new(zero);
        let until = backoff.fail(ORIGIN, &schedule, at(0), Failure::RateLimited, None);
        assert_eq!(until, at(60), "even a draw of nothing");
        let until = backoff.fail(ORIGIN, &schedule, at(0), Failure::Unavailable, None);
        assert_eq!(until, at(60), "a 5xx draws nothing, the 60 seconds stand");

        let backoff = Backoff::new(no_jitter());
        let waits: Vec<_> = (0..4)
            .map(|_| {
                backoff
                    .fail(ORIGIN, &schedule, at(0), Failure::RateLimited, None)
                    .as_second()
            })
            .collect();
        assert_eq!(waits, [60, 60, 120, 240]);
        let until = backoff.fail(
            ORIGIN,
            &schedule,
            at(0),
            Failure::RateLimited,
            Some(SignedDuration::from_secs(5)),
        );
        assert_eq!(
            until,
            at(240),
            "Retry-After, but never sooner than a wait in force"
        );
    }

    #[test]
    fn retry_after_is_honoured_over_the_schedule() {
        let backoff = Backoff::new(no_jitter());
        let until = backoff.fail(
            ORIGIN,
            &Schedule::default(),
            at(1_000),
            Failure::RateLimited,
            Some(SignedDuration::from_secs(120)),
        );
        assert_eq!(until, at(1_120));
    }

    #[test]
    fn a_schedule_is_configurable_per_instance() {
        let backoff = Backoff::new(no_jitter());
        let schedule = Schedule {
            initial: SignedDuration::from_secs(5),
            max: SignedDuration::from_secs(12),
        };
        let first = backoff.fail(ORIGIN, &schedule, at(0), Failure::Unavailable, None);
        let second = backoff.fail(ORIGIN, &schedule, first, Failure::Unavailable, None);
        let third = backoff.fail(ORIGIN, &schedule, second, Failure::Unavailable, None);
        assert_eq!((first, second, third), (at(5), at(15), at(27)));
    }

    #[test]
    fn origins_back_off_apart() {
        let backoff = Backoff::new(no_jitter());
        backoff.fail(
            ORIGIN,
            &Schedule::default(),
            at(0),
            Failure::Unavailable,
            None,
        );
        assert_eq!(backoff.until("https://other.example"), None);
    }

    /// ENG-13: the same write may fail as often as it is retried, and a few others with it.
    #[test]
    fn different_writes_failing_in_a_row_are_the_origins_failure() {
        let backoff = Backoff::new(no_jitter());
        for _ in 0..10 {
            assert!(backoff.write_failed(ORIGIN, 1));
        }
        assert!((2..=4).all(|write| backoff.write_failed(ORIGIN, write)));
        assert!(backoff.write_failed("https://other.example", 5));
        assert!(!backoff.write_failed(ORIGIN, 5));
        assert!(!backoff.write_failed(ORIGIN, 1), "until it takes a write");
        backoff.took_write(ORIGIN);
        assert!(backoff.write_failed(ORIGIN, 5));
    }

    /// ENG-13, FJ-42: a write whose failure is explained isn't one of those in a row, and still
    /// got its `500` (ENG-83).
    #[test]
    fn an_excused_write_counts_for_nothing_and_failed_all_the_same() {
        let backoff = Backoff::new(no_jitter());
        assert!(backoff.write_failed(ORIGIN, 0));
        for write in 1..10 {
            let before = backoff.failed_writes(ORIGIN);
            assert!(backoff.write_failed(ORIGIN, write), "{write}");
            assert!(backoff.failed_writes(ORIGIN).more_than(&before));
            backoff.excuse(ORIGIN, before);
        }
        assert!((1..4).all(|write| backoff.write_failed(ORIGIN, write)));
        assert!(!backoff.write_failed(ORIGIN, 4));
        let before = backoff.failed_writes(ORIGIN);
        backoff.took_write(ORIGIN);
        assert!(!backoff.failed_writes(ORIGIN).more_than(&before));
    }

    #[test]
    fn full_jitter_draws_within_the_ceiling() {
        let jitter = full_jitter();
        let ceiling = SignedDuration::from_secs(30);
        let draws: Vec<_> = (0..200).map(|_| jitter(ceiling)).collect();
        assert!(
            draws
                .iter()
                .all(|draw| *draw >= SignedDuration::ZERO && *draw <= ceiling)
        );
        assert!(draws.iter().any(|draw| *draw != draws[0]), "the draws vary");
        assert_eq!(jitter(SignedDuration::ZERO), SignedDuration::ZERO);
    }

    #[test]
    fn a_restored_run_keeps_its_start_and_waits_for_nothing() {
        let backoff = Backoff::new(no_jitter());
        backoff.restore(BTreeMap::from([(ORIGIN.to_string(), at(500))]));
        assert_eq!(backoff.until(ORIGIN), None);
        backoff.fail(
            ORIGIN,
            &Schedule::default(),
            at(1_000),
            Failure::Unavailable,
            None,
        );
        assert_eq!(backoff.starts()[ORIGIN], at(500));
        assert_eq!(backoff.until(ORIGIN), Some(at(1_030)));
    }
}
