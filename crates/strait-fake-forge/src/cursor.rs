// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The connector's cursors: positions only, never a name or a text (ST-14). The engine
//! stores each as an opaque blob and hands it back to the next call.

use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use strait_sdk::model::Visibility;
use strait_sdk::protocol::{Cursor, Outcome, RepositoryEventKind};

const VERSION: u32 = 2;

/// Each repository's last push and its issues' newest update, by repository id, as the last
/// `detect` read them, and the forge's time when it read them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Marks {
    version: u32,
    /// The forge's time when the `detect` that wrote these marks was answered, never the
    /// local clock: an issue updated at or after it, even in that second, is flagged again.
    #[serde(default)]
    window_start: Option<Timestamp>,
    pushed_at: BTreeMap<u64, Option<Timestamp>>,
    #[serde(default)]
    issues: BTreeMap<u64, Timestamp>,
    /// Each repository's issue count as the last recorded `detect` read it. The engine
    /// records a cursor only once every repository it flagged was read whole, so these are
    /// counts a complete read explained, such as one an issue deletion lowered.
    #[serde(default)]
    issue_counts: BTreeMap<u64, u64>,
    /// Each repository's label and milestone count, and the newest update to one.
    #[serde(default)]
    labels: BTreeMap<u64, Collection>,
    #[serde(default)]
    milestones: BTreeMap<u64, Collection>,
    /// The same of its releases.
    #[serde(default)]
    releases: BTreeMap<u64, Collection>,
    #[serde(default)]
    beyond: Beyond,
    /// The newest relation change read of each repository.
    #[serde(default)]
    relations: BTreeMap<u64, u64>,
    /// Each repository's standing, which a repository event is reported against. Marks
    /// written before it was kept report no rename, archiving or visibility change.
    #[serde(default)]
    standing: BTreeMap<u64, Standing>,
}

/// The last collection listing: the newest update to a label past each repository's first 100,
/// and the forge's time when it was read.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Beyond {
    labels: BTreeMap<u64, Timestamp>,
    window_start: Option<Timestamp>,
}

/// A collection's count and the newest update to one of its items, as `detect` read them.
pub(crate) type Collection = (u64, Option<Timestamp>);

/// What a repository was when `detect` read it: its name as a fingerprint, never the name,
/// whether it was archived, and its visibility.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Standing {
    name: String,
    archived: bool,
    visibility: Visibility,
}

impl Standing {
    pub(crate) fn new(name: &str, archived: bool, visibility: Visibility) -> Standing {
        Standing {
            name: strait_sdk::fingerprint::of(&name),
            archived,
            visibility,
        }
    }
}

impl Default for Marks {
    fn default() -> Self {
        Marks {
            version: VERSION,
            window_start: None,
            pushed_at: BTreeMap::new(),
            issues: BTreeMap::new(),
            issue_counts: BTreeMap::new(),
            labels: BTreeMap::new(),
            milestones: BTreeMap::new(),
            releases: BTreeMap::new(),
            beyond: Beyond::default(),
            relations: BTreeMap::new(),
            standing: BTreeMap::new(),
        }
    }
}

impl From<Timestamp> for Marks {
    /// No marks yet, read at `window_start`.
    fn from(window_start: Timestamp) -> Self {
        Marks {
            window_start: Some(window_start),
            ..Marks::default()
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

    /// Whether a repository's newest issue update passed these marks, or came at or after
    /// the time they were read.
    pub(crate) fn issues_moved(&self, id: u64, updated_at: Option<Timestamp>) -> bool {
        passed(self.issues.get(&id), self.window_start, updated_at)
    }

    /// Whether a repository's labels may have changed since these marks: their count or
    /// newest update differs, or that update came at or after the time they were read. A
    /// repository these marks don't know, with labels, has.
    pub(crate) fn labels_moved(&self, id: u64, now: Collection) -> bool {
        self.collection_moved(self.labels.get(&id), now)
    }

    /// The same for milestones.
    pub(crate) fn milestones_moved(&self, id: u64, now: Collection) -> bool {
        self.collection_moved(self.milestones.get(&id), now)
    }

    /// The same for releases, which a change of an asset is one of.
    pub(crate) fn releases_moved(&self, id: u64, now: Collection) -> bool {
        self.collection_moved(self.releases.get(&id), now)
    }

    /// Whether a label past a repository's first 100 changed since the last listing of them,
    /// or at or after the time it was read.
    pub(crate) fn labels_edited_beyond(&self, id: u64, newest: Option<Timestamp>) -> bool {
        let Beyond {
            labels,
            window_start,
        } = &self.beyond;
        passed(labels.get(&id), *window_start, newest)
    }

    /// Records a listing of the labels past each repository's first 100, with the newest update
    /// to one, which these marks' `detect` made.
    pub(crate) fn list_beyond(&mut self, labels: BTreeMap<u64, Timestamp>) {
        self.beyond = Beyond {
            labels,
            window_start: self.window_start,
        };
    }

    /// Keeps what the last such listing read, which these marks' `detect` didn't make again.
    pub(crate) fn keep_beyond(&mut self, previous: &Marks) {
        self.beyond = previous.beyond.clone();
    }

    fn collection_moved(&self, previous: Option<&Collection>, now: Collection) -> bool {
        let recent = now
            .1
            .is_some_and(|at| self.window_start.is_some_and(|start| at >= start));
        match previous {
            Some(previous) => *previous != now || recent,
            None => now.0 > 0,
        }
    }

    pub(crate) fn record_collections(
        &mut self,
        id: u64,
        labels: Collection,
        milestones: Collection,
        releases: Collection,
    ) {
        self.labels.insert(id, labels);
        self.milestones.insert(id, milestones);
        self.releases.insert(id, releases);
    }

    /// The newest relation change read of a repository, if these marks know it.
    pub(crate) fn relations(&self, id: u64) -> Option<u64> {
        self.relations.get(&id).copied()
    }

    pub(crate) fn record_relations(&mut self, id: u64, newest: u64) {
        self.relations.insert(id, newest);
    }

    /// The events a repository's standing reports against these marks: created when they
    /// don't know it, renamed, archived, unarchived or visibility changed when its standing
    /// moved since.
    pub(crate) fn events(&self, id: u64, now: &Standing) -> Vec<RepositoryEventKind> {
        if !self.pushed_at.contains_key(&id) {
            return vec![RepositoryEventKind::Created];
        }
        let Some(then) = self.standing.get(&id) else {
            return Vec::new();
        };
        let mut events = Vec::new();
        if then.name != now.name {
            events.push(RepositoryEventKind::Renamed);
        }
        match (then.archived, now.archived) {
            (false, true) => events.push(RepositoryEventKind::Archived),
            (true, false) => events.push(RepositoryEventKind::Unarchived),
            _ => {}
        }
        if then.visibility != now.visibility {
            events.push(RepositoryEventKind::VisibilityChanged);
        }
        events
    }

    /// The repositories these marks know that `present` doesn't hold: they vanished.
    pub(crate) fn vanished(&self, present: &BTreeSet<u64>) -> Vec<u64> {
        self.pushed_at
            .keys()
            .filter(|id| !present.contains(id))
            .copied()
            .collect()
    }

    pub(crate) fn record_standing(&mut self, id: u64, standing: Standing) {
        self.standing.insert(id, standing);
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

/// Whether the newest update passed the one last `seen`, or came at or after the `start` of the
/// window it was seen in.
fn passed(seen: Option<&Timestamp>, start: Option<Timestamp>, newest: Option<Timestamp>) -> bool {
    newest.is_some_and(|newest| seen < Some(&newest) || start.is_some_and(|start| newest >= start))
}

/// Where a repository's next delta read of issues starts: the forge's time when the last one
/// started, never the local clock, inclusive, so that windows overlap and never skip.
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

    /// A window starting at `since`.
    pub(crate) fn at(since: Timestamp) -> Self {
        Window {
            version: WINDOW_VERSION,
            since: Some(since),
        }
    }
}

/// How far an Actor check came: the last id checked, and whether the forge takes a request for
/// each account; with when the check under way and the last whole one started, by the forge's
/// clock.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Checked {
    version: u32,
    pub(crate) after: Option<u64>,
    pub(crate) one_by_one: bool,
    pub(crate) started: Option<Timestamp>,
    pub(crate) since: Option<Timestamp>,
}

const CHECKED_VERSION: u32 = 1;

impl Default for Checked {
    fn default() -> Self {
        Checked {
            version: CHECKED_VERSION,
            after: None,
            one_by_one: false,
            started: None,
            since: None,
        }
    }
}

impl Checked {
    pub(crate) fn decode(blob: Option<&Cursor>) -> Result<Self, Outcome> {
        decode(blob, CHECKED_VERSION, |checked: &Checked| checked.version)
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
