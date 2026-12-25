// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The connector's cursor: positions only, never a login or a text (ST-14, GH-41).

use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use strait_sdk::model::{ObjectKind, Repository, Visibility};
use strait_sdk::protocol::{
    Changed, Cursor, Detection, Known, Outcome, RepositoryEvent, RepositoryEventKind, Swept,
};

use crate::collections::Collections;
use crate::events::{Mark, Probed};
use crate::page::PageSize;
use crate::sweep::{Newest, PAGE_SIZE, Swept as SweptNamespace};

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
    /// The server's time when the sweep before the last listing of labels and releases past
    /// the first 100 started: one edited at or after it is flagged by the next such listing,
    /// as for the window start (GH-15).
    #[serde(default)]
    beyond_start: Option<Timestamp>,
    /// The sweep page size the last sweep left, which the next one starts at (GH-11). A
    /// cursor from before it was kept has none: the next sweep starts at 25.
    #[serde(default)]
    page: Option<u32>,
    /// Per repository `databaseId`, the marks the sweep compares against.
    repositories: BTreeMap<String, Marks>,
    /// Whether the engine handed this cursor in: a sweep without one is the first, and has
    /// nothing to report an event against (GH-12). Never encoded.
    #[serde(skip)]
    received: bool,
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
    /// holds is one a complete read already explained, the issues it no longer lists confirmed
    /// one by one: a count that stays different, as when an issue can't be confirmed, flags
    /// its repository once, never every cycle (GH-13, GH-41). A cursor from before missing
    /// issues were confirmed kept it under another name: a repository that holds fewer issues
    /// than the engine knows is flagged then.
    #[serde(default)]
    issues_counted: Option<u64>,
    /// The newest milestone's `updatedAt` and the milestones' `totalCount` as the last
    /// recorded sweep read them (GH-14).
    #[serde(default)]
    milestones: Option<Timestamp>,
    #[serde(default)]
    milestone_count: Option<u64>,
    /// The newest label's `createdAt` and the labels' `totalCount` as the last recorded
    /// sweep read them (GH-15).
    #[serde(default)]
    labels: Option<Timestamp>,
    #[serde(default)]
    label_count: Option<u64>,
    /// The newest `updatedAt` among the first 100 labels, and among those past them, as the
    /// last recorded collection listings read them (GH-15).
    #[serde(default)]
    labels_edited: Option<Timestamp>,
    #[serde(default)]
    labels_edited_beyond: Option<Timestamp>,
    /// The releases' `totalCount`, and the newest `updatedAt` among the first 100 and among
    /// those past them, as the last recorded collection listings read them (GH-15). A cursor
    /// from before releases were read kept the first two under other names: every repository
    /// holding releases is read then.
    #[serde(default)]
    releases_counted: Option<u64>,
    #[serde(default)]
    releases_edited: Option<Timestamp>,
    #[serde(default)]
    releases_edited_beyond: Option<Timestamp>,
    /// Where the relation probe last read its issue events to (GH-16). A cursor from before
    /// it was kept has none, and has the repository's issues read again, with the relations
    /// no earlier read asked for.
    #[serde(default)]
    events: Option<Mark>,
    /// What the repository was as the last sweep read it, which its events are reported
    /// against (GH-12). A cursor from before it was kept has none, and reports no rename,
    /// archiving or visibility change.
    #[serde(default)]
    standing: Option<Standing>,
}

/// A repository's name, as a fingerprint and never as itself (ST-14), whether it was
/// archived, and its visibility.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Standing {
    name: String,
    archived: bool,
    visibility: Visibility,
}

impl Standing {
    fn of(repository: &Repository) -> Standing {
        Standing {
            name: strait_sdk::fingerprint::of(&repository.name),
            archived: repository.archived,
            visibility: repository.visibility,
        }
    }

    /// The events a repository's standing moving from `self` to `now` reports.
    fn events(&self, now: &Standing) -> Vec<RepositoryEventKind> {
        let mut events = Vec::new();
        if self.name != now.name {
            events.push(RepositoryEventKind::Renamed);
        }
        match (self.archived, now.archived) {
            (false, true) => events.push(RepositoryEventKind::Archived),
            (true, false) => events.push(RepositoryEventKind::Unarchived),
            _ => {}
        }
        if self.visibility != now.visibility {
            events.push(RepositoryEventKind::VisibilityChanged);
        }
        events
    }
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
            Ok(cursor) if cursor.version == VERSION => Ok(GitHubCursor {
                received: true,
                ..cursor
            }),
            _ => Err(Outcome::CursorUnusable),
        }
    }

    /// The page size the next sweep starts at (GH-11).
    pub(crate) fn page(&self) -> PageSize {
        match self.page {
            Some(size) => PageSize::resumed(size, PAGE_SIZE),
            None => PageSize::full(PAGE_SIZE),
        }
    }

    /// Where a repository's issue events were last read to, by its key (GH-16).
    pub(crate) fn events(&self, repository: &str) -> Option<&Mark> {
        self.repositories.get(repository)?.events.as_ref()
    }

    fn encode(&self) -> Cursor {
        Cursor(serde_json::to_string(self).expect("a cursor always serializes"))
    }

    /// What a sweep and the collection listing after it found against this cursor and what
    /// the engine knows, and the cursor after them: a repository whose `pushedAt` moved, or
    /// that the cursor doesn't know, has its refs reported moved (GH-17); a repository whose
    /// newest issue passed the cursor's mark or was updated at or after the window start, or
    /// whose issue count isn't the count the engine knows, has its issues reported changed
    /// (GH-13, GH-41), unless the cursor's count, which a complete read explained, is the
    /// sweep's. Pull requests count on neither side. The issues a relation probe named are
    /// reported as they are (GH-16). Milestones, labels and releases are flagged by
    /// [`milestones_changed`], [`labels_changed`] and [`releases_changed`]. Against a cursor,
    /// a repository it doesn't know was created, one it knows that the sweep didn't find
    /// vanished, and one whose name, archived flag or visibility moved reports that event
    /// (GH-12).
    pub(crate) fn detection(
        &self,
        swept: SweptNamespace,
        collections: &BTreeMap<String, Collections>,
        mut probed: BTreeMap<String, Probed>,
        known: &Known,
    ) -> Detection {
        // Those past the first 100 were listed this cycle if any repository's labels were.
        let beyond_listed = collections
            .values()
            .any(|listed| listed.labels_edited_beyond.is_some());
        let mut next = GitHubCursor {
            version: VERSION,
            window_start: Some(swept.started),
            beyond_start: if beyond_listed {
                Some(swept.started)
            } else {
                self.beyond_start
            },
            page: Some(swept.page.get()),
            repositories: BTreeMap::new(),
            received: false,
        };
        let mut changed = Vec::new();
        let swept_at = swept.started;
        // A first sweep has nothing to report an event against; a cursor of a namespace
        // that held no repository, written before the window start was kept, is no first.
        let first = !self.received;
        let mut events = Vec::new();
        if !first {
            let present: std::collections::BTreeSet<&str> = swept
                .repositories
                .iter()
                .map(|swept| swept.repository.origin.key.as_str())
                .collect();
            events.extend(
                self.repositories
                    .keys()
                    .filter(|key| !present.contains(key.as_str()))
                    .map(|key| RepositoryEvent {
                        repository: key.clone(),
                        kind: RepositoryEventKind::Vanished,
                    }),
            );
        }
        let repositories = swept
            .repositories
            .into_iter()
            .map(|swept| {
                let key = swept.repository.origin.key.clone();
                let previous = self.repositories.get(&key);
                let standing = Standing::of(&swept.repository);
                if !first {
                    let kinds = match previous {
                        None => vec![RepositoryEventKind::Created],
                        Some(marks) => marks
                            .standing
                            .as_ref()
                            .map(|then| then.events(&standing))
                            .unwrap_or_default(),
                    };
                    events.extend(kinds.into_iter().map(|kind| RepositoryEvent {
                        repository: key.clone(),
                        kind,
                    }));
                }
                // With its issues turned off, GitHub counts none of those it still holds.
                let issue_count = swept
                    .repository
                    .features
                    .issues
                    .then_some(swept.issues.count);
                let refs_moved = previous.is_none_or(|marks| marks.pushed_at != swept.pushed_at);
                let mark = previous.and_then(|marks| marks.issues);
                let explained = previous.and_then(|marks| marks.issues_counted);
                let passed = swept.issues.stamp.is_some_and(|newest| {
                    Some(newest) > mark || self.window_start.is_some_and(|start| newest >= start)
                });
                let count = known_count(known, &key, ObjectKind::Issue);
                let counted = swept.issues.count == count || Some(swept.issues.count) == explained;
                let without_relations =
                    previous.is_some_and(|marks| marks.events.is_none()) && swept.issues.count > 0;
                if passed || !counted || without_relations {
                    changed.push(Changed {
                        repository: key.clone(),
                        kind: ObjectKind::Issue,
                        issues: Vec::new(),
                    });
                }
                let empty = Marks::default();
                let previous = previous.unwrap_or(&empty);
                if milestones_changed(previous, swept.milestones, self.window_start) {
                    changed.push(Changed {
                        repository: key.clone(),
                        kind: ObjectKind::Milestone,
                        issues: Vec::new(),
                    });
                }
                let listed = collections.get(&key);
                let starts = (self.window_start, self.beyond_start);
                if labels_changed(previous, swept.labels, listed, starts) {
                    changed.push(Changed {
                        repository: key.clone(),
                        kind: ObjectKind::Label,
                        issues: Vec::new(),
                    });
                }
                if releases_changed(previous, listed, starts) {
                    changed.push(Changed {
                        repository: key.clone(),
                        kind: ObjectKind::Release,
                        issues: Vec::new(),
                    });
                }
                // One no probe read keeps the mark it has.
                let events = match probed.remove(&key) {
                    Some(probed) => {
                        if !probed.issues.is_empty() {
                            changed.push(Changed {
                                repository: key.clone(),
                                kind: ObjectKind::Relation,
                                issues: probed.issues,
                            });
                        }
                        probed.mark
                    }
                    None => match &previous.events {
                        Some(mark) => mark.clone(),
                        None => Mark::new(swept_at),
                    },
                };
                // A repository the collection listing missed keeps its marks.
                let beyond = listed.and_then(|listed| listed.labels_edited_beyond);
                let releases_beyond = listed.and_then(|listed| listed.releases_edited_beyond);
                next.repositories.insert(
                    key,
                    Marks {
                        pushed_at: swept.pushed_at,
                        issues: swept.issues.stamp.max(mark),
                        issues_counted: Some(swept.issues.count),
                        milestones: swept.milestones.stamp,
                        milestone_count: Some(swept.milestones.count),
                        labels: swept.labels.stamp,
                        label_count: Some(swept.labels.count),
                        labels_edited: match listed {
                            Some(listed) => listed.labels_edited,
                            None => previous.labels_edited,
                        },
                        labels_edited_beyond: match beyond {
                            Some(beyond) => beyond,
                            None => previous.labels_edited_beyond,
                        },
                        releases_counted: match listed {
                            Some(listed) => Some(listed.releases.count),
                            None => previous.releases_counted,
                        },
                        releases_edited: match listed {
                            Some(listed) => listed.releases.stamp,
                            None => previous.releases_edited,
                        },
                        releases_edited_beyond: match releases_beyond {
                            Some(beyond) => beyond,
                            None => previous.releases_edited_beyond,
                        },
                        events: Some(events),
                        standing: Some(standing),
                    },
                );
                Swept {
                    repository: swept.repository,
                    pushed_at: swept.pushed_at,
                    size: swept.size,
                    refs_moved,
                    issue_count,
                }
            })
            .collect();
        Detection {
            namespace_id: swept.namespace_id,
            repositories,
            changed,
            events,
            cursor: next.encode(),
        }
    }
}

/// Whether a repository's milestones changed: the newest milestone's `updatedAt` moved, a
/// creation or an edit, or came at or after the window start, or the count went down, a
/// deletion. Either flags an ids-and-stamps listing, which the engine diffs against the
/// sync state (GH-14).
fn milestones_changed(previous: &Marks, swept: Newest, window_start: Option<Timestamp>) -> bool {
    let moved = swept.stamp != previous.milestones;
    let recent = swept
        .stamp
        .zip(window_start)
        .is_some_and(|(newest, start)| newest >= start);
    let fewer = previous
        .milestone_count
        .is_some_and(|count| swept.count < count);
    moved || recent || fewer
}

/// Whether a repository's labels changed (GH-15): the newest label or the label count
/// changed, a creation or a deletion, a deletion and a creation in one window included;
/// or an edit the collection listing saw, among the first 100 every cycle and past them at
/// the collection-listing cadence, by an `updatedAt` past the last listing's newest or at
/// or after the start of the sweep before it.
fn labels_changed(
    previous: &Marks,
    swept: Newest,
    listed: Option<&Collections>,
    (window_start, beyond_start): (Option<Timestamp>, Option<Timestamp>),
) -> bool {
    let created_or_deleted =
        swept.stamp != previous.labels || swept.count != previous.label_count.unwrap_or(0);
    let edited_first = listed
        .is_some_and(|listed| edited(listed.labels_edited, previous.labels_edited, window_start));
    let edited_beyond = listed
        .and_then(|listed| listed.labels_edited_beyond)
        .is_some_and(|newest| edited(newest, previous.labels_edited_beyond, beyond_start));
    created_or_deleted || edited_first || edited_beyond
}

/// Whether a repository's releases changed (GH-15): their count did, or the collection
/// listing saw an edit, as for labels. A release published on an old commit may be past the
/// first 100, but moves the count, or the tags, which the engine sees (ADR 0008). A
/// repository the listing missed is compared next cycle.
fn releases_changed(
    previous: &Marks,
    listed: Option<&Collections>,
    (window_start, beyond_start): (Option<Timestamp>, Option<Timestamp>),
) -> bool {
    let Some(listed) = listed else { return false };
    let counted = listed.releases.count != previous.releases_counted.unwrap_or(0);
    let edited_first = edited(
        listed.releases.stamp,
        previous.releases_edited,
        window_start,
    );
    let edited_beyond = listed
        .releases_edited_beyond
        .is_some_and(|newest| edited(newest, previous.releases_edited_beyond, beyond_start));
    counted || edited_first || edited_beyond
}

/// Whether the `newest` update a listing read is one the last didn't: past its `mark`, or at
/// or after the `start` of the sweep before it.
fn edited(newest: Option<Timestamp>, mark: Option<Timestamp>, start: Option<Timestamp>) -> bool {
    newest.is_some_and(|newest| Some(newest) > mark || start.is_some_and(|start| newest >= start))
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
