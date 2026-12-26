// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A sync's source backlog: the reads its sweeps found and the scheduled work that fell
//! due, one task per object, worked in priority order within the budgets (ENG-7 to ENG-9).
//!
//! The backlog is held in memory, for as long as the daemon runs (ADR 0016). Each sweep
//! detects from the previous sweep's cursor, so that a change already queued or read isn't
//! reported again; the state holds the newest cursor none of whose changes waits, so a
//! change whose read a restart lost is detected again (ENG-19).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use jiff::Timestamp;
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{Cursor, Detection, Pass, Swept};

use super::connect::GIT_BUCKET;
use super::issues::IssuesRead;
use super::labels::LabelsRead;
use super::milestones::MilestonesRead;
use super::reconciliation::Reconciled;
use super::releases::ReleasesRead;
use super::repositories::Selected;
use super::{Connected, Run};
use crate::Error;
use crate::schedule::cadence::{self, LS_REMOTE_INTERVAL};
use crate::schedule::ledger::costs;
use crate::schedule::{Backlog, Class, Costs, DeletionBound, PassCost, PassKind, Slot};
use crate::store::{ObjectStore, RefStore, ScheduleStore};

/// One object's work on a source.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Work {
    /// A repository's source refs, by its key: an `ls-remote`, and a fetch when they
    /// differ from what the state holds (GIT-6).
    Refs(String),
    /// A repository's objects of one kind, read since its cursor (ENG-16).
    Read(String, ObjectKind),
    /// A repository's issues the state knows and its source no longer counts, each to be
    /// found and confirmed (ENG-20).
    Missing(String),
    /// A cadence that fell due for its scope (ENG-10).
    Slot(Slot, String),
}

impl Work {
    fn repository(&self) -> Option<&str> {
        match self {
            Work::Refs(repository)
            | Work::Read(repository, _)
            | Work::Missing(repository)
            | Work::Slot(Slot::Reconciliation(_), repository) => Some(repository),
            Work::Slot(..) => None,
        }
    }
}

/// What one sync keeps from cycle to cycle.
#[derive(Debug, Default)]
pub(crate) struct Pending {
    pub(crate) backlog: Backlog<Work>,
    /// The latest corrected estimate of each waiting task, which times bounded work.
    estimates: BTreeMap<Work, Costs>,
    /// How many repositories the namespace owned at the last sweep: what the sweep's
    /// estimate is told.
    pub(crate) repositories: u64,
    /// The cursors of the sweeps the state doesn't hold yet, oldest first, each with when
    /// its changes were queued.
    detections: Vec<(Timestamp, Cursor)>,
    /// A collection listing whose reads still wait: it isn't run again meanwhile, and its
    /// cadence moves on once they landed (ENG-10).
    pub(super) listing: Option<CadenceRun>,
    /// A relation probe whose reads still wait, alike.
    pub(super) probing: Option<CadenceRun>,
    /// Per repository, the issues whose relations wait to be read, by the references detection
    /// gave them.
    relations: BTreeMap<String, BTreeSet<String>>,
    /// Where each destination's drain resumes: the repository the last cycle's end left
    /// undrained, so that each gets its turn.
    pub(super) drain_from: BTreeMap<String, String>,
    /// The repositories whose catch-up this process queued: their reads wait in the
    /// backlog until they land, and aren't queued again meanwhile. The state's `unread`
    /// marker queues them again after a restart (ENG-59).
    pub(super) catching_up: BTreeSet<String>,
}

/// A run of a cadence a sweep carries: a collection listing or a relation probe.
#[derive(Debug, Clone, Copy)]
pub(super) struct CadenceRun {
    /// The next-due time that let the sweep carry it.
    pub(super) due: Option<Timestamp>,
    /// When the sweep started.
    pub(super) started: Timestamp,
}

impl Pending {
    /// Where the next sweep detects from, when the state doesn't hold it yet: the previous
    /// sweep's cursor.
    pub(super) fn cursor(&self) -> Option<&Cursor> {
        self.detections.last().map(|(_, cursor)| cursor)
    }

    /// Records a sweep's cursor, its changes queued at `queued`.
    pub(super) fn detected(&mut self, queued: Timestamp, cursor: Cursor) {
        self.detections.push((queued, cursor));
    }

    /// The newest cursor the state can hold: every change a sweep up to it reported was
    /// read (ENG-19). It and the cursors before it are forgotten.
    pub(super) fn settled(&mut self) -> Option<Cursor> {
        let waiting = self.backlog.oldest_change();
        let newest = self
            .detections
            .iter()
            .rposition(|(queued, _)| waiting.is_none_or(|waiting| *queued < waiting))?;
        self.detections
            .drain(..=newest)
            .next_back()
            .map(|(_, cursor)| cursor)
    }

    /// Whether a read of labels, milestones or releases waits: what a collection listing found.
    pub(super) fn collections_wait(&self) -> bool {
        self.backlog.keys().any(|work| {
            matches!(
                work,
                Work::Read(
                    _,
                    ObjectKind::Label | ObjectKind::Milestone | ObjectKind::Release
                )
            )
        })
    }

    /// Whether a read of relations waits: what a relation probe found.
    pub(super) fn relations_wait(&self) -> bool {
        let relations = |work: &Work| matches!(work, Work::Read(_, ObjectKind::Relation));
        self.backlog.keys().any(relations)
    }

    /// Forgets a task that isn't to run.
    fn forget(&mut self, work: &Work) {
        self.backlog.remove(work);
        self.estimates.remove(work);
        if let Work::Read(repository, ObjectKind::Relation) = work {
            self.relations.remove(repository);
        }
    }

    /// The repositories whose source refs a sweep saw move and that aren't read yet: their
    /// replicas get none of the refs the cache holds meanwhile, which the source may have
    /// rewritten or deleted.
    pub(super) fn refs_waiting(&self) -> BTreeSet<String> {
        self.backlog
            .tasks()
            .filter(|(_, task)| task.class <= Class::SourceChange)
            .filter_map(|(work, _)| match work {
                Work::Refs(repository) => Some(repository.clone()),
                _ => None,
            })
            .collect()
    }

    /// The repositories any of whose source reads waits: their refs, or one kind of their
    /// objects. A replica is widened only once none does (GIT-28).
    pub(super) fn reads_waiting(&self) -> BTreeSet<String> {
        self.backlog
            .keys()
            .filter_map(|work| match work {
                Work::Refs(waiting) | Work::Read(waiting, _) => Some(waiting.clone()),
                Work::Missing(_) | Work::Slot(..) => None,
            })
            .collect()
    }

    /// Whether a source read waits for its budget, which gradual work would spend before it
    /// (ENG-7): a pass that didn't fit keeps its estimate, and one that failed has none.
    pub(super) fn budget_waits(&self) -> bool {
        self.backlog
            .keys()
            .any(|work| self.estimates.contains_key(work))
    }

    /// Whether any of a repository's source reads waits: its refs, or one kind of its
    /// objects. A catch-up is done once none does (ENG-59).
    pub(super) fn waits_for(&self, repository: &str) -> bool {
        self.backlog.keys().any(|work| match work {
            Work::Refs(waiting) | Work::Read(waiting, _) => waiting == repository,
            Work::Missing(_) | Work::Slot(..) => false,
        })
    }

    /// The issues of a repository whose relations wait to be read.
    fn relations_of(&self, repository: &str) -> &BTreeSet<String> {
        const NONE: &BTreeSet<String> = &BTreeSet::new();
        self.relations.get(repository).unwrap_or(NONE)
    }

    /// How many tasks wait.
    pub(crate) fn len(&self) -> usize {
        self.backlog.len()
    }
}

/// How far a cycle's work goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Until {
    /// `run --once`: all of it, waiting on the budgets as long as they need.
    Done,
    /// The daemon: what fits in the budgets' headroom, until the cycle's end (ENG-9).
    Deadline(Timestamp),
}

impl Until {
    pub(crate) fn passed(self, now: Timestamp) -> bool {
        matches!(self, Until::Deadline(end) if now >= end)
    }
}

/// What a cycle's reads found, for the drain.
pub(super) struct Reads {
    pub(super) issues: IssuesRead,
    pub(super) labels: LabelsRead,
    pub(super) milestones: MilestonesRead,
    pub(super) releases: ReleasesRead,
}

impl Run<'_> {
    /// What a source has spent on each bucket of its manifest while the process runs.
    pub(super) fn spent(&self, source: &Connected) -> Costs {
        let budgets = self.pacing.budgets();
        source
            .connector
            .manifest()
            .buckets
            .into_iter()
            .map(|bucket| {
                let spent = budgets.spent(&source.instance, &bucket);
                (bucket, spent)
            })
            .collect()
    }

    /// A connector's estimate of a pass, or none from a connector that gives none.
    pub(super) async fn estimate(&mut self, source: &Connected, pass: Pass) -> Costs {
        let estimated = source.connector.estimate(pass).await;
        match self.settle(source, estimated) {
            Ok(Ok(estimate)) => costs(&estimate),
            Ok(Err(outcome)) => {
                tracing::debug!(instance = %source.instance, "no estimate: {outcome}");
                Costs::new()
            }
            Err(error) => {
                tracing::debug!(instance = %source.instance, "no estimate: {error}");
                Costs::new()
            }
        }
    }

    /// Records what a pass cost against its estimate: the ledger corrects the next
    /// estimates of its kind on it, and the report and the process log carry both (ENG-6).
    /// A pass that failed is recorded too, and corrects no estimate.
    pub(super) fn record_pass(
        &mut self,
        source: &Connected,
        kind: PassKind,
        scope: &str,
        (estimated, actual): (Costs, Costs),
        failed: bool,
    ) {
        let actual: Costs = actual.into_iter().filter(|(_, cost)| *cost > 0).collect();
        if !failed {
            self.ledger
                .record(&source.instance, kind, &estimated, &actual);
        }
        tracing::debug!(
            instance = %source.instance,
            pass = %kind.name(),
            scope,
            estimated = ?estimated,
            actual = ?actual,
            failed,
            "pass done"
        );
        self.report.passes.push(PassCost {
            kind: kind.name(),
            scope: scope.to_string(),
            estimated,
            actual,
            failed,
        });
    }

    /// Queues a sync's work after a sweep: each repository's refs where the sweep moved
    /// them, they were never read or the cache is gone, as source changes, and where their
    /// daily `ls-remote` fell due, as bounded work; the reads detection reported (ENG-16),
    /// folded into the same objects' reads still waiting (ENG-9); and the cadences that
    /// fell due (ENG-10). Only the repositories a destination of the sync selects are read
    /// (ENG-58): one it didn't read for a while has its refs and every kind of its objects
    /// read again, catching up on what the source did meanwhile. Work for a repository the
    /// sweep no longer reports, or that no destination selects, is dropped, and so is the
    /// reconciliation pass where it can't run (ENG-11).
    pub(super) fn queue(
        &mut self,
        source: &Connected,
        pending: &mut Pending,
        detection: &Detection,
        selected: &Selected,
        now: Timestamp,
        bound: DeletionBound,
    ) -> Result<(), Error> {
        let swept: BTreeSet<&str> = detection
            .repositories
            .iter()
            .map(|swept| swept.repository.origin.key.as_str())
            .collect();
        // A repository with its issues off lists none, and none of them is gone.
        let reconciled: BTreeSet<&str> = detection
            .repositories
            .iter()
            .map(|swept| &swept.repository)
            .filter(|repository| {
                bound != DeletionBound::NotDetected
                    && repository.features.issues
                    && selected.read.contains(&repository.origin.key)
            })
            .map(|repository| repository.origin.key.as_str())
            .collect();
        let gone: Vec<Work> = pending
            .backlog
            .keys()
            .filter(|work| {
                work.repository().is_some_and(|key| {
                    !swept.contains(key)
                        || !selected.read.contains(key)
                        || matches!(work, Work::Slot(..)) && !reconciled.contains(key)
                })
            })
            .cloned()
            .collect();
        for work in gone {
            pending.forget(&work);
        }
        pending
            .catching_up
            .retain(|key| swept.contains(key.as_str()) && selected.read.contains(key));
        for swept in &detection.repositories {
            let origin = &swept.repository.origin;
            if !selected.read.contains(&origin.key) {
                continue;
            }
            let work = Work::Refs(origin.key.clone());
            // Queued once: a read of it that landed isn't queued again while another waits.
            if selected.catch_up.contains(&origin.key)
                && pending.catching_up.insert(origin.key.clone())
            {
                pending.backlog.push(work, Class::SourceChange, now, None);
                for kind in [
                    ObjectKind::Issue,
                    ObjectKind::Label,
                    ObjectKind::Milestone,
                    ObjectKind::Release,
                ] {
                    let work = Work::Read(origin.key.clone(), kind);
                    pending.backlog.push(work, Class::SourceChange, now, None);
                }
                continue;
            }
            match self.store.source_refs(origin)? {
                Some(recorded) if !swept.refs_moved && self.cached(origin) => {
                    let due = recorded.checked_at + LS_REMOTE_INTERVAL;
                    if due <= now {
                        let deadline = due + LS_REMOTE_INTERVAL;
                        pending
                            .backlog
                            .push(work, Class::Bounded, due, Some(deadline));
                    }
                }
                _ => pending.backlog.push(work, Class::SourceChange, now, None),
            }
        }
        for changed in &detection.changed {
            if !swept.contains(changed.repository.as_str()) {
                tracing::warn!(
                    repository = %changed.repository,
                    "a change reported for a repository the sweep didn't report is ignored"
                );
                continue;
            }
            // Read when a destination selects the repository again, by its catch-up.
            if !selected.read.contains(&changed.repository) {
                continue;
            }
            if changed.kind == ObjectKind::Relation {
                if changed.issues.is_empty() {
                    continue;
                }
                pending
                    .relations
                    .entry(changed.repository.clone())
                    .or_default()
                    .extend(changed.issues.iter().cloned());
            }
            if matches!(
                changed.kind,
                ObjectKind::Issue
                    | ObjectKind::Label
                    | ObjectKind::Milestone
                    | ObjectKind::Release
                    | ObjectKind::Relation
            ) {
                let work = Work::Read(changed.repository.clone(), changed.kind);
                pending.backlog.push(work, Class::SourceChange, now, None);
            }
        }
        // An issue gone is found again after a restart, which lost what the backlog held.
        for swept in &detection.repositories {
            if selected.read.contains(&swept.repository.origin.key) {
                self.queue_missing(pending, swept, 0, now)?;
            }
        }
        let mut slots = vec![(Slot::ActorCheck, String::new())];
        let issues = Slot::Reconciliation(ObjectKind::Issue);
        slots.extend(reconciled.iter().map(|key| (issues, key.to_string())));
        for (slot, slot_scope) in slots {
            let interval = slot.interval(self.config);
            let name = slot.name();
            let due = match self.store.due(&source.instance, &slot_scope, &name)? {
                Some(due) => due,
                None => {
                    let first = slot.first_due(&source.instance, &slot_scope, now, interval);
                    self.store
                        .set_due(&source.instance, &slot_scope, &name, first)?;
                    first
                }
            };
            if due <= now {
                let work = Work::Slot(slot, slot_scope);
                pending
                    .backlog
                    .push(work, Class::Bounded, due, Some(due + interval));
            }
        }
        Ok(())
    }

    /// Works a sync's backlog in priority order (ENG-7, ENG-8). Each pass is estimated
    /// first, and its actual cost recorded (ENG-6). Until the cycle's end, a pass runs only
    /// if its corrected estimate fits each budget it spends, past what `keep`, the sweep's
    /// cost, holds back for the sweeps to come; once a pass doesn't fit a bucket, no pass
    /// after it spends that bucket this cycle, so that priority holds within a budget, and
    /// what waits runs in a later cycle (ENG-9). Returns what the work spent.
    pub(super) async fn work(
        &mut self,
        (sync, source): (&str, &Connected),
        repositories: &BTreeMap<&str, &Swept>,
        pending: &mut Pending,
        reads: &mut Reads,
        keep: &Costs,
        until: Until,
    ) -> Result<Costs, Error> {
        let cycle = self.config.cycle();
        let now = self.clock.now();
        let mut order: VecDeque<Work> = {
            let (ledger, estimates) = (&self.ledger, &pending.estimates);
            pending.backlog.order(now, |work, _| {
                let costs = estimates.get(work).cloned().unwrap_or_default();
                ledger.time_to_finish(&source.instance, &costs, cycle)
            })
        }
        .into();
        let known = self.known_counts(source)?;
        let mut closed: BTreeSet<String> = BTreeSet::new();
        let mut spent_on_work = Costs::new();
        while let Some(work) = order.pop_front() {
            if until.passed(self.clock.now()) || self.stopping() {
                break;
            }
            let spends = |costs: &Costs| -> Vec<String> {
                costs
                    .iter()
                    .filter(|(_, cost)| **cost > 0)
                    .map(|(bucket, _)| bucket.clone())
                    .collect()
            };
            // Work waiting on a budget already full this cycle isn't estimated again.
            if pending
                .estimates
                .get(&work)
                .is_some_and(|costs| spends(costs).iter().any(|b| closed.contains(b)))
            {
                continue;
            }
            let Some(kind) = pass_kind(&work) else {
                pending.backlog.remove(&work);
                if let Work::Slot(slot, scope) = &work {
                    self.fire(source, *slot, scope)?;
                }
                continue;
            };
            let swept = work
                .repository()
                .and_then(|key| repositories.get(key).copied());
            let Some(swept) = swept else {
                pending.forget(&work);
                continue;
            };
            // A daily check another sync of the source ran meanwhile isn't due any more.
            let daily = pending
                .backlog
                .get(&work)
                .is_some_and(|task| task.class == Class::Bounded);
            if matches!(work, Work::Refs(_)) && daily && !self.daily_check_due(swept)? {
                pending.backlog.remove(&work);
                pending.estimates.remove(&work);
                continue;
            }
            let estimated = match &work {
                Work::Read(key, object_kind) => {
                    let full = *object_kind != ObjectKind::Issue
                        || self
                            .store
                            .cursor(&source.instance, key, ObjectKind::Issue)?
                            .is_none();
                    let pass = Pass::List {
                        object_kind: *object_kind,
                        repository: swept.repository.origin.clone(),
                        known: match object_kind {
                            // The issues it names, and no other.
                            ObjectKind::Relation => pending.relations_of(key).len() as u64,
                            _ => known
                                .get(&(key.clone(), *object_kind))
                                .copied()
                                .unwrap_or(0),
                        },
                        full: Some(full),
                    };
                    self.estimate(source, pass).await
                }
                Work::Missing(_) => {
                    let pass = self.missing_pass(swept)?;
                    self.estimate(source, pass).await
                }
                Work::Slot(..) => {
                    let pass = self.reconciliation_pass(swept)?;
                    self.estimate(source, pass).await
                }
                _ => self.refs_estimate(source, swept)?,
            };
            let corrected = self.ledger.corrected(&source.instance, kind, &estimated);
            pending.estimates.insert(work.clone(), corrected.clone());
            if let Until::Deadline(_) = until {
                let budgets = self.pacing.budgets();
                let fits = corrected.iter().all(|(bucket, cost)| {
                    let keep = keep.get(bucket).copied().unwrap_or(0);
                    !closed.contains(bucket)
                        && budgets
                            .headroom(
                                &source.instance,
                                &source.credential_key,
                                bucket,
                                keep,
                                cycle,
                            )
                            .is_none_or(|headroom| headroom.fits(*cost))
                });
                if !fits {
                    closed.extend(spends(&corrected));
                    continue;
                }
            }
            let task = pending.backlog.remove(&work);
            pending.estimates.remove(&work);
            let before = self.spent(source);
            let done = match &work {
                Work::Read(_, ObjectKind::Issue) => {
                    let (issues, labels) = (&mut reads.issues, &reads.labels);
                    let read = self
                        .read_issues((sync, source), swept, issues, labels)
                        .await;
                    // What it read, or couldn't, explains how many the source counts, but for
                    // those gone.
                    let key = &swept.repository.origin.key;
                    let unread = reads.issues.unread.get(key).copied().unwrap_or(0);
                    if self.queue_missing(pending, swept, unread, self.clock.now())? {
                        order.push_back(Work::Missing(key.clone()));
                    }
                    read
                }
                Work::Read(_, ObjectKind::Label) => {
                    self.read_labels(source, swept, &reads.labels).await
                }
                Work::Read(_, ObjectKind::Milestone) => {
                    let milestones = &reads.milestones;
                    self.read_milestones(source, swept, milestones).await
                }
                Work::Read(_, ObjectKind::Release) => {
                    let releases = &reads.releases;
                    self.read_releases(source, swept, releases).await
                }
                Work::Read(key, ObjectKind::Relation) => {
                    let issues = pending.relations_of(key);
                    let read = self.read_relations((sync, source), swept, issues).await;
                    if read {
                        pending.relations.remove(key);
                    }
                    read
                }
                Work::Missing(_) => self.confirm_missing((sync, source), swept).await,
                Work::Slot(slot, key) => {
                    let reconciled = self.reconcile((sync, source), swept).await;
                    if reconciled != Reconciled::Unfinished {
                        self.fire(source, *slot, key)?;
                    }
                    // What changed is read as any other change is, and in this cycle.
                    let read = Work::Read(key.clone(), ObjectKind::Issue);
                    if reconciled == Reconciled::Changed && pending.backlog.get(&read).is_none() {
                        let now = self.clock.now();
                        let class = Class::SourceChange;
                        pending.backlog.push(read.clone(), class, now, None);
                        order.push_back(read);
                    }
                    reconciled != Reconciled::Unfinished
                }
                Work::Read(..) => true,
                Work::Refs(_) => {
                    let now = self.clock.now();
                    let refreshed = self.refresh_source((sync, source), swept, now).await;
                    if let Err(error) = &refreshed {
                        tracing::warn!(
                            repository = %swept.repository.origin.key,
                            "the source's refs weren't read: {error}"
                        );
                        self.failure();
                    } else if task
                        .as_ref()
                        .is_some_and(|task| task.class == Class::Bounded)
                    {
                        *self.report.slots.entry(LS_REMOTE.into()).or_default() += 1;
                    }
                    // A tag created or deleted has the releases listed, in this cycle too: one
                    // published on an old commit may be past those detection reads (GH-15).
                    let key = &swept.repository.origin.key;
                    let releases = Work::Read(key.clone(), ObjectKind::Release);
                    if matches!(refreshed, Ok(true))
                        && !reads.releases.releases.listed(key)
                        && pending.backlog.get(&releases).is_none()
                    {
                        // Detected when the refs were: the sweep's cursor waits for it.
                        let detected = task.as_ref().map_or(now, |task| task.detected.min(now));
                        pending
                            .backlog
                            .push(releases.clone(), Class::SourceChange, detected, None);
                        order.push_back(releases);
                    }
                    refreshed.is_ok()
                }
            };
            // A read that failed waits for the next cycle, and the cursor with it (ENG-19).
            if !done && let Some(task) = task {
                let (class, detected, deadline) = (task.class, task.detected, task.deadline);
                pending
                    .backlog
                    .push(work.clone(), class, detected, deadline);
            }
            let actual = spent_since(&before, &self.spent(source));
            for (bucket, cost) in &actual {
                *spent_on_work.entry(bucket.clone()).or_default() += cost;
            }
            let scope = swept.repository.origin.key.clone();
            self.record_pass(source, kind, &scope, (estimated, actual), !done);
        }
        Ok(spent_on_work)
    }

    /// Records that a cadence's work ran: it falls due again an interval on (ENG-10). Actor
    /// checks have no work of their own yet: their slot keeps its cadence for the work a later
    /// release plugs in. A slot another sync on the instance ran meanwhile isn't due any more.
    fn fire(&mut self, source: &Connected, slot: Slot, scope: &str) -> Result<(), Error> {
        let now = self.clock.now();
        let due = self.store.due(&source.instance, scope, &slot.name())?;
        if due.is_some_and(|due| due > now) {
            return Ok(());
        }
        self.ran(source, slot, scope, now)
    }

    /// Records that a cadence's work ran at `at`: it falls due an interval after the time
    /// it was due, or after `at` if it fell behind by more (ENG-10).
    pub(super) fn ran(
        &mut self,
        source: &Connected,
        slot: Slot,
        scope: &str,
        at: Timestamp,
    ) -> Result<(), Error> {
        let name = slot.name();
        let due = self.store.due(&source.instance, scope, &name)?;
        let next = cadence::next_due(due.unwrap_or(at), at, slot.interval(self.config));
        self.store.set_due(&source.instance, scope, &name, next)?;
        tracing::debug!(instance = %source.instance, slot = %name, %next, "slot ran");
        *self.report.slots.entry(name).or_default() += 1;
        Ok(())
    }

    /// What a refs pass costs, which the engine estimates as it runs Git itself: an
    /// `ls-remote`, and a fetch when the refs were never read or the cache is gone.
    fn refs_estimate(&self, source: &Connected, swept: &Swept) -> Result<Costs, Error> {
        if !source.git_bucket {
            return Ok(Costs::new());
        }
        let origin = &swept.repository.origin;
        let fresh = self.store.source_refs(origin)?.is_none() || !self.cached(origin);
        Ok(Costs::from([(
            GIT_BUCKET.to_string(),
            1 + u64::from(fresh),
        )]))
    }

    /// Whether a repository's daily `ls-remote` is due: its refs were read a day ago or
    /// more, and nothing else made them due sooner.
    fn daily_check_due(&self, swept: &Swept) -> Result<bool, Error> {
        let origin = &swept.repository.origin;
        let now = self.clock.now();
        Ok(match self.store.source_refs(origin)? {
            Some(recorded) if !swept.refs_moved && self.cached(origin) => {
                recorded.checked_at + LS_REMOTE_INTERVAL <= now
            }
            _ => true,
        })
    }

    /// Whether the Git cache holds a repository's clone.
    fn cached(&self, origin: &Origin) -> bool {
        self.cache(origin).join("HEAD").exists()
    }

    /// How many objects of each kind the state holds per repository of the source.
    fn known_counts(
        &self,
        source: &Connected,
    ) -> Result<BTreeMap<(String, ObjectKind), u64>, Error> {
        Ok(self
            .store
            .known(&source.instance)?
            .into_iter()
            .map(|known| ((known.repository, known.kind), known.count))
            .collect())
    }
}

/// What a report counts each repository's daily `ls-remote` as (GIT-6).
const LS_REMOTE: &str = "ls_remote";

/// What was spent on each bucket between two readings.
pub(super) fn spent_since(before: &Costs, after: &Costs) -> Costs {
    after
        .iter()
        .map(|(bucket, cost)| {
            let before = before.get(bucket).copied().unwrap_or(0);
            (bucket.clone(), cost.saturating_sub(before))
        })
        .filter(|(_, cost)| *cost > 0)
        .collect()
}

/// The kind of pass a task runs, if it runs one.
fn pass_kind(work: &Work) -> Option<PassKind> {
    match work {
        Work::Refs(_) => Some(PassKind::Refs),
        Work::Read(_, kind) => Some(PassKind::List(*kind)),
        Work::Missing(_) => Some(PassKind::Keys(ObjectKind::Issue)),
        Work::Slot(Slot::Reconciliation(kind), _) => Some(PassKind::Reconciliation(*kind)),
        Work::Slot(..) => None,
    }
}
