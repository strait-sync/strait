// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The connector's cursor: positions only, never a name or a text (ST-14). The engine
//! stores it as an opaque blob and hands it back to the next `detect`.

use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use strait_sdk::protocol::{Cursor, Outcome};

const VERSION: u32 = 1;

/// Each repository's last push, by repository id, as the last `detect` read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Marks {
    version: u32,
    pushed_at: BTreeMap<u64, Option<Timestamp>>,
}

impl Default for Marks {
    fn default() -> Self {
        Marks {
            version: VERSION,
            pushed_at: BTreeMap::new(),
        }
    }
}

impl Marks {
    /// The marks a blob holds. No blob is the first `detect`; a blob this version can't read
    /// is `cursor_unusable`.
    pub(crate) fn decode(blob: Option<&Cursor>) -> Result<Self, Outcome> {
        let Some(Cursor(text)) = blob else {
            return Ok(Marks::default());
        };
        match serde_json::from_str::<Marks>(text) {
            Ok(marks) if marks.version == VERSION => Ok(marks),
            _ => Err(Outcome::CursorUnusable),
        }
    }

    pub(crate) fn encode(&self) -> Cursor {
        Cursor(serde_json::to_string(self).expect("a cursor always serializes"))
    }

    /// Whether a repository's refs may have moved since these marks: it was pushed to, or
    /// the marks don't know it.
    pub(crate) fn moved(&self, id: u64, pushed_at: Option<Timestamp>) -> bool {
        self.pushed_at.get(&id) != Some(&pushed_at)
    }

    pub(crate) fn record(&mut self, id: u64, pushed_at: Option<Timestamp>) {
        self.pushed_at.insert(id, pushed_at);
    }
}
