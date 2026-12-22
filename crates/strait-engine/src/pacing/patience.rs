// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! How long a queue's requests may wait. A destination's queue shares its cycle with the
//! others: a request its budget or its origin's backoff would hold past the time the queue
//! has isn't sent, and what the queue has left waits in the state for a later cycle
//! (ENG-23, ENG-9).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use jiff::{SignedDuration, Timestamp};
use strait_sdk::transport::TransportError;

/// The time some work has to wait in. Clones share whether it ran out.
#[derive(Debug, Clone)]
pub(crate) struct Patience {
    until: Timestamp,
    spent: Arc<AtomicBool>,
}

impl Patience {
    pub(crate) fn until(until: Timestamp) -> Self {
        Patience {
            until,
            spent: Arc::default(),
        }
    }

    pub(crate) fn end(&self) -> Timestamp {
        self.until
    }

    /// Whether a request may wait until `at`. One that may not ends the work.
    pub(crate) fn allows(&self, at: Timestamp) -> bool {
        let allowed = at < self.until;
        if !allowed {
            self.spent.store(true, Ordering::Relaxed);
        }
        allowed
    }

    /// Whether a request wasn't sent, having too long to wait.
    pub(crate) fn is_spent(&self) -> bool {
        self.spent.load(Ordering::Relaxed)
    }

    /// Whether the work ends at `now`: its time is up, or a request had too long to wait.
    pub(crate) fn is_over(&self, now: Timestamp) -> bool {
        self.is_spent() || now >= self.until
    }
}

/// A request that wasn't sent, and how long it would have waited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Held {
    pub(crate) retry_after: u64,
}

impl Held {
    pub(crate) fn until(at: Timestamp, now: Timestamp) -> Self {
        let wait = at.duration_since(now).max(SignedDuration::ZERO);
        Held {
            retry_after: u64::try_from(wait.as_secs()).unwrap_or(0) + 1,
        }
    }
}

impl From<Held> for TransportError {
    fn from(held: Held) -> Self {
        TransportError::Held {
            retry_after: held.retry_after,
        }
    }
}
