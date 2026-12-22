// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Where the engine reads the time, and waits. Every interval the engine keeps, such as the
//! daily listing of a repository's refs (GIT-6), is measured on a [`Clock`], and every wait,
//! for a budget's window or an origin's backoff, is a sleep on it: the system's clock in a
//! deployment, a [`FakeClock`] in the tests, which never wait on the wall clock.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use jiff::{SignedDuration, Timestamp};

/// A sleep on a [`Clock`].
pub type Sleep<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// The time, as the engine reads it.
pub trait Clock: Send + Sync {
    fn now(&self) -> Timestamp;

    /// Waits until `at`; returns at once when it has passed.
    fn sleep_until(&self, at: Timestamp) -> Sleep<'_>;

    /// Waits until `at` beside requests under way, to go on without them then. A fake
    /// clock waits for ever: no request takes time on it, so none outlasts `at`.
    fn deadline(&self, at: Timestamp) -> Sleep<'_>;
}

/// The system's clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }

    fn sleep_until(&self, at: Timestamp) -> Sleep<'_> {
        Box::pin(async move {
            let left = at.duration_since(Timestamp::now());
            if let Ok(left) = std::time::Duration::try_from(left) {
                tokio::time::sleep(left).await;
            }
        })
    }

    fn deadline(&self, at: Timestamp) -> Sleep<'_> {
        self.sleep_until(at)
    }
}

/// A clock that moves only when told to, or when something sleeps on it: a sleep moves it
/// straight to the time slept until. Clones share one time.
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

    fn sleep_until(&self, at: Timestamp) -> Sleep<'_> {
        let mut now = self.0.lock().unwrap();
        if at > *now {
            *now = at;
        }
        Box::pin(std::future::ready(()))
    }

    fn deadline(&self, _at: Timestamp) -> Sleep<'_> {
        Box::pin(std::future::pending())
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

    #[tokio::test]
    async fn a_sleep_on_a_fake_clock_moves_it_to_the_time_slept_until_and_never_back() {
        let start = Timestamp::from_second(1_000).unwrap();
        let clock = FakeClock::at(start);
        let later = Timestamp::from_second(1_030).unwrap();
        clock.sleep_until(later).await;
        assert_eq!(clock.now(), later);
        clock.sleep_until(start).await;
        assert_eq!(clock.now(), later, "a time already passed doesn't move it");
    }

    #[tokio::test]
    async fn nothing_under_way_outlasts_a_deadline_on_a_fake_clock() {
        let start = Timestamp::from_second(1_000).unwrap();
        let clock = FakeClock::at(start);
        let mut deadline = clock.deadline(start);
        let passed = std::future::poll_fn(|context| {
            std::task::Poll::Ready(deadline.as_mut().poll(context).is_ready())
        });
        assert!(!passed.await);
        assert_eq!(clock.now(), start);
        // On the system's, it is a sleep.
        SystemClock.deadline(Timestamp::now()).await;
    }
}
