// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A cycle of the syncs, in five phases: each sync's namespaces probed, its source swept and
//! its selections evaluated, then each destination's techniques proven, then its narrowings
//! written, then each sync's source backlog worked, then each destination's queue drained, all of them side by side.
//! Narrowing comes before everything else, and every sync's reads before any other write,
//! so that no write ever holds a sync's reads (ENG-7, ENG-23).

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use jiff::{SignedDuration, Timestamp};

use super::backlog::{Pending, Until};
use super::queues::Queues;
use super::sweep::Sweep;
use super::{Connected, Run};
use crate::Error;
use crate::schedule::Costs;
use crate::store::DestinationId;

impl<'a> Run<'a> {
    /// Runs one cycle of the syncs, in `order`, as far as `until` lets each go: every one
    /// swept, then every one's backlog worked in priority order, then every destination's
    /// queue drained, side by side (ENG-7, ENG-9, ENG-23). A sync that fails fails this
    /// cycle only, and a destination that does holds back nothing else; a credential that
    /// resolves to another account alone ends the cycle, before it writes anything (CLI-14).
    /// `queues` holds the drains an earlier cycle left at work, and those this one leaves.
    pub(crate) async fn cycle(
        &mut self,
        order: &[&str],
        pending: &mut BTreeMap<String, Pending>,
        until: Until,
        queues: &mut Queues<'a>,
    ) -> Result<(), Error> {
        let front = until.front(self.clock.now(), self.config);
        let mut sweeps = Vec::new();
        // The namespaces whose collection listing a sweep carries this cycle: one sweep does.
        let mut carried = BTreeSet::new();
        for &key in order {
            if self.stopping() {
                break;
            }
            // In the daemon, a sync whose source's requests would wait past the cycle's end,
            // for a backoff or a `Retry-After`, waits for a later cycle: it holds no other
            // sync.
            if let Until::Deadline(end) = until
                && let Some((instance, held)) = self.held_past(key, end)
            {
                tracing::warn!(sync = %key, %instance, until = %held, "the sync waits for its instance");
                continue;
            }
            let pending = pending.entry(key.to_string()).or_default();
            let busy = queues.busy().clone();
            let swept = self.sweep(key, pending, &mut carried, (&busy, front));
            match queues.beside(swept).await {
                Ok(sweep) => sweeps.push(sweep),
                // Before any write of the cycle, whatever the sync (CLI-14).
                Err(error @ Error::AccountChanged { .. }) => {
                    self.record_pacing()?;
                    return Err(error);
                }
                Err(error) => self.failed(key, &error),
            }
            self.record_pacing()?;
        }

        // Every account is the one recorded: what proves a technique may write now.
        let front = until.front(self.clock.now(), self.config);
        queues.beside(self.prove_first(&mut sweeps, front)).await?;
        self.record_pacing()?;

        // Narrowing comes first of all the work: within the cycle that detected it, before
        // any read and any other write (ENG-7, ENG-61).
        let front = until.front(self.clock.now(), self.config);
        queues.beside(self.narrow_first(&mut sweeps, front)).await?;
        self.record_pacing()?;
        for sweep in &mut sweeps {
            for error in std::mem::take(&mut sweep.refused) {
                self.failed(&sweep.key, &error);
            }
        }
        // A sync all of whose destinations are refused gets nothing past its narrowings.
        sweeps.retain(|sweep| !sweep.is_refused());
        // Sweeps that took the cycle leave the rest a part of one, so that a slow forge
        // delays the work of the others and never starves it (ENG-23).
        let until = until.leaving_time(self.clock.now(), self.config);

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
            if self.stopping() {
                break;
            }
            let pending = pending.entry(sweep.key.clone()).or_default();
            let budget = self.budget_of(&sweep.source);
            let reading = self.read(&mut sweep, pending, &keep[&budget], until);
            match queues.beside(reading).await {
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

        // Nor does gradual work spend what another sync's changes wait for.
        let starved: BTreeSet<_> = read
            .iter()
            .filter(|sweep| sweep.budget_waits)
            .map(|sweep| self.budget_of(&sweep.source))
            .collect();
        for sweep in &mut read {
            sweep.budget_waits = starved.contains(&self.budget_of(&sweep.source));
        }
        let read: Vec<Rc<_>> = read.into_iter().map(Rc::new).collect();

        let from = |id: &DestinationId| {
            let pending = pending.get(&id.sync)?;
            pending.drain_from.get(&id.destination).cloned()
        };
        self.drain_all(read.clone(), from, until, queues).await?;
        self.gather_drains(pending, queues)?;
        for sweep in read {
            self.swept(&sweep, &pending[&sweep.key]);
        }
        // What every sync keeps waiting, swept this cycle or not.
        self.report.backlog = pending.values().map(Pending::len).sum();
        Ok(())
    }

    /// Takes in what the queues that ended did, and where each destination's next drain
    /// starts.
    fn gather_drains(
        &mut self,
        pending: &mut BTreeMap<String, Pending>,
        queues: &mut Queues<'a>,
    ) -> Result<(), Error> {
        self.gather(queues, |id, resume| {
            let from = &mut pending.entry(id.sync.clone()).or_default().drain_from;
            match resume {
                Some(repository) => from.insert(id.destination.clone(), repository),
                None => from.remove(&id.destination),
            };
        });
        self.record_pacing()
    }

    /// Lets the queues still at work finish the write each is at, once the daemon was asked
    /// to stop, and takes in what they did.
    pub(crate) async fn stop_queues(
        &mut self,
        pending: &mut BTreeMap<String, Pending>,
        queues: &mut Queues<'a>,
    ) -> Result<(), Error> {
        queues.finish_all().await;
        self.gather_drains(pending, queues)
    }

    /// Logs the end of a sync's sweep, with how long its oldest waiting work has waited (ADR
    /// 0016).
    fn swept(&self, sweep: &Sweep, pending: &Pending) {
        let age = pending
            .backlog
            .oldest()
            .map_or(SignedDuration::ZERO, |oldest| {
                self.clock.now().duration_since(oldest)
            });
        tracing::info!(
            sync = %sweep.key,
            repositories = sweep.detection.repositories.len(),
            backlog = pending.backlog.len(),
            backlog_age = %format!("{age:#}"),
            deletion_bound = %sweep.deletion_bound,
            "sweep done"
        );
    }

    /// The instance a sync's reads of its source would wait on past `end`, and until when.
    /// A destination's never hold the sync: its queue waits by itself (ENG-23).
    fn held_past(&self, key: &str, end: Timestamp) -> Option<(String, Timestamp)> {
        let credential = &self.config.syncs[key].source.credential;
        let instance = &self.config.credentials[credential].instance;
        let held = self.pacing.held_until(instance, credential)?;
        (held >= end).then(|| (instance.clone(), held))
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
        if self.waits() {
            tracing::info!(sync = %key, "what is left waits for the next cycle: {error}");
            return;
        }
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
