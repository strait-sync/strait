// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What paces every request the engine sends: the budgets (ENG-1 to ENG-5) and the backoff
//! of each instance origin (ENG-13), read on one clock.
//!
//! [`Pacing`] outlives a run: a daemon holds one for its life, so that a window or a
//! backoff carries from one cycle to the next. `strait run --once` holds one for the run.
//! The start of each origin's run of failures is also kept in the sync state, so that a
//! restart doesn't forget it; the budgets and the current delays aren't.

pub mod backoff;
pub mod budget;
pub mod clock;
pub(crate) mod transport;

use std::sync::Arc;

use jiff::SignedDuration;

use backoff::{Backoff, Failure, Jitter, Schedule};
use budget::{Budgets, InstanceBudgets, Ticket};
use clock::Clock;

/// The budgets and backoffs of a deployment. Clones share them.
#[derive(Clone)]
pub struct Pacing {
    inner: Arc<Inner>,
}

struct Inner {
    clock: Arc<dyn Clock>,
    budgets: Budgets,
    backoff: Backoff,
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
}

impl Paced {
    /// The time on the pacing's clock.
    pub(crate) fn now(&self) -> jiff::Timestamp {
        self.pacing.clock().now()
    }

    /// Waits until `origin` is out of its backoff.
    pub(crate) async fn ready(&self, origin: &str) {
        let clock = self.pacing.clock();
        while let Some(until) = self.pacing.backoff().until(origin)
            && until > clock.now()
        {
            tracing::debug!(origin, %until, "the origin is backing off");
            clock.sleep_until(until).await;
        }
    }

    /// Waits until `origin` is out of its backoff, then until the bucket's budget lets one
    /// more request through, and counts it.
    pub(crate) async fn ticket(&self, origin: &str, bucket: &str) -> Ticket {
        self.ready(origin).await;
        self.pacing
            .budgets()
            .acquire(&self.instance, &self.credential, bucket)
            .await
    }

    /// A transient failure of `origin`: it backs off.
    pub(crate) fn fail(&self, origin: &str, failure: Failure, retry_after: Option<SignedDuration>) {
        let now = self.now();
        let until = self
            .pacing
            .backoff()
            .fail(origin, &self.schedule, now, failure, retry_after);
        tracing::debug!(origin, %until, "transient failure, backing off");
    }

    /// A success on `origin`: its backoff resets.
    pub(crate) fn succeed(&self, origin: &str) {
        self.pacing.backoff().succeed(origin);
    }
}
