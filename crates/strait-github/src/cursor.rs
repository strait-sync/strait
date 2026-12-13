// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The connector's cursor: positions only, never a login or a text (ST-14, GH-41).

use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{Changed, Cursor, Detection, Known, Outcome, Swept};

use crate::sweep::Swept as SweptNamespace;

const VERSION: u32 = 1;

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GitHubCursor {
    version: u32,
    /// The window start: the server's time when the sweep that wrote this cursor started,
    /// never the local clock (GH-41). An issue updated at or after it, even in that second,
    /// after the sweep read its repository, is flagged by the next sweep. A cursor from
    /// before it was kept has none.
    #[serde(default)]
    window_start: Option<Timestamp>,
    /// Per repository `databaseId`, the marks the sweep compares against.
    repositories: BTreeMap<String, Marks>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Marks {
    pushed_at: Option<Timestamp>,
    /// The newest issue's `updatedAt` as the last recorded sweep read it (GH-13). A cursor
    /// from before issues were read has none, so every repository holding issues is read.
    #[serde(default)]
    issues: Option<Timestamp>,
    /// The issues' `totalCount` as the last recorded sweep read it. The engine records a
    /// cursor only once every repository it flagged was read whole, so a count this cursor
    /// holds is one a complete read already explained: a deletion flags its repository once,
    /// never every cycle, until deletions are reconciled (GH-13, GH-41).
    #[serde(default)]
    issue_count: Option<u64>,
}

impl GitHubCursor {
    /// The cursor a blob holds. No blob is the first sweep; an unknown version is
    /// `cursor_unusable` (GH-42).
    pub(crate) fn decode(blob: Option<&Cursor>) -> Result<Self, Outcome> {
        let Some(Cursor(text)) = blob else {
            return Ok(GitHubCursor {
                version: VERSION,
                ..Default::default()
            });
        };
        match serde_json::from_str::<GitHubCursor>(text) {
            Ok(cursor) if cursor.version == VERSION => Ok(cursor),
            _ => Err(Outcome::CursorUnusable),
        }
    }

    fn encode(&self) -> Cursor {
        Cursor(serde_json::to_string(self).expect("a cursor always serializes"))
    }

    /// What a sweep found against this cursor and what the engine knows, and the cursor
    /// after it: a repository whose `pushedAt` moved, or that the cursor doesn't know, has
    /// its refs reported moved (GH-17); a repository whose newest issue passed the cursor's
    /// mark or was updated at or after the window start, or whose issue count isn't the
    /// count the engine knows, has its issues reported changed (GH-13, GH-41), unless the
    /// cursor's count, which a complete read explained, is the sweep's. Pull requests count
    /// on neither side.
    pub(crate) fn detection(&self, swept: SweptNamespace, known: &Known) -> Detection {
        let mut next = GitHubCursor {
            version: VERSION,
            window_start: Some(swept.started),
            repositories: BTreeMap::new(),
        };
        let mut changed = Vec::new();
        let repositories = swept
            .repositories
            .into_iter()
            .map(|swept| {
                let key = swept.repository.origin.key.clone();
                let previous = self.repositories.get(&key);
                let refs_moved = previous.is_none_or(|marks| marks.pushed_at != swept.pushed_at);
                let mark = previous.and_then(|marks| marks.issues);
                let explained = previous.and_then(|marks| marks.issue_count);
                let passed = swept.issues.stamp.is_some_and(|newest| {
                    Some(newest) > mark || self.window_start.is_some_and(|start| newest >= start)
                });
                let count = known_count(known, &key, ObjectKind::Issue);
                let counted = swept.issues.count == count || Some(swept.issues.count) == explained;
                if passed || !counted {
                    changed.push(Changed {
                        repository: key.clone(),
                        kind: ObjectKind::Issue,
                    });
                }
                next.repositories.insert(
                    key,
                    Marks {
                        pushed_at: swept.pushed_at,
                        issues: swept.issues.stamp.max(mark),
                        issue_count: Some(swept.issues.count),
                    },
                );
                Swept {
                    repository: swept.repository,
                    pushed_at: swept.pushed_at,
                    refs_moved,
                }
            })
            .collect();
        Detection {
            namespace_id: swept.namespace_id,
            repositories,
            changed,
            cursor: next.encode(),
        }
    }
}

/// How many objects of `kind` the engine knows in a repository; none when it names none.
fn known_count(known: &Known, repository: &str, kind: ObjectKind) -> u64 {
    known
        .counts
        .iter()
        .filter(|count| count.repository == repository && count.kind == kind)
        .map(|count| count.count)
        .sum()
}
