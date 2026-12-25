// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The relations line, the header block's fourth: each relation an issue is an end of, as the
//! end it is seen from says it (ENG-49, ADR 0014).

use strait_sdk::model::RelationKind;
use strait_sdk::protocol::Rendering;

use super::layout::{Part, fixed};

/// What an issue is to the ones at the other end of its relations, in the order the line
/// gives them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Shown {
    SubIssueOf,
    SubIssues,
    Blocks,
    BlockedBy,
    DuplicateOf,
    RelatesTo,
}

impl Shown {
    /// How a relation of `kind` shows on an issue at its `from` end, or at its `to` end: an
    /// original shows none of its duplicates.
    pub(crate) fn at(kind: RelationKind, from: bool) -> Option<Shown> {
        match (kind, from) {
            (RelationKind::Parent, true) => Some(Shown::SubIssueOf),
            (RelationKind::Parent, false) => Some(Shown::SubIssues),
            (RelationKind::Blocks, true) => Some(Shown::Blocks),
            (RelationKind::Blocks, false) => Some(Shown::BlockedBy),
            (RelationKind::DuplicateOf, true) => Some(Shown::DuplicateOf),
            (RelationKind::DuplicateOf, false) => None,
            (RelationKind::RelatesTo, _) => Some(Shown::RelatesTo),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Shown::SubIssueOf => "Sub-issue of ",
            Shown::SubIssues => "Sub-issues: ",
            Shown::Blocks => "Blocks ",
            Shown::BlockedBy => "Blocked by ",
            Shown::DuplicateOf => "Duplicate of ",
            Shown::RelatesTo => "Relates to ",
        }
    }
}

/// One item of the relations line: what the issue is to its targets, and each target as the
/// destination gets it, a native reference or the link form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShownRelation {
    pub(crate) shown: Shown,
    pub(crate) targets: Vec<Rendering>,
}

/// The line's items: `Sub-issues: #9, #10`, `Blocked by #4`.
pub(super) fn items(relations: &[ShownRelation]) -> Vec<Vec<Part>> {
    relations
        .iter()
        .map(|relation| {
            let mut item = vec![fixed(relation.shown.label())];
            for (index, target) in relation.targets.iter().enumerate() {
                if index > 0 {
                    item.push(fixed(", "));
                }
                item.push(Part::Span(target.clone()));
            }
            item
        })
        .collect()
}
