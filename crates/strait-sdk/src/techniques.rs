// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Neutralisation techniques: which one a destination uses for each syntax, and how it was
//! proven (NEU-15 to NEU-20).
//!
//! A connector states the technique it has for each syntax, in bodies and in titles, as
//! [`Candidate`]s, ships what the conformance kit proved of them as [`KitProofs`], and
//! implements [`Prover`] for the requests a proof takes on its forge. [`probe`] then answers
//! `probe_techniques`. The first of these that covers a candidate wins:
//!
//! 1. the destination's render endpoint shows a body technique holding, on a release line where
//!    the kit proved that the endpoint renders as storage does (NEU-16). One it shows failing
//!    there is never used, whatever else says it holds;
//! 2. the table of proven versions lists it (NEU-17);
//! 3. the scratch namespace, when one is configured, shows it stored and rendered (NEU-19).
//!
//! Anything else takes its fallback, which works by construction (NEU-18).
//!
//! A proof reads what the forge renders of a [`Sheet`]: each syntax as `compose` writes it,
//! between markers.

mod sheet;

use std::collections::BTreeMap;

use async_trait::async_trait;

use crate::protocol::{
    DeclaredTechnique, Outcome, ProbeTechniques, ProbedTechniques, RepositoryPath, ScratchFailure,
    ScratchProof, Syntax, SyntaxPlace, Technique, TechniqueReason, TextKind,
};

pub use sheet::{Evidence, Sample, Sheet};

/// The capability the techniques in use are, which varies at the instance: the engine records it
/// syntax by syntax (NEU-20), and a destination's manifest names it (PROTO-30).
pub const NEUTRALISATION: &str = "neutralisation";

/// The technique a connector has for a syntax in one place, and what it writes instead where
/// nothing proves it (NEU-18).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate {
    pub syntax: Syntax,
    pub place: TextKind,
    pub technique: Technique,
    pub fallback: Technique,
}

/// What the conformance kit proved of a connector's techniques, as its release ships it. A line
/// enters either list only from a passing run of the kit against an instance on it (KIT-4).
#[derive(Debug, Clone, Copy, Default)]
pub struct KitProofs {
    /// The release lines on which the render endpoint renders as storage does (NEU-16).
    pub rendering: &'static [&'static str],
    /// The proven-versions table (NEU-17).
    pub techniques: &'static [ProvenTechnique],
}

/// A line of the proven-versions table: the release lines one technique was proven on.
#[derive(Debug, Clone, Copy)]
pub struct ProvenTechnique {
    pub syntax: Syntax,
    pub place: TextKind,
    pub technique: Technique,
    pub lines: &'static [&'static str],
}

impl KitProofs {
    fn renders_as_stored(&self, line: &str) -> bool {
        self.rendering.contains(&line)
    }

    fn lists(&self, candidate: &Candidate, line: &str) -> bool {
        self.techniques.iter().any(|proven| {
            proven.syntax == candidate.syntax
                && proven.place == candidate.place
                && proven.technique == candidate.technique
                && proven.lines.contains(&line)
        })
    }
}

/// The repository a scratch namespace gets, where each proof is an issue (NEU-19).
pub const SCRATCH: &str = "strait-scratch";

/// Whether each technique a forge was shown held there.
pub type Shown = BTreeMap<(Syntax, TextKind), bool>;

/// What a proof takes of a connector: its techniques, and the requests that show them.
#[async_trait]
pub trait Prover: Sync {
    /// The connector's techniques, one per syntax and place.
    fn candidates(&self) -> Vec<Candidate>;

    /// The release line of a version the instance reports, as [`KitProofs`] names it.
    fn line(&self, version: &str) -> Option<String>;

    /// What the render endpoint, asked inside `replica`, makes of the body techniques. It
    /// writes nothing. None when the endpoint isn't there to ask.
    async fn render(&self, replica: &RepositoryPath) -> Result<Option<Shown>, Outcome>;

    /// What becomes of the techniques, stored in the scratch namespace. The one place of the
    /// probe that writes, and it writes nowhere else (NEU-19). Once a proof is stored, whatever
    /// keeps it from being read is [`ScratchFailure::Unreadable`]: a probe that failed instead
    /// would run again, and store another.
    async fn scratch(&self, namespace: &str) -> Result<Result<Shown, ScratchFailure>, Outcome>;
}

/// What the render endpoint said.
enum Rendered {
    /// The kit proved nothing of it on this line: it isn't asked.
    Unproven,
    /// It could have proven the body techniques, and wasn't there to ask.
    Unreached,
    Shown(Shown),
}

/// Answers `probe_techniques` for a connector: the technique in use for each of its syntaxes,
/// and the scratch namespace's proof that stands, when one was needed.
pub async fn probe(
    prover: &impl Prover,
    kit: &KitProofs,
    arguments: ProbeTechniques,
) -> Result<ProbedTechniques, Outcome> {
    let candidates = prover.candidates();
    let Some(version) = arguments.version else {
        // Nothing is known of an instance whose version wasn't read, nor written on it.
        return Ok(ProbedTechniques {
            techniques: candidates
                .iter()
                .map(|candidate| fallback(candidate, TechniqueReason::UnprovenVersion))
                .collect(),
            scratch: arguments.scratch.and_then(|scratch| scratch.last),
        });
    };
    let line = prover.line(&version);
    let line = line.as_deref();
    let rendered = match (&arguments.replica, line) {
        (Some(replica), Some(line)) if kit.renders_as_stored(line) => {
            let shown = prover.render(replica).await?;
            shown.map_or(Rendered::Unreached, Rendered::Shown)
        }
        (None, Some(line)) if kit.renders_as_stored(line) => Rendered::Unreached,
        _ => Rendered::Unproven,
    };
    let without = |candidate: &Candidate| proven(candidate, kit, line, &rendered, None);
    let needed = candidates.iter().any(|candidate| {
        without(candidate).is_none()
            && !matches!(&rendered, Rendered::Shown(shown) if shown.contains_key(&key(candidate)))
    });
    let scratch = match arguments.scratch.filter(|_| needed) {
        Some(scratch) => Some(match scratch.last.filter(|last| last.version == version) {
            Some(last) => last,
            None => {
                let shown = prover.scratch(&scratch.namespace).await?;
                scratch_proof(version, &candidates, shown)
            }
        }),
        None => None,
    };
    let techniques = candidates.iter().map(|candidate| {
        let proven = proven(candidate, kit, line, &rendered, scratch.as_ref());
        proven.map_or_else(
            || fallback(candidate, unproven(candidate, &rendered)),
            |reason| declared(candidate, candidate.technique, reason),
        )
    });
    Ok(ProbedTechniques {
        techniques: techniques.collect(),
        scratch,
    })
}

fn key(candidate: &Candidate) -> (Syntax, TextKind) {
    (candidate.syntax, candidate.place)
}

fn declared(
    candidate: &Candidate,
    technique: Technique,
    reason: TechniqueReason,
) -> DeclaredTechnique {
    DeclaredTechnique {
        syntax: candidate.syntax,
        place: candidate.place,
        technique,
        reason,
    }
}

fn fallback(candidate: &Candidate, reason: TechniqueReason) -> DeclaredTechnique {
    declared(candidate, candidate.fallback, reason)
}

/// What proves `candidate`, if anything does.
fn proven(
    candidate: &Candidate,
    kit: &KitProofs,
    line: Option<&str>,
    rendered: &Rendered,
    scratch: Option<&ScratchProof>,
) -> Option<TechniqueReason> {
    if let Rendered::Shown(shown) = rendered
        && let Some(held) = shown.get(&key(candidate))
    {
        return held.then_some(TechniqueReason::RenderEndpoint);
    }
    if line.is_some_and(|line| kit.lists(candidate, line)) {
        return Some(TechniqueReason::VersionTable);
    }
    let place = SyntaxPlace {
        syntax: candidate.syntax,
        place: candidate.place,
    };
    let stored = scratch.is_some_and(|scratch| scratch.proven.contains(&place));
    stored.then_some(TechniqueReason::Scratch)
}

/// Why nothing proves `candidate`: no render endpoint proves a title or a quick action, so its
/// absence is no reason for those (NEU-17).
fn unproven(candidate: &Candidate, rendered: &Rendered) -> TechniqueReason {
    let renders = candidate.place == TextKind::Body && candidate.syntax != Syntax::QuickAction;
    match rendered {
        Rendered::Unreached if renders => TechniqueReason::NoRenderEndpoint,
        _ => TechniqueReason::UnprovenVersion,
    }
}

fn scratch_proof(
    version: String,
    candidates: &[Candidate],
    shown: Result<Shown, ScratchFailure>,
) -> ScratchProof {
    let (shown, failure) = match shown {
        Ok(shown) => (shown, None),
        Err(failure) => (Shown::new(), Some(failure)),
    };
    let held = |candidate: &&Candidate| shown.get(&key(candidate)) == Some(&true);
    let proven: Vec<SyntaxPlace> = candidates
        .iter()
        .filter(held)
        .map(|candidate| SyntaxPlace {
            syntax: candidate.syntax,
            place: candidate.place,
        })
        .collect();
    let all = proven.len() == candidates.len();
    ScratchProof {
        version,
        failure: failure.or((!all).then_some(ScratchFailure::Unproven)),
        proven,
    }
}

/// What a refused request of [`Prover::render`] says: that the endpoint isn't there to ask.
/// One the forge failed to answer says nothing: it fails the probe, which runs again.
pub fn unreached(outcome: Outcome) -> Result<Option<Shown>, Outcome> {
    match outcome {
        Outcome::Unavailable | Outcome::RateLimited { .. } => Err(outcome),
        _ => Ok(None),
    }
}

/// What a refused request of [`Prover::scratch`] says, up to the one that stores the proof. One
/// the forge failed to answer says nothing: it fails the probe, which runs again. One it fails on
/// alone is refused, as an object set aside for that is: the destination takes the rest with the
/// fallbacks, until the proof is tried again.
pub fn scratch_failure<T>(outcome: Outcome) -> Result<Result<T, ScratchFailure>, Outcome> {
    match outcome {
        Outcome::Unavailable | Outcome::RateLimited { .. } => Err(outcome),
        Outcome::NotFound => Ok(Err(ScratchFailure::NotFound)),
        Outcome::NoAccess | Outcome::Refused { .. } => Ok(Err(ScratchFailure::NoAccess)),
        Outcome::UnreadableResponse { .. } => Ok(Err(ScratchFailure::Unreadable)),
        _ => Ok(Err(ScratchFailure::Refused)),
    }
}

/// The techniques in use, as `compose` looks them up.
#[derive(Debug, Clone, Default)]
pub struct InUse(BTreeMap<(Syntax, TextKind), Technique>);

impl InUse {
    /// Those of `declared` that something proves: any other syntax takes its fallback.
    pub fn proven(declared: &[DeclaredTechnique]) -> InUse {
        let proven = declared.iter().filter(|declared| is_proof(declared.reason));
        InUse(
            proven
                .map(|declared| ((declared.syntax, declared.place), declared.technique))
                .collect(),
        )
    }

    /// Every one of `candidates`, proven or not: what a proof writes.
    pub fn every(candidates: &[Candidate]) -> InUse {
        InUse(
            candidates
                .iter()
                .map(|candidate| (key(candidate), candidate.technique))
                .collect(),
        )
    }

    /// Whether `technique` is proven for `syntax` in `place`.
    pub fn holds(&self, syntax: Syntax, place: TextKind, technique: Technique) -> bool {
        self.0.get(&(syntax, place)) == Some(&technique)
    }
}

/// Whether a technique with this reason was proven, and isn't a fallback (NEU-20).
pub fn is_proof(reason: TechniqueReason) -> bool {
    match reason {
        TechniqueReason::RenderEndpoint
        | TechniqueReason::VersionTable
        | TechniqueReason::Scratch => true,
        TechniqueReason::UnprovenVersion | TechniqueReason::NoRenderEndpoint => false,
    }
}

#[cfg(test)]
mod tests;
