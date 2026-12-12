// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The connector's cursor: positions only, never a login or a text (ST-14, GH-41).

use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use strait_sdk::protocol::{Cursor, Detection, Outcome, Swept};

use crate::sweep::Swept as SweptNamespace;

const VERSION: u32 = 1;

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GitHubCursor {
    version: u32,
    /// Per repository `databaseId`, the marks the sweep compares against.
    repositories: BTreeMap<String, Marks>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Marks {
    pushed_at: Option<Timestamp>,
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

    /// What a sweep found against this cursor, and the cursor after it: a repository whose
    /// `pushedAt` moved, or that the cursor doesn't know, has its refs reported moved (GH-17).
    pub(crate) fn detection(&self, swept: SweptNamespace) -> Detection {
        let mut next = GitHubCursor {
            version: VERSION,
            repositories: BTreeMap::new(),
        };
        let repositories = swept
            .repositories
            .into_iter()
            .map(|swept| {
                let key = swept.repository.origin.key.clone();
                let refs_moved = self
                    .repositories
                    .get(&key)
                    .is_none_or(|marks| marks.pushed_at != swept.pushed_at);
                next.repositories.insert(
                    key,
                    Marks {
                        pushed_at: swept.pushed_at,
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
            cursor: next.encode(),
        }
    }
}
