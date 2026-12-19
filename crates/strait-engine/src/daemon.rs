// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `strait run`, the daemon: every cycle it sweeps each sync's source, works the backlog
//! the sweeps built in priority order, then drains the destinations, until the cycle's end
//! (ENG-7 to ENG-9).
//! `strait run --once` is one cycle with no end: it sweeps, works everything the sweep
//! found and the scheduled work that is due, drains, and returns (CLI-15).
//!
//! Polling only: nothing but the sweep tells the daemon what changed (SCOPE-7).

use std::collections::BTreeMap;
use std::convert::Infallible;

use jiff::Timestamp;

use crate::config::Config;
use crate::pacing::Pacing;
use crate::registry::Registry;
use crate::replicate::{Pending, Report, Run, Until};
use crate::{DataDir, Error};

/// The daemon: the open state, and each sync's backlog, which lasts as long as it runs.
pub struct Daemon<'a> {
    run: Run<'a>,
    pending: BTreeMap<String, Pending>,
    /// When the next cycle starts; the first starts at once.
    next: Option<Timestamp>,
    /// How many cycles ran, which turns the order of the syncs.
    cycles: usize,
}

impl<'a> Daemon<'a> {
    /// Checks Git and opens the state and the sync log, as every run does.
    pub async fn open(
        config: &'a Config,
        data: &DataDir,
        registry: &'a Registry,
        pacing: &'a Pacing,
    ) -> Result<Daemon<'a>, Error> {
        Ok(Daemon {
            run: Run::open(config, data, registry, pacing).await?,
            pending: BTreeMap::new(),
            next: None,
            cycles: 0,
        })
    }

    /// Waits for the next cycle's start, then runs it until its end, `cycle` after its
    /// start. Reading never stretches a cycle: a read that doesn't fit waits in the backlog
    /// for the next, which starts on time (ENG-9). Two things can hold a cycle past its end,
    /// and the next then starts at once: a pass larger than a cycle's budget, which runs
    /// once its budget is as free as it gets, and the drain of the repository being written
    /// to at the cycle's end, which runs to its end.
    pub async fn next_cycle(&mut self) -> Result<Report, Error> {
        let clock = self.run.clock;
        let cycle = self.run.config.cycle();
        let start = match self.next {
            Some(start) => {
                clock.sleep_until(start).await;
                // Woken late, as after the host slept, the cycles start again from now.
                let now = clock.now();
                if now.duration_since(start) > cycle / 2 {
                    now
                } else {
                    start
                }
            }
            None => clock.now(),
        };
        let end = start + cycle;
        let report = self.cycle(Until::Deadline(end)).await?;
        self.next = Some(end.max(clock.now()));
        Ok(report)
    }

    /// Runs cycles, each logged as it ends, until an error of the state stops it. A sync
    /// that fails fails its cycle only. The caller stops the daemon by dropping it.
    pub async fn run(&mut self) -> Result<Infallible, Error> {
        loop {
            let report = self.next_cycle().await?;
            log(&report, "cycle done");
        }
    }

    /// One cycle: every sync swept, its backlog worked and its destinations drained as far
    /// as `until` lets them go. Each cycle starts with the next sync, so that no sync's
    /// work always waits for the others' within a budget they share.
    async fn cycle(&mut self, until: Until) -> Result<Report, Error> {
        let config: &Config = self.run.config;
        let mut order: Vec<&str> = config.syncs.keys().map(String::as_str).collect();
        if !order.is_empty() {
            let turn = self.cycles % order.len();
            order.rotate_left(turn);
        }
        self.cycles += 1;
        self.run.cycle(&order, &mut self.pending, until).await?;
        Ok(std::mem::take(&mut self.run.report))
    }
}

/// Sweeps every sync once, works everything its sweep found and the scheduled work that is
/// due, and drains its write queues, every request paced by `pacing` and the time read
/// from its clock (CLI-15).
pub async fn run_once(
    config: &Config,
    data: &DataDir,
    registry: &Registry,
    pacing: &Pacing,
) -> Result<Report, Error> {
    let mut daemon = Daemon::open(config, data, registry, pacing).await?;
    daemon.cycle(Until::Done).await
}

/// Logs what a run or a cycle did.
pub fn log(report: &Report, message: &str) {
    tracing::info!(
        repositories = report.repositories,
        provisioned = report.provisioned,
        not_provisioned = report.not_provisioned,
        refs_pushed = report.refs_pushed,
        refs_deleted = report.refs_deleted,
        refs_refused = report.refs_refused,
        corrections = report.corrections,
        tips_pruned = report.tips_pruned,
        backlog = report.backlog,
        failures = report.failures,
        "{message}"
    );
}
