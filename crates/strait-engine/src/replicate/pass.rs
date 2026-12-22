// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A cycle of the syncs, in four phases: each sync's namespaces probed, its source swept and
//! its selections evaluated, then each one's narrowings written, then each one's source
//! backlog worked, then each one's destinations drained. Narrowing comes before everything
//! else, and every sync's reads before any other write, so that one sync's writes never
//! hold another sync's reads (ENG-7).

use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;

use super::backlog::{Pending, Until};
use super::{Connected, Run};
use crate::Error;
use crate::schedule::Costs;

impl Run<'_> {
    /// Runs one cycle of the syncs, in `order`, as far as `until` lets each go: every one
    /// swept, then every one's backlog worked in priority order, then every one's
    /// destinations drained (ENG-7, ENG-9). A sync that fails fails this cycle only.
    pub(crate) async fn cycle(
        &mut self,
        order: &[&str],
        pending: &mut BTreeMap<String, Pending>,
        until: Until,
    ) -> Result<(), Error> {
        let mut sweeps = Vec::new();
        // The namespaces whose collections a sweep lists this cycle: one sweep does.
        let mut listed = BTreeSet::new();
        for &key in order {
            if self.stop.is_stopped() {
                break;
            }
            // In the daemon, a sync whose requests would wait past the cycle's end, for a
            // backoff or a `Retry-After`, waits for a later cycle: it holds no other sync.
            if let Until::Deadline(end) = until
                && let Some((instance, held)) = self.held_past(key, end)
            {
                tracing::warn!(sync = %key, %instance, until = %held, "the sync waits for its instance");
                continue;
            }
            let pending = pending.entry(key.to_string()).or_default();
            match self.sweep(key, pending, &mut listed).await {
                Ok(sweep) => sweeps.push(sweep),
                Err(error) => self.failed(key, &error),
            }
            self.record_pacing()?;
        }

        // Narrowing comes first of all the work: within the cycle that detected it, before
        // any read and any other write (ENG-7, ENG-61).
        for sweep in &sweeps {
            if self.stop.is_stopped() {
                break;
            }
            let narrowed = self
                .narrow(&sweep.destinations, &sweep.detection.repositories)
                .await;
            if let Err(error) = narrowed {
                self.failed(&sweep.key, &error);
            }
            if let Some(error) = &sweep.refused {
                self.failed(&sweep.key, error);
                continue;
            }
            // An orphaned replica's writes come after every narrowing (ENG-61).
            let tended = self.tend_orphans(&sweep.source, &sweep.destinations).await;
            if let Err(error) = tended {
                self.failed(&sweep.key, &error);
            }
            self.record_pacing()?;
        }
        // A refused sync gets nothing past its narrowings.
        sweeps.retain(|sweep| sweep.refused.is_none());

        // A budget holds back what every sweep drawing on it costs, whichever credential of
        // its account they use, and an instance's pace is what all its syncs' work spent
        // (ENG-8, ENG-9).
        let mut keep: BTreeMap<(String, String), Costs> = BTreeMap::new();
        for sweep in &sweeps {
            add(
                keep.entry(self.budget_of(&sweep.source)).or_default(),
                &sweep.keep,
            );
        }
        let mut spent: BTreeMap<String, Costs> = BTreeMap::new();
        let mut read = Vec::new();
        for mut sweep in sweeps {
            if self.stop.is_stopped() {
                break;
            }
            let pending = pending.entry(sweep.key.clone()).or_default();
            let budget = self.budget_of(&sweep.source);
            match self.read(&mut sweep, pending, &keep[&budget], until).await {
                Ok(costs) => {
                    add(spent.entry(budget.0).or_default(), &costs);
                    read.push(sweep);
                }
                Err(error) => self.failed(&sweep.key, &error),
            }
            self.record_pacing()?;
        }
        for (instance, costs) in &spent {
            self.ledger.record_cycle(instance, costs);
        }

        for sweep in read {
            if self.stop.is_stopped() {
                break;
            }
            let key = sweep.key.clone();
            let pending = pending.entry(key.clone()).or_default();
            if let Err(error) = self.drain(sweep, pending, until).await {
                self.failed(&key, &error);
            }
            self.record_pacing()?;
        }
        // What every sync keeps waiting, swept this cycle or not.
        self.report.backlog = pending.values().map(Pending::len).sum();
        Ok(())
    }

    /// The instance a sync's requests would wait on past `end`, and until when.
    fn held_past(&self, key: &str, end: Timestamp) -> Option<(String, Timestamp)> {
        let sync = &self.config.syncs[key];
        let destinations = sync
            .destinations
            .values()
            .map(|destination| &destination.credential);
        std::iter::once(&sync.source.credential)
            .chain(destinations)
            .filter_map(|credential| {
                let instance = &self.config.credentials[credential].instance;
                let held = self.pacing.held_until(instance, credential)?;
                (held >= end).then(|| (instance.clone(), held))
            })
            .max_by_key(|(_, held)| *held)
    }

    /// The budgets a source's requests draw on: its instance's, its account's.
    fn budget_of(&self, source: &Connected) -> (String, String) {
        let holder = self
            .pacing
            .budgets()
            .holder(&source.instance, &source.credential_key);
        (source.instance.clone(), holder)
    }

    pub(super) fn failed(&mut self, key: &str, error: &Error) {
        tracing::error!(sync = %key, "the sync failed: {error}");
        self.report.failures += 1;
    }
}

/// Adds what `costs` spends to `into`.
fn add(into: &mut Costs, costs: &Costs) {
    for (bucket, cost) in costs {
        *into.entry(bucket.clone()).or_default() += cost;
    }
}
