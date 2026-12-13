// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Where the engine reads the time. Every interval the engine keeps, such as the daily
//! listing of a repository's refs (GIT-6), is measured on a [`Clock`]: the system's in a
//! deployment, a [`FakeClock`] in the tests, which never wait on the wall clock.

use std::sync::{Arc, Mutex};

use jiff::{SignedDuration, Timestamp};

/// The time, as the engine reads it.
pub trait Clock: Send + Sync {
    fn now(&self) -> Timestamp;
}

/// The system's clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }
}

/// A clock that moves only when told to. Clones share one time.
#[derive(Debug, Clone)]
pub struct FakeClock(Arc<Mutex<Timestamp>>);

impl FakeClock {
    /// A clock stopped at `at`.
    pub fn at(at: Timestamp) -> Self {
        FakeClock(Arc::new(Mutex::new(at)))
    }

    /// Moves the clock forward by `by`.
    pub fn advance(&self, by: SignedDuration) {
        let mut now = self.0.lock().unwrap();
        *now = now
            .checked_add(by)
            .expect("a fake clock stays within jiff's range");
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Timestamp {
        *self.0.lock().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fake_clock_moves_only_when_advanced_and_its_clones_with_it() {
        let start = Timestamp::from_second(1_000).unwrap();
        let clock = FakeClock::at(start);
        let shared = clock.clone();
        assert_eq!(clock.now(), start);
        assert_eq!(clock.now(), start);
        clock.advance(SignedDuration::from_hours(24));
        assert_eq!(
            shared.now(),
            Timestamp::from_second(1_000 + 86_400).unwrap()
        );
    }
}
