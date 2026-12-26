// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What the scheduler may still plan on a budget in a cycle: what its windows have left,
//! less what the sweeps to come keep for themselves, so that work beyond the sweep never
//! holds the next sweep back and the cycle doesn't stretch (ENG-9).

use jiff::{SignedDuration, Timestamp};

use super::{Budgets, Window, spendable};

/// What one window of a budget, or the forge's figures, holds for work beyond the sweeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Bound {
    /// What may be spent now.
    pub(crate) left: u64,
    /// What may be spent at best, with nothing but the sweeps spent in the window: a pass
    /// costing more than this never fits, and runs once the window holds this much.
    pub(crate) ceiling: u64,
}

impl Bound {
    fn fits(&self, cost: u64) -> bool {
        self.left > 0 && self.left >= cost.min(self.ceiling)
    }
}

/// What a budget holds for work beyond the sweeps: one bound per window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Headroom {
    pub(crate) bounds: Vec<Bound>,
}

impl Headroom {
    /// Whether work costing `cost` may run now: in every window, it fits what is left, or it
    /// is larger than any cycle could hold and the window is as free as it gets. Nothing
    /// fits a budget the sweeps take whole, but work that costs nothing.
    pub(crate) fn fits(&self, cost: u64) -> bool {
        cost == 0 || self.bounds.iter().all(|bound| bound.fits(cost))
    }

    /// What may be spent now, in the tightest window.
    #[cfg(test)]
    pub(crate) fn left(&self) -> u64 {
        self.bounds
            .iter()
            .map(|bound| bound.left)
            .min()
            .unwrap_or(u64::MAX)
    }
}

/// How many cycles start within `span`: the sweeps it must keep room for.
fn cycles(span: SignedDuration, cycle: SignedDuration) -> u64 {
    let (span, cycle) = (span.as_secs().max(0) as u64, cycle.as_secs().max(1) as u64);
    span.div_ceil(cycle)
}

impl Budgets {
    /// What may still be planned on a bucket now: over each window, and over the forge's
    /// figures until their reset, what is left of its spendable share less `keep`, the
    /// sweeps' cost, for each cycle starting before what is spent now leaves it. A window
    /// is as free as it gets when it holds only the sweeps of the cycles it spans, this
    /// one's included; the forge's figures, only this cycle's. A bucket held until a
    /// `Retry-After` has nothing left. `None` when no window bounds the bucket.
    pub(crate) fn headroom(
        &self,
        instance: &str,
        credential: &str,
        bucket: &str,
        keep: u64,
        cycle: SignedDuration,
    ) -> Option<Headroom> {
        let (budget, limits, reserve) = self.budget(instance, credential, bucket);
        let now = self.clock.now();
        let state = budget.state.lock().unwrap();
        let mut bounds = Vec::new();
        let mut bound = |spendable: u64, used: u64, until: Timestamp, swept: u64| {
            let kept = keep.saturating_mul(cycles(until.duration_since(now), cycle));
            bounds.push(Bound {
                left: spendable.saturating_sub(used).saturating_sub(kept),
                ceiling: spendable.saturating_sub(kept).saturating_sub(swept),
            });
        };
        for window in &limits.windows {
            let used = state
                .spends
                .iter()
                .filter(|spend| spend.at > now - window.period)
                .map(|spend| spend.cost)
                .sum();
            let swept = keep.saturating_mul(cycles(window.period, cycle));
            bound(window.spendable(reserve), used, now + window.period, swept);
        }
        if let Some(reported) = state.reported.filter(|reported| reported.reset > now) {
            let since: u64 = state
                .spends
                .iter()
                .filter(|spend| spend.request > reported.request)
                .map(|spend| spend.cost)
                .sum();
            let used = reported.limit.saturating_sub(reported.remaining) + since;
            bound(
                spendable(reported.limit, reserve),
                used,
                reported.reset,
                keep,
            );
        }
        if state.blocked_until.is_some_and(|until| until > now) {
            bounds.push(Bound {
                left: 0,
                ceiling: u64::MAX,
            });
        }
        (!bounds.is_empty()).then_some(Headroom { bounds })
    }

    /// How long `requests` take on an instance at best: the pace of the tightest window
    /// configured for it, whichever its bucket.
    pub(crate) fn time_for(&self, instance: &str, requests: u64) -> SignedDuration {
        let inner = self.inner.lock().unwrap();
        let Some(budgets) = inner.instances.get(instance) else {
            return SignedDuration::ZERO;
        };
        let windows = budgets.buckets.values().flat_map(|bucket| &bucket.windows);
        let time = |window: &Window| {
            let share = requests as f64 / window.spendable(budgets.reserve) as f64;
            SignedDuration::try_from_secs_f64(window.period.as_secs_f64() * share)
                .unwrap_or(SignedDuration::MAX)
        };
        windows.map(time).max().unwrap_or_default()
    }

    /// Until when a bucket of a credential's account on an instance is held by a
    /// `Retry-After`, the latest of them.
    pub(crate) fn blocked_until(&self, instance: &str, credential: &str) -> Option<Timestamp> {
        let inner = self.inner.lock().unwrap();
        let holder = inner.key(instance, credential, "").holder;
        inner
            .budgets
            .iter()
            .filter(|(key, _)| key.instance == instance && key.holder == holder)
            .filter_map(|(_, budget)| budget.state.lock().unwrap().blocked_until)
            .max()
    }

    /// Who a credential's budgets belong to on an instance: its account once probed, so
    /// that two credentials of one account share what they keep for their sweeps.
    pub(crate) fn holder(&self, instance: &str, credential: &str) -> String {
        let inner = self.inner.lock().unwrap();
        inner.key(instance, credential, "").holder.to_string()
    }

    /// What was spent on an instance's bucket while the process runs, every account's
    /// together: requests, and the costs reported beyond them.
    pub(crate) fn spent(&self, instance: &str, bucket: &str) -> u64 {
        let inner = self.inner.lock().unwrap();
        inner
            .budgets
            .iter()
            .filter(|(key, _)| key.instance == instance && key.bucket == bucket)
            .map(|(_, budget)| budget.state.lock().unwrap().spent)
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use strait_sdk::transport::Cost;

    use super::super::{BucketLimits, InstanceBudgets, Reserve, Window};
    use super::*;
    use crate::pacing::clock::{Clock, FakeClock};

    const T0: i64 = 1_000_000;

    fn at(second: i64) -> Timestamp {
        Timestamp::from_second(second).unwrap()
    }

    fn budgets(clock: &FakeClock, windows: &[(u64, i64)]) -> Budgets {
        let budgets = Budgets::new(Arc::new(clock.clone()));
        let windows = windows
            .iter()
            .map(|(limit, minutes)| Window {
                limit: *limit,
                period: SignedDuration::from_mins(*minutes),
            })
            .collect();
        budgets.configure(
            "alpha",
            InstanceBudgets {
                reserve: Reserve::DEFAULT,
                buckets: [(
                    "api".to_string(),
                    BucketLimits {
                        windows,
                        serial: false,
                    },
                )]
                .into(),
            },
        );
        budgets
    }

    fn headroom(budgets: &Budgets, keep: u64) -> Option<Headroom> {
        budgets.headroom("alpha", "c", "api", keep, SignedDuration::from_mins(5))
    }

    #[tokio::test]
    async fn the_headroom_keeps_room_for_every_sweep_the_window_spans() {
        let clock = FakeClock::at(at(T0));
        // 100 an hour, 80 spendable; 12 sweeps of 2 in the hour keep 24.
        // The window holds the sweeps of the 12 cycles it spans at best: 32 left then.
        let budgets = budgets(&clock, &[(100, 60)]);
        assert_eq!(
            headroom(&budgets, 2),
            Some(Headroom {
                bounds: vec![Bound {
                    left: 56,
                    ceiling: 32
                }]
            })
        );
        for _ in 0..50 {
            budgets.acquire("alpha", "c", "api").await;
        }
        assert_eq!(headroom(&budgets, 2).unwrap().left(), 6);
        for _ in 0..10 {
            budgets.acquire("alpha", "c", "api").await;
        }
        assert_eq!(headroom(&budgets, 2).unwrap().left(), 0);
        // The spends leave the window.
        clock.advance(SignedDuration::from_mins(61));
        assert_eq!(headroom(&budgets, 2).unwrap().left(), 56);
    }

    #[tokio::test]
    async fn the_tightest_window_and_the_forges_figures_bound_the_headroom() {
        let clock = FakeClock::at(at(T0));
        // 10 a minute (8 spendable) and 1,000 an hour (800).
        let budgets = budgets(&clock, &[(10, 1), (1_000, 60)]);
        assert_eq!(headroom(&budgets, 0).unwrap().left(), 8);
        let ticket = budgets.acquire("alpha", "c", "api").await;
        // The forge says 100 left of 1,000 until its reset in 30 minutes: 800 spendable,
        // 900 used, nothing left.
        ticket.charge().report(
            &Cost {
                limit: Some(1_000),
                remaining: Some(100),
                reset: Some(at(T0 + 1_800)),
                ..Cost::default()
            },
            clock.now(),
        );
        assert_eq!(headroom(&budgets, 0).unwrap().left(), 0);
        clock.advance(SignedDuration::from_mins(31));
        assert_eq!(headroom(&budgets, 0).unwrap().left(), 8);
    }

    #[tokio::test]
    async fn a_blocked_bucket_has_no_headroom_and_an_unbounded_one_none_to_count() {
        let clock = FakeClock::at(at(T0));
        let budgets = budgets(&clock, &[(100, 60)]);
        let ticket = budgets.acquire("alpha", "c", "api").await;
        ticket.charge().block_until(at(T0 + 60));
        assert_eq!(headroom(&budgets, 0).unwrap().left(), 0);
        clock.advance(SignedDuration::from_mins(2));
        assert_eq!(headroom(&budgets, 0).unwrap().left(), 79);
        assert_eq!(
            budgets.headroom("alpha", "c", "git", 0, SignedDuration::from_mins(5)),
            None
        );
    }

    fn one(left: u64, ceiling: u64) -> Headroom {
        Headroom {
            bounds: vec![Bound { left, ceiling }],
        }
    }

    #[test]
    fn work_larger_than_any_cycle_fits_only_a_budget_as_free_as_it_gets() {
        let (free, busy) = (one(56, 56), one(30, 56));
        assert!(free.fits(56) && free.fits(5_000));
        assert!(busy.fits(30) && !busy.fits(31) && !busy.fits(5_000));
        let swept_whole = one(0, 0);
        assert!(!swept_whole.fits(1) && swept_whole.fits(0));
    }

    #[tokio::test]
    async fn work_larger_than_any_cycle_fits_once_the_window_holds_only_the_sweeps() {
        let clock = FakeClock::at(at(T0));
        // 20 per 5 minutes, 16 spendable; this cycle's sweep spent its 2.
        let budgets = budgets(&clock, &[(20, 5)]);
        for _ in 0..2 {
            budgets.acquire("alpha", "c", "api").await;
        }
        let headroom = headroom(&budgets, 2).unwrap();
        assert!(headroom.fits(17), "{headroom:?}");
        // Anything else spent in the window keeps it waiting.
        budgets.acquire("alpha", "c", "api").await;
        assert!(!headroom_of(&budgets).fits(17));
    }

    fn headroom_of(budgets: &Budgets) -> Headroom {
        headroom(budgets, 2).unwrap()
    }

    #[test]
    fn every_window_must_fit_the_work() {
        // A window of one a minute fits any pass at best; an hourly one, with one left of
        // eight, doesn't fit two.
        let headroom = Headroom {
            bounds: vec![
                Bound {
                    left: 1,
                    ceiling: 1,
                },
                Bound {
                    left: 1,
                    ceiling: 8,
                },
            ],
        };
        assert!(headroom.fits(1));
        assert!(!headroom.fits(2));
    }

    #[tokio::test]
    async fn what_was_spent_counts_reported_costs_beyond_the_request() {
        let clock = FakeClock::at(at(T0));
        let budgets = budgets(&clock, &[]);
        budgets.acquire("alpha", "c", "api").await;
        let ticket = budgets.acquire("alpha", "d", "api").await;
        ticket.charge().report(
            &Cost {
                spent: Some(5),
                ..Cost::default()
            },
            clock.now(),
        );
        assert_eq!(budgets.spent("alpha", "api"), 6);
        assert_eq!(budgets.sent("alpha", "api"), 2);
        assert_eq!(budgets.spent("alpha", "git"), 0);
    }
}
