// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What a run says (KIT-5). A report lands in public logs, so it follows the process-log
//! content rules (CLI-31) by construction: a [`Reason`] is made of the kit's own words,
//! numbers, statuses and the protocol's closed lists, and no type here takes a text that a
//! forge answered or the run wrote.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{Outcome, Syntax, Technique, TextKind};

use crate::cases::CaseId;
use crate::stage::StageError;

/// Why a part of a case failed or was skipped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reason {
    what: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    facts: Vec<Fact>,
}

/// A detail a reason may give, each from a closed list or a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Fact {
    Status(u16),
    Outcome(&'static str),
    Kind(ObjectKind),
    Technique(Syntax, TextKind),
    Number(u64),
    /// A word of the kit's or of a connector's code.
    Word(&'static str),
}

impl Reason {
    pub fn new(what: &'static str) -> Reason {
        Reason {
            what,
            facts: Vec::new(),
        }
    }

    pub fn with(mut self, fact: Fact) -> Reason {
        self.facts.push(fact);
        self
    }
}

impl fmt::Display for Fact {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fact::Status(0) => f.write_str("no answer"),
            Fact::Status(status) => write!(f, "status {status}"),
            Fact::Outcome(outcome) => write!(f, "outcome {outcome}"),
            Fact::Kind(kind) => write!(f, "{kind}"),
            Fact::Technique(syntax, place) => write!(f, "{syntax} in a {place}"),
            Fact::Number(number) => write!(f, "{number}"),
            Fact::Word(word) => f.write_str(word),
        }
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.what)?;
        for (index, fact) in self.facts.iter().enumerate() {
            write!(f, "{}{fact}", if index == 0 { ": " } else { ", " })?;
        }
        Ok(())
    }
}

/// What kept a part from passing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Flaw {
    /// The forge or the connector did otherwise than the case has it.
    Failed(Reason),
    /// The part can't be shown on this instance: it is never counted as passed.
    Skipped(Reason),
}

impl Flaw {
    pub fn failed(what: &'static str) -> Flaw {
        Flaw::Failed(Reason::new(what))
    }

    pub fn skipped(what: &'static str) -> Flaw {
        Flaw::Skipped(Reason::new(what))
    }

    pub fn with(self, fact: Fact) -> Flaw {
        match self {
            Flaw::Failed(reason) => Flaw::Failed(reason.with(fact)),
            Flaw::Skipped(reason) => Flaw::Skipped(reason.with(fact)),
        }
    }
}

impl From<Outcome> for Flaw {
    fn from(outcome: Outcome) -> Flaw {
        Flaw::failed("an operation the case makes failed").with(Fact::Outcome(outcome.name()))
    }
}

impl From<StageError> for Flaw {
    fn from(error: StageError) -> Flaw {
        match error {
            StageError::Unsupported(what) => {
                Flaw::skipped("the kit can't show it on this instance").with(Fact::Word(what))
            }
            StageError::Failed(what, status) => Flaw::failed("the kit's own request failed")
                .with(Fact::Word(what))
                .with(Fact::Status(status)),
        }
    }
}

/// A part's result.
pub type Checked = Result<(), Flaw>;

/// Passes where `holds`, and fails saying `otherwise` where not.
pub fn ensure(holds: bool, otherwise: &'static str) -> Checked {
    if holds {
        Ok(())
    } else {
        Err(Flaw::failed(otherwise))
    }
}

/// One part of a case, named, with its result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Part {
    pub name: &'static str,
    pub result: Verdict,
}

impl Part {
    pub fn passed(&self) -> bool {
        self.result == Verdict::Pass
    }
}

/// A result, with its reason where it isn't a pass (KIT-5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Fail(Reason),
    Skipped(Reason),
}

impl From<Checked> for Verdict {
    fn from(checked: Checked) -> Verdict {
        match checked {
            Ok(()) => Verdict::Pass,
            Err(Flaw::Failed(reason)) => Verdict::Fail(reason),
            Err(Flaw::Skipped(reason)) => Verdict::Skipped(reason),
        }
    }
}

/// The parts of a case, as it makes them.
#[derive(Debug, Default)]
pub struct Parts(Vec<Part>);

impl Parts {
    pub fn add(&mut self, name: &'static str, checked: Checked) {
        self.0.push(Part {
            name,
            result: checked.into(),
        });
    }

    /// A part whose value the rest of the case needs: none ends it there.
    pub fn needs<T>(&mut self, name: &'static str, found: Result<T, Flaw>) -> Option<T> {
        match found {
            Ok(value) => Some(value),
            Err(flaw) => {
                self.add(name, Err(flaw));
                None
            }
        }
    }
}

/// A case's result and its parts'.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CaseReport {
    pub case: CaseId,
    pub parts: Vec<Part>,
}

impl CaseReport {
    pub(crate) fn new(case: CaseId, parts: Parts) -> CaseReport {
        CaseReport {
            case,
            parts: parts.0,
        }
    }

    /// The case's own result: failed where one part is, passed where one is and none failed,
    /// and skipped where every part is.
    pub fn result(&self) -> CaseResult {
        let holds = |of: fn(&Verdict) -> bool| self.parts.iter().any(|part| of(&part.result));
        if holds(|verdict| matches!(verdict, Verdict::Fail(_))) {
            CaseResult::Fail
        } else if holds(|verdict| matches!(verdict, Verdict::Pass)) {
            CaseResult::Pass
        } else {
            CaseResult::Skipped
        }
    }
}

/// How a case ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseResult {
    Pass,
    Fail,
    Skipped,
}

/// A header an instance announced a route's end with, by the route's template (PROTO-22).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Announced {
    pub route: String,
    pub header: &'static str,
    /// The date it gives, or that it gives none the kit reads.
    pub value: String,
}

/// What became of one technique on one instance, as a run records it for the table (KIT-4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proof {
    pub syntax: Syntax,
    pub place: TextKind,
    /// The technique in use: the connector's own where it holds, its fallback where not.
    pub technique: Technique,
    pub holds: bool,
}

/// What the table takes from a run against one instance (KIT-4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recorded {
    /// The connector, by its manifest's id.
    pub connector: String,
    /// The release line of the version the instance reports.
    pub line: String,
    /// Whether every body rendered as the same text stored (KIT-C10).
    pub renders_as_stored: bool,
    pub techniques: Vec<Proof>,
}

/// What one run of the kit against one instance found.
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    /// The connector, by its manifest's id, and its version.
    pub connector: String,
    pub connector_version: String,
    /// The version the instance reports, where it is one: digits, dots and the like.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub cases: Vec<CaseReport>,
    pub announced: BTreeSet<Announced>,
    /// What the run records for the table, where the instance's line is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorded: Option<Recorded>,
    /// How many repositories an earlier run had left, which this one deleted first (KIT-16).
    pub left_by_earlier_runs: usize,
    /// What kept the kit from deleting what it, or an earlier run, had made.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cleaning: Option<Reason>,
}

impl Report {
    pub fn case(&self, case: CaseId) -> Option<&CaseReport> {
        self.cases.iter().find(|held| held.case == case)
    }

    /// The cases that ended so.
    pub fn ended(&self, result: CaseResult) -> Vec<CaseId> {
        let ended = self.cases.iter().filter(|case| case.result() == result);
        ended.map(|case| case.case).collect()
    }

    /// Whether nothing failed: a skipped part is no failure, and never shown as a pass.
    pub fn passed(&self) -> bool {
        self.ended(CaseResult::Fail).is_empty() && self.cleaning.is_none()
    }
}

/// A version as a report shows one: what an instance answers, but only where it is made as a
/// version is.
pub(crate) fn shown_version(version: &str) -> Option<String> {
    let made = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+');
    (version.len() <= 64 && version.chars().all(made)).then(|| version.to_string())
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.connector, self.connector_version)?;
        match &self.version {
            Some(version) => writeln!(f, " against version {version}")?,
            None => writeln!(f, " against an instance that reports no version")?,
        }
        for case in &self.cases {
            let result = match case.result() {
                CaseResult::Pass => "pass",
                CaseResult::Fail => "FAIL",
                CaseResult::Skipped => "skipped",
            };
            writeln!(f, "{} {result}", case.case)?;
            for part in &case.parts {
                match &part.result {
                    Verdict::Pass => {}
                    Verdict::Fail(reason) => writeln!(f, "  FAIL {}: {reason}", part.name)?,
                    Verdict::Skipped(reason) => {
                        writeln!(f, "  skipped, unproven: {}: {reason}", part.name)?
                    }
                }
            }
        }
        for announced in &self.announced {
            let Announced {
                route,
                header,
                value,
            } = announced;
            writeln!(f, "{header} on {route}: {value}")?;
        }
        if self.left_by_earlier_runs > 0 {
            let left = self.left_by_earlier_runs;
            writeln!(f, "deleted {left} repositories an earlier run left")?;
        }
        if let Some(reason) = &self.cleaning {
            writeln!(f, "not everything the kit made is deleted: {reason}")?;
        }
        Ok(())
    }
}
