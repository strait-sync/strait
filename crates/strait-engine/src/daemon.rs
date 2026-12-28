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

use jiff::Timestamp;

use crate::config::Config;
use crate::pacing::Pacing;
use crate::registry::Registry;
use crate::replicate::{Pending, Queues, Report, Run, Until};
use crate::stop::Stop;
use crate::{DataDir, Error};

/// The daemon: the open state, and each sync's backlog, which lasts as long as it runs.
pub struct Daemon<'a> {
    run: Run<'a>,
    pending: BTreeMap<String, Pending>,
    /// The destinations' queues still at a write an earlier cycle started.
    queues: Queues<'a>,
    /// When the next cycle starts; the first starts at once.
    next: Option<Timestamp>,
    /// How many cycles ran, which turns the order of the syncs.
    cycles: usize,
}

impl<'a> Daemon<'a> {
    /// Checks Git and opens the state and the sync log, as every run does. `stop` stops
    /// the daemon between two writes.
    pub async fn open(
        config: &'a Config,
        data: &DataDir,
        registry: &'a Registry,
        pacing: &'a Pacing,
        stop: &Stop,
    ) -> Result<Daemon<'a>, Error> {
        let mut run = Run::open(config, data, registry, pacing).await?;
        run.stop = stop.clone();
        Ok(Daemon {
            run,
            pending: BTreeMap::new(),
            queues: Queues::default(),
            next: None,
            cycles: 0,
        })
    }

    /// Waits for the next cycle's start, then runs it until its end, `cycle` after its
    /// start. Reading never stretches a cycle: a read that doesn't fit waits in the backlog
    /// for the next, which starts on time (ENG-9). Each destination's queue ends between two
    /// writes at the cycle's end, and sends no request its budget would hold past it
    /// (ENG-23). Two things can hold a cycle past its end, and the next then starts at once:
    /// a pass larger than a cycle's budget, which runs once its budget is as free as it
    /// gets, and the writes under way at the cycle's end, for a tenth of a cycle at most;
    /// one that takes longer goes on beside the next cycles, which leave its destination
    /// to it.
    pub async fn next_cycle(&mut self) -> Result<Report, Error> {
        let start = self.wait().await;
        self.cycle_from(start).await
    }

    /// Runs cycles, each logged as it ends, until a stop: the cycle under way ends between
    /// two writes, and the wait for the next ends at once. A sync that fails fails its
    /// cycle only; a credential that resolves to another account stops the daemon, before
    /// the cycle that finds it writes anything (CLI-14), as an error of the state does.
    pub async fn run(&mut self) -> Result<(), Error> {
        let stop = self.run.stop.clone();
        loop {
            let start = tokio::select! {
                () = stop.stopped() => return self.finish().await,
                start = self.wait() => start,
            };
            let report = match self.cycle_from(start).await {
                // What the earlier cycles' queues are writing ends as on any stop.
                Err(error @ Error::AccountChanged { .. }) => {
                    stop.stop();
                    self.finish().await?;
                    return Err(error);
                }
                report => report?,
            };
            log(&report, "cycle done");
            if stop.is_stopped() {
                return self.finish().await;
            }
        }
    }

    /// Lets the queues still at work finish the write each is at.
    async fn finish(&mut self) -> Result<(), Error> {
        self.run
            .stop_queues(&mut self.pending, &mut self.queues)
            .await
    }

    /// Waits for the next cycle's start, and returns it.
    async fn wait(&mut self) -> Timestamp {
        let clock = self.run.clock;
        let Some(start) = self.next else {
            return clock.now();
        };
        self.queues.beside(clock.sleep_until(start)).await;
        // Woken late, as after the host slept, the cycles start again from now.
        let now = clock.now();
        if now.duration_since(start) > self.run.config.cycle() / 2 {
            now
        } else {
            start
        }
    }

    /// Runs the cycle starting at `start` until its end.
    async fn cycle_from(&mut self, start: Timestamp) -> Result<Report, Error> {
        let end = start + self.run.config.cycle();
        let report = self.cycle(Until::Deadline(end)).await?;
        self.next = Some(end.max(self.run.clock.now()));
        Ok(report)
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
        self.run
            .cycle(&order, &mut self.pending, until, &mut self.queues)
            .await?;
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
    let mut daemon = Daemon::open(config, data, registry, pacing, &Stop::default()).await?;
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
        refs_behind = report.refs_behind,
        lfs_waiting = report.lfs_waiting,
        lfs_missing = report.lfs_missing,
        lfs_downloaded = report.lfs_downloaded,
        not_selected = report.not_selected,
        waiting = report.waiting,
        capped = report.capped,
        narrowed = report.narrowed,
        widened = report.widened,
        stopped = report.stopped,
        resumed = report.resumed,
        renamed = report.renamed,
        archived = report.archived,
        unarchived = report.unarchived,
        halted = report.halted,
        orphaned = report.orphaned,
        recovered = report.recovered,
        actors_renamed = report.actors_renamed,
        actors_ghosted = report.actors_ghosted,
        backlog = report.backlog,
        rejected = report.rejected,
        failures = report.failures,
        "{message}"
    );
}
