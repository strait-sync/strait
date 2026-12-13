// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The connector's cursors: positions only, never a name or a text (ST-14). The engine
//! stores each as an opaque blob and hands it back to the next call.

use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use strait_sdk::protocol::{Cursor, Outcome};

const VERSION: u32 = 2;

/// Each repository's last push and its issues' newest update, by repository id, as the last
/// `detect` read them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Marks {
    version: u32,
    pushed_at: BTreeMap<u64, Option<Timestamp>>,
    #[serde(default)]
    issues: BTreeMap<u64, Timestamp>,
    /// Each repository's issue count as the last recorded `detect` read it. The engine
    /// records a cursor only once every repository it flagged was read whole, so these are
    /// counts a complete read explained, such as one an issue deletion lowered.
    #[serde(default)]
    issue_counts: BTreeMap<u64, u64>,
}

impl Default for Marks {
    fn default() -> Self {
        Marks {
            version: VERSION,
            pushed_at: BTreeMap::new(),
            issues: BTreeMap::new(),
            issue_counts: BTreeMap::new(),
        }
    }
}

impl Marks {
    /// The marks a blob holds. No blob is the first `detect`; a blob this version can't read
    /// is `cursor_unusable`.
    pub(crate) fn decode(blob: Option<&Cursor>) -> Result<Self, Outcome> {
        decode(blob, VERSION, |marks: &Marks| marks.version)
    }

    pub(crate) fn encode(&self) -> Cursor {
        encode(self)
    }

    /// Whether a repository's refs may have moved since these marks: it was pushed to, or
    /// the marks don't know it.
    pub(crate) fn moved(&self, id: u64, pushed_at: Option<Timestamp>) -> bool {
        self.pushed_at.get(&id) != Some(&pushed_at)
    }

    /// Whether a repository's newest issue update passed these marks.
    pub(crate) fn issues_moved(&self, id: u64, updated_at: Option<Timestamp>) -> bool {
        updated_at.is_some_and(|updated_at| self.issues.get(&id) < Some(&updated_at))
    }

    /// The issue count a complete read explained, if these marks know the repository.
    pub(crate) fn explained(&self, id: u64) -> Option<u64> {
        self.issue_counts.get(&id).copied()
    }

    pub(crate) fn record(
        &mut self,
        id: u64,
        pushed_at: Option<Timestamp>,
        issues_updated_at: Option<Timestamp>,
        issue_count: u64,
    ) {
        self.pushed_at.insert(id, pushed_at);
        self.issue_counts.insert(id, issue_count);
        if let Some(updated_at) = issues_updated_at {
            self.issues.insert(id, updated_at);
        }
    }
}

/// Where a repository's next delta read of issues starts: the newest update the last one
/// read, inclusive, so that windows overlap and never skip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Window {
    version: u32,
    pub(crate) since: Option<Timestamp>,
}

const WINDOW_VERSION: u32 = 1;

impl Window {
    pub(crate) fn decode(blob: Option<&Cursor>) -> Result<Self, Outcome> {
        if blob.is_none() {
            return Ok(Window {
                version: WINDOW_VERSION,
                since: None,
            });
        }
        decode(blob, WINDOW_VERSION, |window: &Window| window.version)
    }

    pub(crate) fn encode(&self) -> Cursor {
        encode(self)
    }
}

fn decode<T: DeserializeOwned + Default>(
    blob: Option<&Cursor>,
    version: u32,
    version_of: impl Fn(&T) -> u32,
) -> Result<T, Outcome> {
    let Some(Cursor(text)) = blob else {
        return Ok(T::default());
    };
    match serde_json::from_str::<T>(text) {
        Ok(value) if version_of(&value) == version => Ok(value),
        _ => Err(Outcome::CursorUnusable),
    }
}

fn encode(value: &impl Serialize) -> Cursor {
    Cursor(serde_json::to_string(value).expect("a cursor always serializes"))
}

impl Default for Window {
    fn default() -> Self {
        Window {
            version: WINDOW_VERSION,
            since: None,
        }
    }
}
