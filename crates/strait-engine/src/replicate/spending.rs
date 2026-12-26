// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a cycle's work on a source may spend: until the cycle's end, a pass runs only if it fits
//! each budget it spends, past what the sweeps to come keep for themselves (ENG-9).

use std::collections::BTreeSet;

use super::Connected;
use super::backlog::Until;
use crate::pacing::Pacing;
use crate::schedule::Costs;

/// What is left to a sync's work in a cycle.
pub(super) struct Spending<'a> {
    pacing: &'a Pacing,
    /// What the sweeps to come cost, which no other work spends.
    keep: &'a Costs,
    cycle: jiff::SignedDuration,
    until: Until,
    /// The buckets a pass didn't fit: no pass after it spends them, so that priority holds within
    /// a budget.
    closed: BTreeSet<String>,
    /// What the work spent so far.
    pub(super) spent: Costs,
}

impl<'a> Spending<'a> {
    pub(super) fn new(
        pacing: &'a Pacing,
        keep: &'a Costs,
        cycle: jiff::SignedDuration,
        until: Until,
    ) -> Self {
        Spending {
            pacing,
            keep,
            cycle,
            until,
            closed: BTreeSet::new(),
            spent: Costs::new(),
        }
    }

    /// Whether work that costs `costs` waits for a bucket that is closed for this cycle.
    pub(super) fn waits(&self, costs: &Costs) -> bool {
        spends(costs).any(|bucket| self.closed.contains(bucket))
    }

    /// Whether a pass that costs `costs` may run now. The buckets of one that may not are closed.
    pub(super) fn fits(&mut self, source: &Connected, costs: &Costs) -> bool {
        let Until::Deadline(_) = self.until else {
            return true;
        };
        let budgets = self.pacing.budgets();
        let fits = costs.iter().all(|(bucket, cost)| {
            let keep = self.keep.get(bucket).copied().unwrap_or(0);
            let (instance, credential) = (&source.instance, &source.credential_key);
            let headroom = budgets.headroom(instance, credential, bucket, keep, self.cycle);
            !self.closed.contains(bucket) && headroom.is_none_or(|headroom| headroom.fits(*cost))
        });
        if !fits {
            self.closed.extend(spends(costs).cloned());
        }
        fits
    }

    /// Counts what a pass spent.
    pub(super) fn count(&mut self, actual: &Costs) {
        for (bucket, cost) in actual {
            *self.spent.entry(bucket.clone()).or_default() += cost;
        }
    }
}

/// The buckets work costs anything on.
fn spends(costs: &Costs) -> impl Iterator<Item = &String> {
    let spent = costs.iter().filter(|(_, cost)| **cost > 0);
    spent.map(|(bucket, _)| bucket)
}
