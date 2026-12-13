// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What paces requests across runs: the runs of unreadable responses and of transient
//! failures, and what each budget spent (ENG-13, ENG-88, ST-18).

use std::collections::BTreeMap;

use jiff::Timestamp;

use super::Result;
use crate::pacing::budget::Saved;

pub(crate) trait PacingStore {
    /// When the instance's current run of responses its connector can't read started, if
    /// one is going on (ENG-88).
    fn unreadable_since(&self, instance: &str) -> Result<Option<Timestamp>>;
    /// Records an unreadable response: it starts a run, or continues the current one.
    fn record_unreadable(&mut self, instance: &str, at: Timestamp) -> Result<()>;
    /// Ends the instance's run of unreadable responses: an operation on it succeeded.
    fn clear_unreadable(&mut self, instance: &str) -> Result<()>;

    /// When each instance origin's current run of transient failures started, by the
    /// origin's ASCII serialization (ST-18, ENG-13).
    fn failure_starts(&self) -> Result<BTreeMap<String, Timestamp>>;
    /// Replaces the recorded starts: an origin left out has no run of failures going on.
    fn record_failure_starts(&mut self, starts: &BTreeMap<String, Timestamp>) -> Result<()>;

    /// What each budget spent in its current windows, and the account each credential was
    /// last probed as (ST-18, ENG-1).
    fn budgets(&self) -> Result<Saved>;
    /// Replaces what the state holds of the budgets.
    fn record_budgets(&mut self, saved: &Saved) -> Result<()>;
}
