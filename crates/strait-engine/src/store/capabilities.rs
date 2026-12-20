// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Capability rows: what an outcome showed a scope can't do, kept across runs (ST-16). The
//! only one recorded yet is the widening a destination drops (FJ-18).

use jiff::Timestamp;

use super::Result;

pub(crate) trait CapabilityStore {
    /// Whether a capability of a scope is downgraded (ST-16).
    fn downgraded(&self, scope: &str, capability: &str) -> Result<bool>;
    /// Downgrades a capability of a scope for an outcome's `reason`, from `since`; whether
    /// it was not downgraded already, which is when the loss is recorded (ADR 0014).
    fn downgrade(
        &mut self,
        scope: &str,
        capability: &str,
        reason: &str,
        since: Timestamp,
    ) -> Result<bool>;
}
