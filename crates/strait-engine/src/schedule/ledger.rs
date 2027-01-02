// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What passes cost. The scheduler plans on a connector's estimates, corrected by what
//! passes of the same kind actually cost, and times bounded work at the pace work actually
//! goes (ENG-6, ENG-8).

use std::collections::BTreeMap;

use jiff::SignedDuration;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::Estimate;

/// Costs per bucket, in the units its budget counts.
pub type Costs = BTreeMap<String, u64>;

/// The costs an estimate names, a bucket named twice counted once with both.
pub(crate) fn costs(estimate: &Estimate) -> Costs {
    let mut costs = Costs::new();
    for cost in &estimate.costs {
        *costs.entry(cost.bucket.clone()).or_default() += cost.cost;
    }
    costs
}

/// A kind of pass: what estimates are corrected by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum PassKind {
    /// A `detect`, and the probe before it.
    Sweep,
    /// A `list` of one kind.
    List(ObjectKind),
    /// The `read` of one object of a kind on its own, an issue's with its comments.
    Read(ObjectKind),
    /// The `keys` of one kind, and the reads that confirm what they lack.
    Keys(ObjectKind),
    /// The `keys` of one kind with their stamps, and issues' relations, for the reconciliation
    /// pass, and the reads that confirm what they lack.
    Reconciliation(ObjectKind),
    /// An `ls-remote` of a repository's source, and a fetch when its refs differ.
    Refs,
    /// An `actors`.
    Actors,
    /// The read of an object that tells what became of an Actor whose account is gone.
    MissingActor,
}

impl PassKind {
    pub(crate) fn name(self) -> String {
        match self {
            PassKind::Sweep => "sweep".into(),
            PassKind::List(kind) => format!("list {}", kind.as_str()),
            PassKind::Read(kind) => format!("read {}", kind.as_str()),
            PassKind::Keys(kind) => format!("keys {}", kind.as_str()),
            PassKind::Reconciliation(kind) => format!("reconciliation {}", kind.as_str()),
            PassKind::Refs => "refs".into(),
            PassKind::Actors => "actors".into(),
            PassKind::MissingActor => "missing actor".into(),
        }
    }
}

/// One pass, as the run that ran it reports it: what it was estimated to cost, and what it
/// actually cost, per bucket (ENG-6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassCost {
    /// `sweep`, `list issue`, `read issue`, `keys issue`, `reconciliation issue`, `refs`,
    /// `actors` and so on.
    pub kind: String,
    /// The namespace or repository it ran over, by its login or key, or the instance.
    pub scope: String,
    pub estimated: Costs,
    pub actual: Costs,
    /// Whether the pass failed: what it spent is recorded, and no estimate is corrected on
    /// it.
    pub failed: bool,
}

/// How much weight the latest pass has in a correction.
const WEIGHT: f64 = 0.5;

/// Corrections, and the pace work goes at.
#[derive(Debug, Default)]
pub(crate) struct Ledger {
    /// Per (instance, kind of pass, bucket), what passes cost over what they were
    /// estimated to, smoothed.
    ratios: BTreeMap<(String, PassKind, String), f64>,
    /// Per (instance, bucket), what a cycle spent on work besides the sweep, smoothed.
    pace: BTreeMap<(String, String), f64>,
}

impl Ledger {
    /// An estimate, corrected by what passes of its kind cost so far on the instance.
    pub(crate) fn corrected(&self, instance: &str, kind: PassKind, estimated: &Costs) -> Costs {
        estimated
            .iter()
            .map(|(bucket, cost)| {
                let ratio = self
                    .ratios
                    .get(&(instance.to_string(), kind, bucket.clone()))
                    .copied()
                    .unwrap_or(1.0);
                (bucket.clone(), (*cost as f64 * ratio).ceil() as u64)
            })
            .collect()
    }

    /// Records what a pass cost against its estimate (ENG-6). A bucket the estimate left
    /// out has no ratio to correct.
    pub(crate) fn record(
        &mut self,
        instance: &str,
        kind: PassKind,
        estimated: &Costs,
        actual: &Costs,
    ) {
        for (bucket, estimate) in estimated {
            if *estimate == 0 {
                continue;
            }
            let observed = actual.get(bucket).copied().unwrap_or(0) as f64 / *estimate as f64;
            self.ratios
                .entry((instance.to_string(), kind, bucket.clone()))
                .and_modify(|ratio| *ratio = *ratio * (1.0 - WEIGHT) + observed * WEIGHT)
                .or_insert(observed);
        }
    }

    /// Records what a cycle spent on work besides the sweep: the pace (ADR 0008).
    pub(crate) fn record_cycle(&mut self, instance: &str, spent: &Costs) {
        for (bucket, cost) in spent {
            let cost = *cost as f64;
            self.pace
                .entry((instance.to_string(), bucket.clone()))
                .and_modify(|pace| *pace = *pace * (1.0 - WEIGHT) + cost * WEIGHT)
                .or_insert(cost);
        }
    }

    /// How long work costing `costs` takes at the current pace: the cycle it starts in,
    /// and as many more as its slowest bucket needs. A bucket with no pace yet goes at one
    /// unit a cycle, so that work of unknown pace is promoted early rather than late.
    pub(crate) fn time_to_finish(
        &self,
        instance: &str,
        costs: &Costs,
        cycle: SignedDuration,
    ) -> SignedDuration {
        let cycles = costs
            .iter()
            .map(|(bucket, cost)| {
                let pace = self
                    .pace
                    .get(&(instance.to_string(), bucket.clone()))
                    .copied()
                    .unwrap_or(1.0)
                    .max(1.0);
                (*cost as f64 / pace).ceil() as i32
            })
            .max()
            .unwrap_or(0);
        cycle * cycles.saturating_add(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn costs(pairs: &[(&str, u64)]) -> Costs {
        pairs
            .iter()
            .map(|(bucket, cost)| (bucket.to_string(), *cost))
            .collect()
    }

    #[test]
    fn an_estimate_is_corrected_by_what_passes_of_its_kind_cost() {
        let mut ledger = Ledger::default();
        let list = PassKind::List(ObjectKind::Issue);
        let estimated = costs(&[("rest", 10)]);
        assert_eq!(ledger.corrected("github", list, &estimated), estimated);
        // Passes cost twice their estimate.
        ledger.record("github", list, &estimated, &costs(&[("rest", 20)]));
        assert_eq!(
            ledger.corrected("github", list, &estimated),
            costs(&[("rest", 20)])
        );
        // Then as estimated: the correction moves halfway back.
        ledger.record("github", list, &estimated, &estimated);
        assert_eq!(
            ledger.corrected("github", list, &estimated),
            costs(&[("rest", 15)])
        );
        // Other instances and kinds keep their own.
        assert_eq!(ledger.corrected("forgejo", list, &estimated), estimated);
        assert_eq!(
            ledger.corrected("github", PassKind::Sweep, &estimated),
            estimated
        );
    }

    #[test]
    fn bounded_work_takes_as_many_cycles_as_the_pace_needs() {
        let mut ledger = Ledger::default();
        let cycle = SignedDuration::from_mins(5);
        let pass = costs(&[("rest", 1_000)]);
        // At no known pace, a unit a cycle.
        assert_eq!(ledger.time_to_finish("github", &costs(&[]), cycle), cycle);
        ledger.record_cycle("github", &costs(&[("rest", 100)]));
        assert_eq!(ledger.time_to_finish("github", &pass, cycle), cycle * 11);
        ledger.record_cycle("github", &costs(&[("rest", 300)]));
        assert_eq!(ledger.time_to_finish("github", &pass, cycle), cycle * 6);
    }
}
