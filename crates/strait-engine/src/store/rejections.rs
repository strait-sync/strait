// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Rejection records (ST-8, ADR 0015): what a destination refused a copy with, and the keys
//! it was refused at, a change of any of which retries it. They sit beside the copy's
//! status, since a rejection can hit a create, which has no copy yet, as well as an update.
//! Never the forge's message, nor the refused text. Beside them, how many times in a row
//! each copy got `unavailable` from a forge that answers (ENG-14).

use std::collections::BTreeMap;

use jiff::Timestamp;
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::Outcome;

use super::{DestinationId, Result};

/// What a refusal depends on: the copy is retried once any of them changes (ENG-78).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Keys {
    pub(crate) source_fingerprint: String,
    pub(crate) rendering_version: u64,
    /// The destination connector's.
    pub(crate) connector_version: String,
    /// The hash of the last probe result of each capability scope that holds the copy;
    /// none for a scope known without a probe.
    pub(crate) probes: BTreeMap<String, Option<String>>,
    /// The hash of the destination's section of the configuration.
    pub(crate) config: String,
}

impl Keys {
    /// Whether nothing a refusal at these keys depended on differs in `now`. A scope is
    /// compared once a probe has read it both times: a first probe is no change.
    pub(crate) fn unchanged(&self, now: &Keys) -> bool {
        self.source_fingerprint == now.source_fingerprint
            && self.rendering_version == now.rendering_version
            && self.connector_version == now.connector_version
            && self.config == now.config
            && now
                .probes
                .iter()
                .all(|(scope, hash)| match (self.probes.get(scope), hash) {
                    (Some(Some(then)), Some(hash)) => then == hash,
                    _ => true,
                })
    }
}

/// [`Outcome::Incomplete`]'s name.
const INCOMPLETE: &str = "incomplete";

/// One rejected copy, by its source object, on one destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rejection {
    pub(crate) origin: Origin,
    /// The outcome's kind, such as `validation`, and the field it named.
    pub(crate) outcome: String,
    pub(crate) field: Option<String>,
    pub(crate) keys: Keys,
    /// When it was first refused, and last.
    pub(crate) first: Timestamp,
    pub(crate) last: Timestamp,
    /// For an issue with no copy: whether the stub that would keep its number was refused
    /// too, so that the numbers after it shift (ENG-81).
    pub(crate) stub_refused: bool,
}

impl Rejection {
    /// Whether it was set aside for getting `unavailable` from a forge that answers: nothing
    /// else would find that fixed, so its age retries it too (ENG-14).
    pub(crate) fn is_poison(&self) -> bool {
        self.outcome == Outcome::Unavailable.name()
    }

    /// Whether the source gave what it holds of the object in part only: for an attachment,
    /// not its bytes, which it may give through another body that embeds it (GH-37).
    pub(crate) fn is_incomplete(&self) -> bool {
        self.outcome == INCOMPLETE
    }
}

pub(crate) trait RejectionStore {
    /// The rejected copies of a repository's objects of `kind` on a destination, by their
    /// source key.
    fn rejections(
        &self,
        repository: &Origin,
        kind: ObjectKind,
        destination: &DestinationId,
    ) -> Result<BTreeMap<String, Rejection>>;

    /// Every rejected copy on a destination, with the key of its repository.
    fn rejected_on(&self, destination: &DestinationId) -> Result<Vec<(String, Rejection)>>;

    /// A copy's rejection record, if it is rejected.
    fn rejection(&self, origin: &Origin, destination: &DestinationId) -> Result<Option<Rejection>>;

    /// Records a rejection of an object of `repository`, in place of the copy's earlier one
    /// if there is one, and forgets how many times it got `unavailable`.
    fn reject(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        rejection: &Rejection,
    ) -> Result<()>;

    /// Deletes a copy's rejection record.
    fn clear_rejection(&mut self, origin: &Origin, destination: &DestinationId) -> Result<()>;

    /// Counts one more `unavailable` in a row for a copy, and returns how many that makes.
    fn count_unavailable(&mut self, origin: &Origin, destination: &DestinationId) -> Result<u64>;

    /// Forgets how many times a copy got `unavailable`: it got something else.
    fn forget_unavailable(&mut self, origin: &Origin, destination: &DestinationId) -> Result<()>;
}
