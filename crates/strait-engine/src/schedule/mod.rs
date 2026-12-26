// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The scheduler (ADR 0008, "The scheduler"): work waits in a backlog, one task per object,
//! and runs in priority order within what the budgets hold (ENG-7 to ENG-9); estimates are
//! corrected on actuals (ENG-6); scheduled work falls due at its cadence (ENG-10).
//!
//! Polling only: no hint source feeds the backlog (SCOPE-7).

pub(crate) mod backlog;
pub(crate) mod cadence;
pub(crate) mod ledger;

pub(crate) use backlog::{Backlog, Class, Task};
pub use cadence::DeletionBound;
pub(crate) use cadence::Slot;
pub use ledger::{Costs, PassCost};
pub(crate) use ledger::{Ledger, PassKind};
