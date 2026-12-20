// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What selection and visibility keep across runs: when each destination first swept,
//! which `auto_join` measures a new repository from; the repositories no destination of a
//! sync selects, which it doesn't read (ENG-58); and capability rows (ST-16).

use jiff::Timestamp;
use strait_sdk::model::Origin;

use super::{DestinationId, Result};

pub(crate) trait SelectionStore {
    /// When the destination first swept, if it ever did.
    fn joined(&self, destination: &DestinationId) -> Result<Option<Timestamp>>;
    /// Records that the destination swept at `at`, unless it did before.
    fn record_joined(&mut self, destination: &DestinationId, at: Timestamp) -> Result<()>;

    /// Records that no destination of `sync` selects `repository`, from `since` unless it
    /// was so already: the sync doesn't read it.
    fn set_unread(&mut self, sync: &str, repository: &Origin, since: Timestamp) -> Result<()>;
    /// Forgets that no destination of `sync` selected `repository`; whether it was so, which
    /// the sync's reads then catch up on.
    fn clear_unread(&mut self, sync: &str, repository: &Origin) -> Result<bool>;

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
