// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The neutralisation technique in use for each syntax on a destination's instance, in bodies
//! and in titles: a capability row of the instance's own, `neutralisation.<place>.<syntax>`,
//! whose value is the technique and whose reason is how it was proven, or why it is a fallback
//! (NEU-20, ST-16). Unlike the other rows, a proven one is there too. And the last proof of the
//! instance's scratch namespace (NEU-19).

use jiff::Timestamp;
use strait_sdk::protocol::{DeclaredTechnique, ScratchProof};

use super::Result;

/// A technique in use, as its row holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecordedTechnique {
    pub(crate) declared: DeclaredTechnique,
    /// The instance's version it was picked for: none when the probe couldn't read it.
    pub(crate) version: Option<String>,
}

/// The capability a technique's row names.
pub(crate) fn capability_of(declared: &DeclaredTechnique) -> String {
    let capability = strait_sdk::techniques::NEUTRALISATION;
    format!("{capability}.{}.{}", declared.place, declared.syntax)
}

/// The last proof of a scratch namespace, and what it stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecordedProof {
    pub(crate) namespace: String,
    /// The connector's version: another one may write a technique otherwise.
    pub(crate) connector: String,
    pub(crate) proof: ScratchProof,
    pub(crate) at: Timestamp,
}

pub(crate) trait TechniqueStore {
    /// The techniques in use on an instance: none before its first probe.
    fn techniques(&self, instance: &str) -> Result<Vec<RecordedTechnique>>;

    /// Records the techniques in use on an instance, in place of those it had. A row keeps its
    /// `since` as long as its technique and its reason stay.
    fn record_techniques(
        &mut self,
        instance: &str,
        techniques: &[RecordedTechnique],
        at: Timestamp,
    ) -> Result<()>;

    fn scratch_proof(&self, instance: &str) -> Result<Option<RecordedProof>>;

    /// Records the last proof of an instance's scratch namespace, or forgets it.
    fn record_scratch_proof(&mut self, instance: &str, proof: Option<&RecordedProof>)
    -> Result<()>;
}
