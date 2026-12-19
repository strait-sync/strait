// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What the scheduler keeps across runs: when each scheduled slot is next due, and when each
//! sync last completed a sweep (ST-18).

use jiff::Timestamp;

use super::Result;

pub(crate) trait ScheduleStore {
    /// When a slot is next due for a scope of an instance, if it ever ran there: what lets
    /// `run --once` from cron honour the cadences (ST-18, ENG-10).
    fn due(&self, instance: &str, scope: &str, slot: &str) -> Result<Option<Timestamp>>;
    fn set_due(&mut self, instance: &str, scope: &str, slot: &str, due: Timestamp) -> Result<()>;

    /// Records when a sync last completed a sweep (ST-18).
    fn record_sweep(&mut self, sync: &str, at: Timestamp) -> Result<()>;
}
