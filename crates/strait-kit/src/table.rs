// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The proven-versions table (KIT-4): which technique is proven on which release line, for a
//! connector's release to ship in its code as its [`KitProofs`](strait_sdk::techniques::KitProofs)
//! (NEU-17). Only what a run recorded as holding on a line enters it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::Serialize;
use strait_sdk::protocol::{Syntax, Technique, TextKind};

use crate::report::Recorded;

/// One connector's table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Table {
    pub connector: String,
    /// The lines whose render endpoint shows a body as the same text stored is shown.
    pub rendering: BTreeSet<String>,
    pub techniques: Vec<Row>,
}

/// The lines one technique is proven on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Row {
    pub syntax: Syntax,
    pub place: TextKind,
    pub technique: Technique,
    pub lines: BTreeSet<String>,
}

/// The table of each connector the runs are of. Where two runs of one line disagree, the
/// technique isn't proven on it, nor its rendering.
pub fn tables(recorded: &[Recorded]) -> Vec<Table> {
    let connectors: BTreeSet<&str> = recorded.iter().map(|run| run.connector.as_str()).collect();
    let of = |connector: &str| {
        let runs: Vec<_> = recorded
            .iter()
            .filter(|run| run.connector == connector)
            .collect();
        let apart = runs.iter().filter(|run| !run.renders_as_stored);
        let apart: BTreeSet<&String> = apart.map(|run| &run.line).collect();
        let lines = runs.iter().map(|run| &run.line);
        let mut failed: BTreeSet<(Syntax, TextKind, &String)> = BTreeSet::new();
        let mut held: BTreeMap<(Syntax, TextKind, Technique), BTreeSet<&String>> = BTreeMap::new();
        for run in &runs {
            for proof in &run.techniques {
                if proof.holds {
                    let row = held.entry((proof.syntax, proof.place, proof.technique));
                    row.or_default().insert(&run.line);
                } else {
                    failed.insert((proof.syntax, proof.place, &run.line));
                }
            }
        }
        let rows = held
            .into_iter()
            .map(|((syntax, place, technique), lines)| Row {
                syntax,
                place,
                technique,
                lines: lines
                    .into_iter()
                    .filter(|line| !failed.contains(&(syntax, place, line)))
                    .cloned()
                    .collect(),
            });
        Table {
            connector: connector.to_string(),
            rendering: lines
                .filter(|line| !apart.contains(line))
                .cloned()
                .collect(),
            techniques: rows.filter(|row| !row.lines.is_empty()).collect(),
        }
    };
    connectors.into_iter().map(of).collect()
}

/// The table as the constant a connector's code holds.
impl fmt::Display for Table {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let list = |lines: &BTreeSet<String>| {
            let lines: Vec<_> = lines.iter().map(|line| format!("{line:?}")).collect();
            format!("&[{}]", lines.join(", "))
        };
        writeln!(f, "pub(crate) const PROVEN: KitProofs = KitProofs {{")?;
        writeln!(f, "    rendering: {},", list(&self.rendering))?;
        if self.techniques.is_empty() {
            writeln!(f, "    techniques: &[],")?;
            return writeln!(f, "}};");
        }
        writeln!(f, "    techniques: &[")?;
        for row in &self.techniques {
            writeln!(f, "        ProvenTechnique {{")?;
            writeln!(f, "            syntax: Syntax::{:?},", row.syntax)?;
            writeln!(f, "            place: TextKind::{:?},", row.place)?;
            writeln!(f, "            technique: Technique::{:?},", row.technique)?;
            writeln!(f, "            lines: {},", list(&row.lines))?;
            writeln!(f, "        }},")?;
        }
        writeln!(f, "    ],")?;
        writeln!(f, "}};")
    }
}
