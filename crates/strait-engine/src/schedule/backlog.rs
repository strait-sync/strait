// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The backlog: work waiting to run, one task per object, in priority order (ENG-7, ENG-8,
//! ENG-9).

use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};

/// A priority class, highest first (ENG-7). No narrowing and no gradual work is queued here:
/// each destination's queue does both itself, before and after its other writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[allow(dead_code)]
pub(crate) enum Class {
    /// Narrowing a replica's visibility, within one cycle of detection (ADR 0009).
    Narrowing,
    /// Detecting and reading source changes.
    SourceChange,
    /// Bounded work, which carries a deadline: deletion confirmations, the reconciliation
    /// pass, Actor checks, attribution re-renders.
    Bounded,
    /// The gradual queue: rendering-version rewrites and render-dependency re-renders.
    Gradual,
}

/// One object's waiting work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Task {
    pub(crate) class: Class,
    /// When the work was first detected: the oldest source change runs first.
    pub(crate) detected: Timestamp,
    /// When bounded work must be done by.
    pub(crate) deadline: Option<Timestamp>,
    /// How many requests for the object were folded into this one while it waited.
    pub(crate) coalesced: u32,
    /// The order tasks were added in, which breaks ties.
    added: u64,
}

/// Work waiting to run, by the object it is for.
#[derive(Debug, Clone)]
pub(crate) struct Backlog<K> {
    tasks: BTreeMap<K, Task>,
    added: u64,
}

impl<K> Default for Backlog<K> {
    fn default() -> Self {
        Backlog {
            tasks: BTreeMap::new(),
            added: 0,
        }
    }
}

impl<K: Ord + Clone> Backlog<K> {
    /// Adds an object's work, or folds it into the object's work already waiting, so that
    /// repeated changes to one object cause one read (ENG-9). The task keeps the earliest
    /// detection, the tightest deadline and the higher class.
    pub(crate) fn push(
        &mut self,
        key: K,
        class: Class,
        detected: Timestamp,
        deadline: Option<Timestamp>,
    ) {
        if let Some(task) = self.tasks.get_mut(&key) {
            task.class = task.class.min(class);
            task.detected = task.detected.min(detected);
            task.deadline = match (task.deadline, deadline) {
                (Some(mine), Some(theirs)) => Some(mine.min(theirs)),
                (mine, theirs) => mine.or(theirs),
            };
            task.coalesced += 1;
            return;
        }
        self.added += 1;
        self.tasks.insert(
            key,
            Task {
                class,
                detected,
                deadline,
                coalesced: 0,
                added: self.added,
            },
        );
    }

    pub(crate) fn remove(&mut self, key: &K) -> Option<Task> {
        self.tasks.remove(key)
    }

    pub(crate) fn get(&self, key: &K) -> Option<&Task> {
        self.tasks.get(key)
    }

    pub(crate) fn len(&self) -> usize {
        self.tasks.len()
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = &K> {
        self.tasks.keys()
    }

    pub(crate) fn tasks(&self) -> impl Iterator<Item = (&K, &Task)> {
        self.tasks.iter()
    }

    /// When the oldest waiting work was detected: the backlog's age (ADR 0016).
    pub(crate) fn oldest(&self) -> Option<Timestamp> {
        self.tasks.values().map(|task| task.detected).min()
    }

    /// When the oldest waiting narrowing or source change was detected: what the detection
    /// cursor waits for (ENG-19).
    pub(crate) fn oldest_change(&self) -> Option<Timestamp> {
        self.tasks
            .values()
            .filter(|task| task.class <= Class::SourceChange)
            .map(|task| task.detected)
            .min()
    }

    /// The order to run the waiting work in at `now`, highest priority first (ENG-7):
    /// narrowings, oldest first; then work whose slack, the time left before its deadline,
    /// is no longer than `finish` says it takes at the current pace, promoted above source
    /// changes so that heavy change never starves it past its bound (ENG-8), the least
    /// slack first: bounded work, and a source change that bounded work for its object was
    /// folded into, which keeps the deadline; then source changes, oldest first; then the
    /// other bounded work, earliest deadline first; then the gradual queue, oldest first.
    pub(crate) fn order(
        &self,
        now: Timestamp,
        finish: impl Fn(&K, &Task) -> SignedDuration,
    ) -> Vec<K> {
        let mut ranked: Vec<_> = self
            .tasks
            .iter()
            .map(|(key, task)| {
                let latest_start = task.deadline.map(|deadline| deadline - finish(key, task));
                let promoted = latest_start.filter(|latest_start| *latest_start <= now);
                let rank = match (task.class, task.deadline, promoted) {
                    (Class::Narrowing, ..) => (0, task.detected),
                    (Class::Bounded | Class::SourceChange, _, Some(latest_start)) => {
                        (1, latest_start)
                    }
                    (Class::SourceChange, ..) => (2, task.detected),
                    (Class::Bounded, Some(deadline), None) => (3, deadline),
                    (Class::Bounded, None, None) => (3, Timestamp::MAX),
                    (Class::Gradual, ..) => (4, task.detected),
                };
                (rank, task.added, key)
            })
            .collect();
        ranked.sort_by_key(|(rank, added, _)| (*rank, *added));
        ranked.into_iter().map(|(_, _, key)| key.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(minutes: i64) -> Timestamp {
        Timestamp::from_second(1_780_000_000 + minutes * 60).unwrap()
    }

    fn minutes(minutes: i64) -> SignedDuration {
        SignedDuration::from_mins(minutes)
    }

    #[test]
    fn repeated_changes_to_one_object_coalesce_into_one_task() {
        let mut backlog = Backlog::default();
        for minute in [10, 0, 5, 20, 15] {
            backlog.push("issue 7", Class::SourceChange, at(minute), None);
        }
        assert_eq!(backlog.len(), 1);
        let task = backlog.get(&"issue 7").unwrap();
        assert_eq!(task.detected, at(0));
        assert_eq!(task.coalesced, 4);
        assert_eq!(backlog.oldest(), Some(at(0)));
    }

    #[test]
    fn coalesced_work_keeps_the_higher_class_and_the_tighter_deadline() {
        let mut backlog = Backlog::default();
        backlog.push("refs", Class::Bounded, at(0), Some(at(60)));
        backlog.push("refs", Class::Bounded, at(5), Some(at(30)));
        backlog.push("refs", Class::SourceChange, at(10), None);
        let task = backlog.get(&"refs").unwrap();
        assert_eq!(task.class, Class::SourceChange);
        assert_eq!(task.deadline, Some(at(30)));
    }

    #[test]
    fn work_runs_in_priority_order_each_class_oldest_first() {
        let mut backlog = Backlog::default();
        backlog.push("gradual", Class::Gradual, at(0), None);
        backlog.push("bounded late", Class::Bounded, at(0), Some(at(600)));
        backlog.push("bounded soon", Class::Bounded, at(0), Some(at(300)));
        backlog.push("change new", Class::SourceChange, at(5), None);
        backlog.push("change old", Class::SourceChange, at(1), None);
        backlog.push("narrowing", Class::Narrowing, at(9), None);
        let order = backlog.order(at(10), |_, _| minutes(5));
        assert_eq!(
            order,
            [
                "narrowing",
                "change old",
                "change new",
                "bounded soon",
                "bounded late",
                "gradual"
            ]
        );
    }

    #[test]
    fn a_narrowing_runs_before_any_other_work() {
        let mut backlog = Backlog::default();
        backlog.push("bounded", Class::Bounded, at(0), Some(at(1)));
        backlog.push("change", Class::SourceChange, at(0), None);
        backlog.push("narrowing", Class::Narrowing, at(9), None);
        assert_eq!(backlog.order(at(10), |_, _| minutes(60))[0], "narrowing");
    }

    #[test]
    fn bounded_work_whose_slack_runs_out_is_promoted_above_source_changes() {
        let mut backlog = Backlog::default();
        backlog.push("change", Class::SourceChange, at(0), None);
        backlog.push("pass", Class::Bounded, at(0), Some(at(120)));
        // Two hours of slack, an hour to finish: not yet.
        assert_eq!(backlog.order(at(0), |_, _| minutes(60)), ["change", "pass"]);
        // An hour left, an hour to finish: promoted.
        assert_eq!(
            backlog.order(at(60), |_, _| minutes(60)),
            ["pass", "change"]
        );
        // At a slower pace it is promoted sooner.
        assert_eq!(
            backlog.order(at(0), |_, _| minutes(150)),
            ["pass", "change"]
        );
    }

    /// Under a change rate above the budget, a reconciliation pass larger than a cycle's
    /// budget is promoted as its slack runs out and finishes within its 24 hours, while
    /// source changes are worked oldest first whenever it isn't (ENG-A2).
    #[test]
    fn a_reconciliation_pass_starved_by_changes_is_promoted_and_finishes_within_24_hours() {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
        enum Work {
            Change(u64),
            Pass,
        }
        let cycle = minutes(5);
        // What a cycle's budget holds, in requests; changes arrive at twice that.
        let per_cycle = 100;
        let mut pass_left: u64 = 2_000;
        let deadline = at(24 * 60);
        let mut backlog = Backlog::default();
        backlog.push(Work::Pass, Class::Bounded, at(0), Some(deadline));
        let mut next_change = 0;
        let mut started = None;
        let mut finished = None;
        for cycle_number in 0..(30 * 12) {
            let now = at(cycle_number * 5);
            for _ in 0..(2 * per_cycle) {
                backlog.push(Work::Change(next_change), Class::SourceChange, now, None);
                next_change += 1;
            }
            // Time to finish: the cycles the pass needs at the whole budget, and the cycle
            // it starts in.
            let finish = |work: &Work, _: &Task| match work {
                Work::Pass => cycle * (pass_left.div_ceil(per_cycle) as i32 + 1),
                Work::Change(_) => cycle,
            };
            let mut budget = per_cycle;
            for work in backlog.order(now, finish) {
                if budget == 0 {
                    break;
                }
                match work {
                    Work::Change(_) => {
                        budget -= 1;
                        backlog.remove(&work);
                    }
                    Work::Pass => {
                        started.get_or_insert(now);
                        let spent = budget.min(pass_left);
                        pass_left -= spent;
                        budget -= spent;
                        if pass_left == 0 {
                            finished = Some(now);
                            backlog.remove(&work);
                        }
                    }
                }
            }
            if finished.is_some() {
                break;
            }
        }
        let (started, finished) = (started.unwrap(), finished.expect("the pass finished"));
        // Starved until its slack ran out, then done before its deadline.
        assert!(started > at(20 * 60), "started at {started}");
        assert!(finished < deadline, "finished at {finished}");
    }

    #[test]
    fn the_cursor_waits_for_the_oldest_change_and_not_for_bounded_work() {
        let mut backlog = Backlog::default();
        assert_eq!(backlog.oldest_change(), None);
        backlog.push("reconciliation", Class::Bounded, at(0), Some(at(60)));
        assert_eq!(backlog.oldest_change(), None);
        backlog.push("issues", Class::SourceChange, at(10), None);
        backlog.push("labels", Class::SourceChange, at(5), None);
        backlog.push("issues", Class::SourceChange, at(15), None);
        assert_eq!(backlog.oldest_change(), Some(at(5)));
        backlog.remove(&"labels");
        assert_eq!(backlog.oldest_change(), Some(at(10)));
    }

    #[test]
    fn a_source_change_folded_into_bounded_work_keeps_its_deadline() {
        let mut backlog = Backlog::default();
        backlog.push("older change", Class::SourceChange, at(0), None);
        // A daily check due by minute 60, which a change then reaches.
        backlog.push("refs", Class::Bounded, at(1), Some(at(60)));
        backlog.push("refs", Class::SourceChange, at(2), None);
        let finish = |_: &&str, _: &Task| minutes(10);
        assert_eq!(backlog.order(at(5), finish), ["older change", "refs"]);
        // Its slack ran out: it goes before the older change.
        assert_eq!(backlog.order(at(50), finish), ["refs", "older change"]);
    }
}
