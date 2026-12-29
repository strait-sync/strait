// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What paces every request the engine sends: the budgets (ENG-1 to ENG-5) and the backoff
//! of each instance origin (ENG-13), read on one clock.
//!
//! [`Pacing`] outlives a run: a daemon holds one for its life, so that a window or a
//! backoff carries from one cycle to the next. `strait run --once` holds one for the run.
//! The start of each origin's run of failures is also kept in the sync state, so that a
//! restart doesn't forget it; the budgets and the current delays aren't.

pub(crate) mod attribution;
pub mod backoff;
pub(crate) mod blobs;
pub mod budget;
pub mod clock;
pub(crate) mod exchange;
pub(crate) mod patience;
pub(crate) mod transport;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use jiff::SignedDuration;

use attribution::AttributionPace;
use backoff::{Backoff, Failure, Jitter, Schedule};
use budget::{Budgets, InstanceBudgets, Ticket};
use clock::Clock;
use exchange::{Exchange, ExchangeSpec};
use patience::{Held, Patience};

/// The budgets and backoffs of a deployment. Clones share them.
#[derive(Clone)]
pub struct Pacing {
    inner: Arc<Inner>,
}

struct Inner {
    clock: Arc<dyn Clock>,
    budgets: Budgets,
    backoff: Backoff,
    attribution: AttributionPace,
    /// What gets each GitHub App credential's tokens, by its key: a token lasts an hour,
    /// however many connectors its credential starts meanwhile.
    exchanges: Mutex<BTreeMap<String, Arc<Exchange>>>,
}

impl Pacing {
    /// Pacing on `clock`, each backoff drawn with full jitter.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Pacing::with_jitter(clock, backoff::full_jitter())
    }

    /// Pacing whose backoffs are drawn with `jitter`: a test passes the identity to see
    /// the schedule as it stands.
    pub fn with_jitter(clock: Arc<dyn Clock>, jitter: Jitter) -> Self {
        Pacing {
            inner: Arc::new(Inner {
                budgets: Budgets::new(clock.clone()),
                backoff: Backoff::new(jitter),
                attribution: AttributionPace::default(),
                exchanges: Mutex::default(),
                clock,
            }),
        }
    }

    /// The clock every wait is measured and slept on.
    pub fn clock(&self) -> &dyn Clock {
        &*self.inner.clock
    }

    /// The requests the engine sent on an instance's bucket while this pacing lived, every
    /// account's together: its own count, which no connector lowers (ENG-4).
    pub fn requests_sent(&self, instance: &str, bucket: &str) -> u64 {
        self.inner.budgets.sent(instance, bucket)
    }

    pub(crate) fn budgets(&self) -> &Budgets {
        &self.inner.budgets
    }

    pub(crate) fn backoff(&self) -> &Backoff {
        &self.inner.backoff
    }

    pub(crate) fn attribution(&self) -> &AttributionPace {
        &self.inner.attribution
    }

    /// What gets a GitHub App credential's tokens: the one it had, unless the configuration
    /// changed since.
    pub(crate) fn exchange(&self, credential: &str, from: ExchangeSpec) -> Arc<Exchange> {
        let mut exchanges = self.inner.exchanges.lock().unwrap();
        match exchanges.get(credential) {
            Some(exchange) if exchange.is_from(&from) => exchange.clone(),
            _ => {
                let exchange = Arc::new(Exchange::new(from));
                exchanges.insert(credential.to_string(), exchange.clone());
                exchange
            }
        }
    }

    /// Until when a credential's requests on an instance wait whatever their budget holds:
    /// for an origin's backoff, or a bucket held until a `Retry-After`. `None` when they
    /// don't wait now.
    pub(crate) fn held_until(&self, instance: &str, credential: &str) -> Option<jiff::Timestamp> {
        let now = self.clock().now();
        let backoff = self.backoff().until_of_instance(instance);
        let blocked = self.budgets().blocked_until(instance, credential);
        backoff.max(blocked).filter(|until| *until > now)
    }

    /// Pacing for the requests of one credential on one instance.
    pub(crate) fn paced(
        &self,
        instance: &str,
        credential: &str,
        budgets: InstanceBudgets,
        schedule: Schedule,
    ) -> Paced {
        self.inner.budgets.configure(instance, budgets);
        Paced {
            pacing: self.clone(),
            instance: instance.to_string(),
            credential: credential.to_string(),
            schedule,
            patience: Arc::default(),
            failed_writes: Arc::default(),
        }
    }
}

/// The pacing of one credential's requests on one instance.
#[derive(Clone)]
pub(crate) struct Paced {
    pub(crate) pacing: Pacing,
    pub(crate) instance: String,
    pub(crate) credential: String,
    pub(crate) schedule: Schedule,
    /// How long the requests may wait: as long as they need while there is none.
    patience: Arc<Mutex<Option<Patience>>>,
    /// Its own writes that got a `500`, by the origin that answered and a digest of each, in
    /// order: other connections write to the same instance beside it.
    failed_writes: Arc<Mutex<Vec<(String, u64)>>>,
}

impl Paced {
    /// Has the requests, those of the connector's transport included, wait no longer than
    /// `patience` allows.
    pub(crate) fn lend(&self, patience: Option<Patience>) {
        *self.patience.lock().unwrap() = patience;
    }

    /// Whether a request may wait until `at`, or how long it would have waited.
    fn may_wait(&self, at: jiff::Timestamp) -> Result<(), Held> {
        match &*self.patience.lock().unwrap() {
            Some(patience) if !patience.allows(at) => Err(Held::until(at, self.now())),
            _ => Ok(()),
        }
    }

    /// The time on the pacing's clock.
    pub(crate) fn now(&self) -> jiff::Timestamp {
        self.pacing.clock().now()
    }

    /// Waits until `origin` is out of its backoff, if that isn't too long.
    pub(crate) async fn ready(&self, origin: &str) -> Result<(), Held> {
        while let Some(until) = self.backing_off(origin) {
            tracing::debug!(origin, %until, "the origin is backing off");
            self.may_wait(until)?;
            self.pacing.clock().sleep_until(until).await;
        }
        Ok(())
    }

    /// Until when `origin` backs off, none if it doesn't.
    pub(crate) fn backing_off(&self, origin: &str) -> Option<jiff::Timestamp> {
        let until = self.pacing.backoff().until(origin);
        until.filter(|until| *until > self.now())
    }

    /// Waits until `origin` is out of its backoff, then until the bucket's budget lets one
    /// more request through, and counts it; unless that is longer than it may wait, for the
    /// request a serial bucket has in flight included.
    pub(crate) async fn ticket(&self, origin: &str, bucket: &str) -> Result<Ticket, Held> {
        self.ready(origin).await?;
        let budgets = self.pacing.budgets();
        let let_through =
            budgets.acquire_within(&self.instance, &self.credential, bucket, |until| {
                self.may_wait(until)
            });
        let patience = self.patience.lock().unwrap().clone();
        let Some(until) = patience.map(|patience| patience.end()) else {
            return let_through.await;
        };
        tokio::select! {
            biased;
            ticket = let_through => ticket,
            () = self.pacing.clock().deadline(until) => {
                self.may_wait(until)?;
                Err(Held::until(until, self.now()))
            }
        }
    }

    /// A transient failure of `origin`: it backs off.
    pub(crate) fn fail(&self, origin: &str, failure: Failure, retry_after: Option<SignedDuration>) {
        let now = self.now();
        let backoff = self.pacing.backoff();
        backoff.attribute(origin, &self.instance);
        let until = backoff.fail(origin, &self.schedule, now, failure, retry_after);
        tracing::debug!(origin, %until, "transient failure, backing off");
    }

    /// A success on `origin`: its backoff resets.
    pub(crate) fn succeed(&self, origin: &str) {
        self.pacing.backoff().succeed(origin);
    }

    /// Records a `500` that `origin` answered to `write`, a digest of it, and says whether the
    /// write alone may be at fault, or the origin fails on every one.
    pub(crate) fn write_failed(&self, origin: &str, write: u64) -> bool {
        let failed = (origin.to_string(), write);
        self.failed_writes.lock().unwrap().push(failed);
        let alone = self.pacing.backoff().write_failed(origin, write);
        if !alone {
            tracing::warn!(
                instance = self.instance,
                "the instance answers its reads and fails on every write: it is taken as down"
            );
        }
        alone
    }

    /// How many of its own writes got a `500` so far.
    pub(crate) fn failed_writes(&self) -> usize {
        self.failed_writes.lock().unwrap().len()
    }

    /// Counts its own writes that got a `500` since there were `before` of them for nothing: what
    /// they failed for is known, and isn't their origin's failure (ENG-13).
    pub(crate) fn excuse_writes_since(&self, before: usize) {
        for (origin, write) in self.failed_writes.lock().unwrap().iter().skip(before) {
            self.pacing.backoff().excuse(origin, *write);
        }
    }

    /// `origin` took a write.
    pub(crate) fn took_write(&self, origin: &str) {
        self.pacing.backoff().took_write(origin);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use jiff::{SignedDuration, Timestamp};

    use super::backoff::{Failure, Schedule};
    use super::budget::{BucketLimits, InstanceBudgets};
    use super::clock::{FakeClock, SystemClock};
    use super::*;

    #[tokio::test]
    async fn an_instance_is_held_by_its_origins_backoff_and_its_buckets_retry_after() {
        let start = Timestamp::from_second(1_000_000).unwrap();
        let clock = FakeClock::at(start);
        let pacing = Pacing::with_jitter(Arc::new(clock.clone()), Arc::new(|ceiling| ceiling));
        let paced = |instance: &str| {
            let budgets = InstanceBudgets::default();
            pacing.paced(instance, "c", budgets, Schedule::default())
        };
        let (alpha, beta) = (paced("alpha"), paced("beta"));
        assert_eq!(pacing.held_until("alpha", "c"), None);

        // A `503` asking for an hour holds alpha, and not beta.
        let hour = SignedDuration::from_hours(1);
        alpha.fail("https://alpha.example", Failure::Unavailable, Some(hour));
        assert_eq!(pacing.held_until("alpha", "c"), Some(start + hour));
        assert_eq!(pacing.held_until("beta", "c"), None);

        // A bucket held until a `Retry-After` holds its credential's requests too.
        let ticket = beta.ticket("https://beta.example", "api").await.unwrap();
        ticket
            .charge()
            .block_until(start + SignedDuration::from_mins(10));
        assert_eq!(
            pacing.held_until("beta", "c"),
            Some(start + SignedDuration::from_mins(10))
        );
        clock.advance(SignedDuration::from_mins(11));
        assert_eq!(pacing.held_until("beta", "c"), None);
        assert!(pacing.held_until("alpha", "c").is_some());
    }

    /// A request its budget or its origin's backoff would hold past the time it has isn't
    /// sent, nor counted, and no time passes; one that may wait does (ENG-23).
    #[tokio::test]
    async fn a_request_with_too_long_to_wait_is_not_sent() {
        let start = Timestamp::from_second(1_000_000).unwrap();
        let clock = FakeClock::at(start);
        let pacing = Pacing::with_jitter(Arc::new(clock.clone()), Arc::new(|ceiling| ceiling));
        let origin = "https://beta.example";
        let paced = pacing.paced("beta", "c", InstanceBudgets::default(), Schedule::default());
        paced.fail(origin, Failure::Unavailable, None);
        let backoff = pacing.backoff().until(origin).unwrap();

        let short = Patience::until(backoff);
        paced.clone().lend(Some(short.clone()));
        let held = paced.ticket(origin, "api").await.err().unwrap();
        assert_eq!(held.retry_after, 31);
        assert!(short.is_spent() && short.is_over(start));
        assert_eq!(clock.now(), start);
        assert_eq!(pacing.requests_sent("beta", "api"), 0);

        let long = Patience::until(backoff + SignedDuration::from_secs(1));
        paced.lend(Some(long.clone()));
        drop(paced.ticket(origin, "api").await.unwrap());
        assert!(!long.is_spent());
        assert_eq!(clock.now(), backoff);
        assert_eq!(pacing.requests_sent("beta", "api"), 1);

        // A bucket held until a `Retry-After` is no different.
        let ticket = paced.ticket(origin, "api").await.unwrap();
        ticket
            .charge()
            .block_until(backoff + SignedDuration::from_mins(10));
        drop(ticket);
        assert!(paced.ticket(origin, "api").await.is_err());
        assert!(long.is_spent());
        assert_eq!(pacing.requests_sent("beta", "api"), 2);
    }

    /// The one request a serial bucket has in flight, however long it takes, holds another
    /// no longer than that one may wait.
    #[tokio::test]
    async fn a_serial_bucket_s_turn_is_waited_for_no_longer_than_allowed() {
        let pacing = Pacing::with_jitter(Arc::new(SystemClock), Arc::new(|ceiling| ceiling));
        let origin = "https://beta.example";
        let serial = BucketLimits {
            windows: Vec::new(),
            serial: true,
        };
        let budgets = InstanceBudgets {
            buckets: [("api".to_string(), serial)].into(),
            ..InstanceBudgets::default()
        };
        let paced = pacing.paced("beta", "c", budgets, Schedule::default());
        let under_way = paced.ticket(origin, "api").await.unwrap();

        let short = Patience::until(paced.now() + SignedDuration::from_millis(50));
        paced.lend(Some(short.clone()));
        let waited = Duration::from_secs(10);
        let held = tokio::time::timeout(waited, paced.ticket(origin, "api")).await;
        assert!(held.expect("it waited for the request in flight").is_err());
        assert!(short.is_spent());

        // Past that time, one that has nothing to wait for goes.
        drop(under_way);
        assert!(paced.ticket(origin, "api").await.is_ok());
    }
}
