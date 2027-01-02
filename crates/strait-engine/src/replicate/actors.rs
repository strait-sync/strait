// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Actor checks (ENG-10, GH-25, ADR 0008): the Actors that synced objects credit are asked for
//! by their ids, a batch at a time, each batch a pass of its own within the budgets. Another
//! login is a rename. One whose account the source no longer finds is told from a suspended one
//! by a read of an object crediting them: a deleted account's objects went to `ghost`. Either
//! way every copy crediting the Actor is behind then, for the queues to write again (ENG-56).

use std::collections::{BTreeMap, BTreeSet};

use jiff::{SignedDuration, Timestamp};
use strait_sdk::model::{Actor, ActorKind, ObjectKind, Origin};
use strait_sdk::protocol::{Actors, CheckedActor, Outcome, Pass, Swept};

use super::backlog::{Pending, Reads, Work, spent_since};
use super::copies::Fetched;
use super::issues::credited;
use super::spending::Spending;
use super::{Connected, Run, outcome_error};
use crate::schedule::{Class, PassKind, Slot};
use crate::store::{ActorStore, Crediting, DeletionStore, ScheduleStore, ToCheck};
use crate::{ConnectorOperation, Error};

/// How often the Actors are checked who can't be with the others: every one of them where the
/// source is asked for each alone (GH-26), and one whose account is gone while their objects
/// still credit them (ADR 0008).
const DAILY: SignedDuration = SignedDuration::from_hours(24);

/// What a pass came to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Done,
    /// The next pass goes on from there: more Actors to ask for, or another object to read.
    More,
    /// The next cycle tries again.
    Failed,
}

impl Run<'_> {
    /// Works one task on the source's Actors, if the budgets allow it: the next batch of a
    /// check, or the read that says what became of one whose account is gone. Returns the tasks
    /// to work next.
    pub(super) async fn work_on_actors(
        &mut self,
        (sync, source): (&str, &Connected),
        repositories: &BTreeMap<&str, &Swept>,
        (pending, reads): (&mut Pending, &mut Reads),
        (work, kind): (&Work, PassKind),
        spending: &mut Spending<'_>,
    ) -> Result<Vec<Work>, Error> {
        let started = self.clock.now();
        let (pass, crediting) = match work {
            Work::Actor(actor) => {
                let read = pending.read.iter().map(String::as_str);
                let read = read.filter(|key| repositories.contains_key(key)).collect();
                let Some(crediting) = self.store.crediting(&source.instance, *actor, &read)? else {
                    pending.take(work);
                    return Ok(Vec::new());
                };
                (self.telling_pass(source, &crediting)?, Some(crediting))
            }
            _ => match self.check_pass(source, started)? {
                Some(pass) => (pass, None),
                None => {
                    pending.take(work);
                    self.fire((sync, source), Slot::ActorCheck, "", started)?;
                    return Ok(Vec::new());
                }
            },
        };
        let estimated = self.estimate(source, pass).await;
        let corrected = self.ledger.corrected(&source.instance, kind, &estimated);
        pending.estimated(work, corrected.clone());
        if !spending.fits(source, &corrected) {
            return Ok(Vec::new());
        }
        let task = pending.take(work);
        let before = self.spent(source);
        let (what, step) = match (work, &crediting) {
            (Work::Actor(actor), Some(crediting)) => {
                let swept = repositories[crediting.repository.as_str()];
                let step = self.tell_missing((sync, source), swept, reads, (*actor, crediting));
                ("an Actor whose account is gone wasn't told of", step.await)
            }
            _ => {
                let step = self.check((sync, source), started).await;
                ("the source's Actors weren't checked", step)
            }
        };
        let step = step.unwrap_or_else(|error| {
            tracing::warn!(instance = %source.instance, "{what}: {error}");
            self.failure();
            Step::Failed
        });
        let mut next = Vec::new();
        if step == Step::More {
            next.push(work.clone());
        }
        if let Some(task) = task.filter(|_| step != Step::Done) {
            pending.put_back(work, &task);
        }
        next.extend(self.queue_missing_actors(source, pending, self.clock.now())?);
        let actual = spent_since(&before, &self.spent(source));
        spending.count(&actual);
        self.record_pass(
            source,
            kind,
            &source.instance,
            (estimated, actual),
            step == Step::Failed,
        );
        Ok(next)
    }

    /// Queues the read that tells what became of each Actor whose account the source no longer
    /// has, for those that an object of the repositories the sync reads credits: another sync's
    /// objects are its own to read. Returns those newly queued.
    pub(super) fn queue_missing_actors(
        &self,
        source: &Connected,
        pending: &mut Pending,
        now: Timestamp,
    ) -> Result<Vec<Work>, Error> {
        let mut queued = Vec::new();
        for actor in self.store.missing_actors(&source.instance)? {
            let work = Work::Actor(actor);
            let read: BTreeSet<&str> = pending.read.iter().map(String::as_str).collect();
            if pending.backlog.get(&work).is_none()
                && let Some(_) = self.store.crediting(&source.instance, actor, &read)?
            {
                let deadline = now + Slot::ActorCheck.interval(self.config);
                pending
                    .backlog
                    .push(work.clone(), Class::Bounded, now, Some(deadline));
                queued.push(work);
            }
        }
        Ok(queued)
    }

    /// The pass the next batch of a check is; none when there is no one to check, or when a sync
    /// of the same source checked them all meanwhile.
    fn check_pass(&self, source: &Connected, now: Timestamp) -> Result<Option<Pass>, Error> {
        let due = self
            .store
            .due(&source.instance, "", &Slot::ActorCheck.name())?;
        if due.is_some_and(|due| due > now) {
            return Ok(None);
        }
        let known = self.store.actors_to_check(&source.instance, now)?.ids.len() as u64;
        let cursor = self.store.actors_cursor(&source.instance)?;
        Ok((known > 0).then_some(Pass::Actors { known, cursor }))
    }

    /// The pass that reads an object to tell what became of an Actor it credits: a release is
    /// read with its repository's others, and any other object on its own.
    fn telling_pass(&self, source: &Connected, crediting: &Crediting) -> Result<Pass, Error> {
        let object_kind = crediting.origin.kind;
        let repository = Origin {
            kind: ObjectKind::Repository,
            key: crediting.repository.clone(),
            ..crediting.origin.clone()
        };
        if object_kind != ObjectKind::Release {
            return Ok(Pass::Read {
                comments: None,
                object_kind,
                repository,
            });
        }
        let known = self.known_counts(source)?;
        let known = known.get(&(crediting.repository.clone(), object_kind));
        Ok(Pass::List {
            object_kind,
            repository,
            known: known.copied().unwrap_or(0),
            full: Some(true),
        })
    }

    /// Checks the next Actors the source answers for, and records what it says of them before
    /// the cursor past them (ST-14).
    async fn check(
        &mut self,
        (sync, source): (&str, &Connected),
        started: Timestamp,
    ) -> Result<Step, Error> {
        let (instance, now) = (&source.instance, self.clock.now());
        let ToCheck { ids, afresh } = self.store.actors_to_check(instance, now)?;
        let cursor = self.store.actors_cursor(instance)?;
        let asked = Actors {
            ids: ids.clone(),
            afresh,
            cursor: cursor.clone(),
        };
        let answered = source.connector.actors(asked).await;
        let found = match self.settle(source, answered)? {
            Ok(found) => found,
            // The check starts over.
            Err(Outcome::CursorUnusable) if cursor.is_some() => {
                self.store.set_actors_cursor(instance, None)?;
                return Ok(Step::More);
            }
            Err(Outcome::Refused { token_scopes, .. }) if token_scopes.is_empty() => {
                tracing::info!(
                    %instance,
                    "the source checks no Actors: a rename shows once an object is read again"
                );
                self.fire((sync, source), Slot::ActorCheck, "", started)?;
                return Ok(Step::Done);
            }
            Err(outcome) => return Err(outcome_error(ConnectorOperation::Actors, outcome)),
        };
        let asked = |id: &u64| ids.binary_search(id).is_ok();
        let mut actors: Vec<&Actor> = Vec::new();
        for checked in &found.actors {
            let known = match checked {
                CheckedActor::Found { actor } => {
                    actors.push(actor);
                    asked(&actor.id) && actor.instance == *instance
                }
                CheckedActor::Unchanged { id }
                | CheckedActor::Deleted { id }
                | CheckedActor::Unread { id } => asked(id),
            };
            if !known {
                let detail = "an Actor the check didn't ask for".into();
                let outcome = Outcome::ProtocolError { detail };
                return Err(outcome_error(ConnectorOperation::Actors, outcome));
            }
        }
        for actor in self.store.record_actors(&actors, now)? {
            self.report.actors_renamed += 1;
            let objects = self.store.credited(instance, actor)?.len();
            tracing::info!(%instance, actor, objects, "an Actor was renamed");
        }
        for checked in &found.actors {
            match checked {
                CheckedActor::Found { .. } => {}
                CheckedActor::Unchanged { id } => self.store.record_unchanged(instance, *id)?,
                CheckedActor::Deleted { id } => self.store.record_missing(instance, *id, now)?,
                CheckedActor::Unread { id } => {
                    tracing::warn!(%instance, actor = id, "an Actor wasn't checked");
                    self.failure();
                    self.store.check_actor_after(instance, *id, now)?;
                }
            }
        }
        let more = found.more.unwrap_or(false);
        if more && cursor.as_ref() == Some(&found.cursor) {
            let detail = "a check that goes on from where it was".into();
            let outcome = Outcome::ProtocolError { detail };
            return Err(outcome_error(ConnectorOperation::Actors, outcome));
        }
        self.store
            .set_actors_cursor(instance, Some(&found.cursor))?;
        if more {
            return Ok(Step::More);
        }
        self.fire((sync, source), Slot::ActorCheck, "", started)?;
        if found.one_by_one.unwrap_or(false) {
            self.check_daily(source, started)?;
        }
        Ok(Step::Done)
    }

    /// Has the next check of a source that is asked for each Actor alone run in a day, and
    /// reports it (GH-26).
    fn check_daily(&mut self, source: &Connected, started: Timestamp) -> Result<(), Error> {
        let (instance, slot) = (&source.instance, Slot::ActorCheck.name());
        self.store.set_due(instance, "", &slot, started + DAILY)?;
        tracing::warn!(
            %instance,
            "the source's Actors are asked for one by one, and checked daily: a renamed or \
             deleted account shows within a day, not within the attribution bound"
        );
        self.report.actors_one_by_one.insert(instance.clone());
        Ok(())
    }

    /// Reads one object crediting an Actor whose account the source no longer has. One that
    /// shows the ghost in their place says that the account was deleted, and that all the others
    /// went to it too; one that still credits them has them checked again in a day (ADR 0008).
    /// One that merely credits them no more says neither, and the next one is read.
    async fn tell_missing(
        &mut self,
        (sync, source): (&str, &Connected),
        swept: &Swept,
        reads: &mut Reads,
        (actor, crediting): (u64, &Crediting),
    ) -> Result<Step, Error> {
        let instance = &source.instance;
        let read = self.read_credits((sync, source), swept, reads, crediting);
        let Some(credits) = read.await? else {
            self.store.record_unread(instance, actor)?;
            return Ok(Step::Failed);
        };
        let now = self.clock.now();
        if credits.iter().any(|(credited, _)| credited.id == actor) {
            tracing::info!(
                %instance,
                actor,
                "an Actor's account isn't found, and their objects still credit them: checked daily"
            );
            self.store.check_actor_after(instance, actor, now + DAILY)?;
            return Ok(Step::Done);
        }
        let ghost = |credit: &(Actor, &str)| {
            credit.0.kind == ActorKind::Ghost && credit.1 == crediting.role
        };
        if !credits.iter().any(ghost) {
            return Ok(Step::More);
        }
        let objects = self.store.credited(instance, actor)?.len();
        tracing::info!(%instance, actor, objects, "an Actor's account was deleted");
        self.store.record_ghost(instance, actor, now)?;
        self.report.actors_ghosted += 1;
        Ok(Step::Done)
    }

    /// Reads an object again, for its drains too, and returns whom it credits now, as what; none when it
    /// is gone, or can't be read whole, and another read is to say.
    async fn read_credits(
        &mut self,
        (sync, source): (&str, &Connected),
        swept: &Swept,
        reads: &mut Reads,
        crediting: &Crediting,
    ) -> Result<Option<Vec<(Actor, &'static str)>>, Error> {
        let origin = &crediting.origin;
        match (origin.kind, &crediting.parent, crediting.number) {
            (ObjectKind::Issue, _, number) => {
                let read = self.read_issue((sync, source), swept, (origin, number));
                let Fetched::Found(issue) = read.await? else {
                    return Ok(None);
                };
                self.record_issue(&issue)?;
                let credits = credited(&issue).map(|(actor, role)| (actor.clone(), role));
                let credits = credits.collect();
                reads.issues.issues.insert(origin.key.clone(), issue);
                Ok(Some(credits))
            }
            (ObjectKind::Comment, Some(issue), Some(number)) => {
                let issue = Origin {
                    kind: ObjectKind::Issue,
                    key: issue.clone(),
                    ..origin.clone()
                };
                let read = self.read_comment(source, swept, (origin, Some(number)), &issue);
                match read.await? {
                    Fetched::Found(comment) => {
                        self.record_comment(&comment, number)?;
                        let credits = vec![(comment.author.clone(), "author")];
                        reads.issues.comments.insert(origin.key.clone(), comment);
                        Ok(Some(credits))
                    }
                    Fetched::Gone => {
                        self.store.withdraw(origin)?;
                        Ok(None)
                    }
                    Fetched::Unread => Ok(None),
                }
            }
            (ObjectKind::Release, ..) => {
                let repository = &swept.repository.origin.key;
                self.read_releases(source, swept, &reads.releases).await;
                match reads.releases.releases.find(repository, &origin.key) {
                    Fetched::Found(release) => Ok(Some(vec![(release.author, "author")])),
                    _ => Ok(None),
                }
            }
            _ => Ok(None),
        }
    }
}
