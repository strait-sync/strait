// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The budget that the re-renders for renamed and ghosted Actors share, whichever Actor and
//! whichever sync they are for: about 500 objects an hour on each destination instance may go
//! before source changes (ENG-56). What is beyond it goes after them, at the pace the
//! destination's budgets leave.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

use jiff::{SignedDuration, Timestamp};

/// The objects re-rendered before source changes in any hour (ADR 0008).
pub(crate) const HOURLY: u64 = 500;
const HOUR: SignedDuration = SignedDuration::from_hours(1);

/// Each destination instance's re-renders, by its key.
#[derive(Default)]
pub(crate) struct AttributionPace(Mutex<BTreeMap<String, Shared>>);

/// What the queues of an instance share.
#[derive(Default)]
struct Shared {
    /// When its latest re-renders were written, the last [`HOURLY`] of them.
    written: VecDeque<Timestamp>,
    /// How many objects wait in each of its namespaces, as its queue last started.
    waiting: BTreeMap<String, u64>,
}

impl AttributionPace {
    /// Whether what goes before source changes on an instance wrote its share of the hour.
    pub(crate) fn is_spent(&self, instance: &str, now: Timestamp) -> bool {
        let shared = self.0.lock().unwrap();
        shared.get(instance).is_some_and(|shared| {
            let within = shared.written.iter().filter(|at| **at > now - HOUR);
            within.count() as u64 >= HOURLY
        })
    }

    pub(crate) fn count(&self, instance: &str, now: Timestamp) {
        let mut shared = self.0.lock().unwrap();
        let written = &mut shared.entry(instance.to_string()).or_default().written;
        if written.len() as u64 == HOURLY {
            written.pop_front();
        }
        written.push_back(now);
    }

    /// Records how many objects wait in one of an instance's namespaces.
    pub(crate) fn set_waiting(&self, instance: &str, namespace: &str, objects: u64) {
        let mut shared = self.0.lock().unwrap();
        let waiting = &mut shared.entry(instance.to_string()).or_default().waiting;
        waiting.insert(namespace.to_string(), objects);
    }

    /// How many objects wait in all of an instance's namespaces.
    pub(crate) fn waiting(&self, instance: &str) -> u64 {
        let shared = self.0.lock().unwrap();
        let waiting = shared.get(instance).map(|shared| shared.waiting.values());
        waiting.into_iter().flatten().sum()
    }

    /// How long `objects` take at this pace.
    pub(crate) fn time_for(objects: u64) -> SignedDuration {
        HOUR.saturating_mul(i32::try_from(objects).unwrap_or(i32::MAX)) / HOURLY as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn five_hundred_an_hour_are_shared_on_an_instance() {
        let (pace, start) = (AttributionPace::default(), Timestamp::UNIX_EPOCH);
        let spent = |instance, minutes| {
            let now = start + SignedDuration::from_mins(minutes);
            pace.is_spent(instance, now)
        };
        for minute in 0..50 {
            assert_eq!(spent("forgejo", minute), minute >= 42, "{minute}");
            for _ in 0..12 {
                pace.count("forgejo", start + SignedDuration::from_mins(minute));
            }
        }
        assert!(!spent("gitlab", 50));
        // Of the 600, the last 500 count: the first of them went in the ninth minute.
        assert!(spent("forgejo", 67));
        assert!(!spent("forgejo", 68));
    }

    #[test]
    fn a_hundred_objects_take_twelve_minutes() {
        assert_eq!(AttributionPace::time_for(0), SignedDuration::ZERO);
        assert_eq!(
            AttributionPace::time_for(100),
            SignedDuration::from_mins(12)
        );
        assert_eq!(
            AttributionPace::time_for(600),
            SignedDuration::from_mins(72)
        );
    }
}
