// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What selection keeps across runs: when each destination first swept, which `auto_join`
//! measures a new repository from, and the repositories no destination of a sync selects,
//! which it doesn't read (ENG-58).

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
    /// Whether `sync` didn't read `repository` for a while: its reads then catch up on what
    /// the source did meanwhile, until they landed.
    fn is_unread(&self, sync: &str, repository: &Origin) -> Result<bool>;
    /// Forgets that no destination of `sync` selected `repository`, once its catch-up
    /// landed; whether it was so.
    fn clear_unread(&mut self, sync: &str, repository: &Origin) -> Result<bool>;
}
