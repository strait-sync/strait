// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Rejected copies (ADR 0015). The engine sorts what a destination answers for a copy into
//! one class, from a fixed table a connector never chooses from (ENG-77). A rejected copy
//! gets a rejection record and a `rejected` entry in the sync log, and the rest of its
//! batch goes on. It is skipped, counted in neither lag nor backlog, until something the
//! refusal depended on changes or a person asks (ENG-28, ENG-78); a success deletes the
//! record, with a `cleared` entry. A copy that gets `unavailable` three times in a row from
//! a forge that answers is rejected too, and tried again once a day (ENG-14). One whose write
//! fails alone, a `500` with a read answered right after it, is so at the first: the
//! destination probably can't take it.

use std::collections::BTreeSet;

use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::Outcome;

use super::attachments::logged;
use super::capabilities::Why;
use super::drift::Access;
use super::removals::{WITHDRAWN, of_withdrawn};
use super::repositories::moved;
use super::{Connected, Destination, Run};
use crate::Error;
use crate::render::RENDERING_VERSION;
use crate::store::{
    AttachmentStore, CapabilityStore, DestinationId, Gap, GapStore, Keys, ObjectStore, Queued,
    RecordedCopy, Rejection, RejectionStore, RelationStore, Replica, Work,
};
use crate::sync_log::{CopyOf, Entry, Kind};

/// How many `unavailable`s in a row, from a forge that answers other requests, make a copy
/// rejected (ENG-14).
const POISON: u64 = 3;

/// The class the engine sorts an outcome on a copy into (ENG-77).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Class<'a> {
    /// The instance's origin waits, and the copy is tried again next cycle.
    Transient,
    /// That copy, on that destination, waits for a retry trigger.
    Rejected,
    /// The rejected class too, for a copy: the forge fails on that copy and answers other
    /// requests, so it probably can't take it. Told apart for a write no copy can be set aside
    /// for, which waits for the next cycle (ENG-14).
    Alone,
    /// The capability the account lacks waits, for its scope (ENG-37): the token scopes the
    /// refusal named.
    Capability { token_scopes: &'a [String] },
    /// The repository on that destination waits, once an access check finds it lost.
    Repository,
}

/// The fixed table (ENG-77). A `not_found` whose replica reads is a copy deleted on the
/// destination, drift the next read before write finds. `path_taken` and `namespace_full`
/// are the repository's on provisioning, which sorts its own outcomes. A `refused` naming no
/// scope is the copy's own once [`Run::replica_refuses`] found the role there. The outcomes a
/// destination has no reason to answer for a copy are a connector's bug, set aside like
/// `protocol_error`.
pub(super) fn class(outcome: &Outcome) -> Class<'_> {
    match outcome {
        Outcome::Unavailable | Outcome::UnreadableResponse { .. } | Outcome::RateLimited { .. } => {
            Class::Transient
        }
        Outcome::FailedAlone => Class::Alone,
        Outcome::Refused { token_scopes, .. } if !token_scopes.is_empty() => {
            Class::Capability { token_scopes }
        }
        Outcome::NoAccess | Outcome::NotFound => Class::Repository,
        Outcome::Validation { .. }
        | Outcome::Refused { .. }
        | Outcome::PathTaken
        | Outcome::ProtocolError { .. }
        | Outcome::Incomplete { .. }
        | Outcome::Moved { .. }
        | Outcome::Deleted
        | Outcome::CursorUnusable
        | Outcome::NamespaceFull => Class::Rejected,
    }
}

/// What a write is of, as its outcome is sorted.
#[derive(Debug, Clone, Copy)]
pub(super) struct Subject<'a> {
    pub(super) origin: &'a Origin,
    pub(super) repository: &'a Origin,
    pub(super) replica: &'a Replica,
    /// The key of its copy, if it has one.
    pub(super) copy: Option<&'a str>,
    pub(super) mask: &'a [String],
    pub(super) source_fingerprint: &'a str,
    /// The capability its write takes: its kind, for an object.
    pub(super) capability: &'a str,
    /// Whether it is the stub standing in for a rejected issue (ENG-81).
    pub(super) stands_in: bool,
}

impl Subject<'_> {
    /// Whether the call is a removal, not a write.
    fn removes(&self) -> bool {
        self.source_fingerprint == WITHDRAWN
    }
}

/// What a drain writes of one kind to one replica: its queue, but for the rejected copies
/// nothing changed for.
pub(super) struct Due {
    pub(super) queued: Vec<Queued>,
    /// Of those, the issues still rejected that no stub stands in for yet, or one whose
    /// write was cut short: they are owed the stub alone (ENG-81).
    pub(super) stubs: BTreeSet<String>,
}

/// What becomes of a copy after an outcome in place of a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Sorted {
    /// Tried again next cycle.
    Waits,
    /// Set aside until a retry trigger.
    Rejected,
    /// Its replica is `disconnected` or `missing` now, or moved: this drain writes nothing more
    /// to the path it has it at.
    ReplicaLost,
}

impl Run<'_> {
    /// The objects of `kind` in `repository` whose copies on `destination` are to be written
    /// now, in their queue's order: those the source changed, or those that only render
    /// otherwise, as `work` says. A rejected copy is left out while everything its refusal
    /// depended on stays as it was (ENG-28). A rejection whose copy is no longer behind,
    /// such as an edit the source took back, is cleared: nothing is refused any more.
    ///
    /// Where numbers follow the order of creation again, an issue that left a gap while its
    /// destination gave issues their number stays rejected: it would take another number
    /// (ENG-81, ADR 0015). One deleted at the source before any copy gets its stub, at its
    /// turn, unless a later issue has a copy (ENG-92).
    pub(super) fn due(
        &mut self,
        destination: &Destination,
        repository: &Origin,
        replica: &Replica,
        (kind, work): (ObjectKind, Work),
    ) -> Result<Due, Error> {
        let numbers =
            kind == ObjectKind::Issue && self.numbers_issues(destination, &replica.key.key)?;
        if kind == ObjectKind::Issue && !numbers {
            let copied = self.store.highest_copied(repository, &destination.id)?;
            self.store
                .requeue_deleted(repository, &destination.id, copied.unwrap_or(0))?;
        }
        let queue = self
            .store
            .queue(repository, kind, &destination.id, RENDERING_VERSION)?;
        let mut rejected = self.store.rejections(repository, kind, &destination.id)?;
        let mut due = Due {
            queued: Vec::with_capacity(queue.len()),
            stubs: BTreeSet::new(),
        };
        for queued in queue {
            let rejection = rejected.remove(&queued.origin.key);
            if queued.work != work {
                continue;
            }
            if queued.gap && queued.copy.is_none() && !numbers {
                if rejection.is_none() {
                    self.reject_gap(destination, repository, replica, &queued)?;
                }
                continue;
            }
            let Some(rejection) = rejection else {
                due.queued.push(queued);
                continue;
            };
            if self.retried(
                destination,
                repository,
                replica,
                &rejection,
                &queued.fingerprint,
            )? {
                due.queued.push(queued);
            } else if kind == ObjectKind::Issue
                && !rejection.stub_refused
                && queued.copy.as_ref().map_or(!numbers, unfinished_stub)
            {
                due.stubs.insert(queued.origin.key.clone());
                due.queued.push(queued);
            }
        }
        for rejection in rejected.into_values() {
            let copy = self.store.copy(&rejection.origin, &destination.id)?;
            // One of a copy no queue holds stands as long as the copy does (ENG-75).
            if copy.is_some() && of_withdrawn(&rejection) {
                continue;
            }
            let copy = copy.map(|copy| copy.key.key);
            self.clear_rejection(&destination.id, &rejection.origin, copy)?;
        }
        Ok(due)
    }

    /// Whether a rejected copy is tried again: something its refusal depended on changed
    /// (ENG-78), or it was rejected as `unavailable`, which nothing else would find fixed,
    /// and that was long enough ago (ENG-14). A scope probed for the first time since takes
    /// its hash without a retry: what was known of it isn't what changed.
    pub(super) fn retried(
        &mut self,
        destination: &Destination,
        repository: &Origin,
        replica: &Replica,
        rejection: &Rejection,
        source_fingerprint: &str,
    ) -> Result<bool, Error> {
        let mut keys = self.keys(destination, replica, &rejection.origin, source_fingerprint)?;
        if !rejection.keys.unchanged(&keys) {
            return Ok(true);
        }
        let waited = self.clock.now().duration_since(rejection.last);
        if rejection.is_poison() && waited >= self.config.rejected_retry_interval() {
            return Ok(true);
        }
        if keys.probes != rejection.keys.probes {
            for (scope, hash) in &rejection.keys.probes {
                let now = keys.probes.entry(scope.clone()).or_default();
                if now.is_none() {
                    now.clone_from(hash);
                }
            }
            if keys.probes != rejection.keys.probes {
                let adopted = Rejection {
                    keys,
                    ..rejection.clone()
                };
                self.store.reject(repository, &destination.id, &adopted)?;
            }
        }
        Ok(false)
    }

    /// Has the refused creates of a repository's objects of `kind` tried again: what held the name
    /// of one is about to go, or is kept for the next of that name to take over (ENG-74). Each
    /// keeps its record, so that a refusal for another reason isn't told twice.
    pub(super) fn retry_creates(
        &mut self,
        destination: &Destination,
        repository: &Origin,
        kind: ObjectKind,
    ) -> Result<(), Error> {
        let rejections = self.store.rejections(repository, kind, &destination.id)?;
        for mut rejection in rejections.into_values() {
            let written = self.store.copy(&rejection.origin, &destination.id)?;
            if written.is_none() && !rejection.is_poison() {
                rejection.keys.source_fingerprint.clear();
                self.store.reject(repository, &destination.id, &rejection)?;
            }
        }
        Ok(())
    }

    /// What a refusal of a copy in `replica` depends on, as it is now (ST-8). An issue's
    /// relations count with its source fingerprint, which they are no part of: they are the
    /// source's too, and its body shows them (ENG-52).
    fn keys(
        &self,
        destination: &Destination,
        replica: &Replica,
        origin: &Origin,
        source_fingerprint: &str,
    ) -> Result<Keys, Error> {
        let mut probes = std::collections::BTreeMap::new();
        for scope in destination.scopes(Some(&replica.key.key)) {
            let hash = self.store.probe_hash(&scope)?;
            probes.insert(scope, hash);
        }
        let relations = match origin.kind {
            ObjectKind::Issue => self.store.relations_shown(&destination.id.sync, origin)?,
            _ => Vec::new(),
        };
        let source_fingerprint = match relations.as_slice() {
            [] => source_fingerprint.to_string(),
            relations => strait_sdk::fingerprint::of(&(source_fingerprint, relations)),
        };
        Ok(Keys {
            source_fingerprint,
            rendering_version: RENDERING_VERSION,
            connector_version: destination.connected.connector.manifest().version,
            probes,
            config: destination.section_hash.clone(),
        })
    }

    /// Whether a forge answers: none of its origins is in a run of failures. Asked before a
    /// call, it tells a copy that fails alone from a forge that is down (ENG-14).
    pub(super) fn answers(&self, connected: &Connected) -> bool {
        let backoff = self.pacing.backoff();
        !connected
            .transport
            .origins()
            .iter()
            .any(|origin| backoff.failing(&origin.ascii_serialization()))
    }

    /// Sorts what a call for a copy answered in place of a result, `answered` telling
    /// whether the forge answered other requests before it, and does what its class asks
    /// (ENG-77).
    pub(super) async fn sort(
        &mut self,
        destination: &Destination,
        write: &Subject<'_>,
        outcome: &Outcome,
        answered: bool,
    ) -> Result<Sorted, Error> {
        // The stub in a rejected issue's place isn't given up at the first: the numbers after it
        // would shift for good (ENG-81). It is counted as a copy its forge gave no answer for.
        let stub_alone = write.stands_in && *outcome == Outcome::FailedAlone;
        let unavailable = *outcome == Outcome::Unavailable || stub_alone;
        if !unavailable {
            // Another answer: its `unavailable`s are no longer in a row (ENG-14).
            self.store
                .forget_unavailable(write.origin, &destination.id)?;
        }
        let class = match class(outcome) {
            Class::Alone if stub_alone => Class::Transient,
            class => class,
        };
        match class {
            Class::Rejected | Class::Alone => {
                if matches!(outcome, Outcome::Refused { .. })
                    && self
                        .replica_refuses(destination, write.replica, write.capability)
                        .await?
                {
                    return Ok(Sorted::Waits);
                }
                if self.answered_elsewhere(destination, write).await? {
                    return Ok(Sorted::ReplicaLost);
                }
                self.reject(destination, write, outcome)?;
                return Ok(Sorted::Rejected);
            }
            Class::Transient => {
                if !unavailable || !answered {
                    // The origin's failure, not the copy's: it doesn't count.
                } else if self.poisonous(destination, write)? {
                    if self.answered_elsewhere(destination, write).await? {
                        return Ok(Sorted::ReplicaLost);
                    }
                    self.reject(destination, write, outcome)?;
                    return Ok(Sorted::Rejected);
                }
            }
            // The account can't write the kind there: the capability waits, not the copy
            // (FJ-6).
            Class::Capability { token_scopes } => {
                let why = Why::Refused { token_scopes };
                let replica = Some(write.replica.key.key.as_str());
                if self.downgrade(destination, replica, write.capability, why)? {
                    self.failure();
                }
                return Ok(Sorted::Waits);
            }
            Class::Repository => {
                let access = self
                    .check_access(destination, write.repository, write.replica)
                    .await?;
                match access {
                    Access::Readable => {}
                    Access::Lost => return Ok(Sorted::ReplicaLost),
                    Access::Moved => {
                        self.left_behind(destination, write.repository);
                        return Ok(Sorted::ReplicaLost);
                    }
                    // Logged and counted by the check.
                    Access::Unknown => return Ok(Sorted::Waits),
                }
            }
        }
        let done = if write.removes() {
            "removed"
        } else {
            "written"
        };
        tracing::warn!(
            object = logged(write.origin),
            kind = %write.origin.kind,
            repository = %write.repository.key,
            destination = %destination.id.destination,
            "the copy wasn't {done}, and is tried again next cycle: {outcome}"
        );
        self.failure();
        Ok(Sorted::Waits)
    }

    /// Whether the replica isn't at the path a copy was asked at: another repository may have
    /// answered for it, and the copy isn't set aside for that (ENG-32). One that can't be read
    /// tells nothing.
    async fn answered_elsewhere(
        &mut self,
        destination: &Destination,
        write: &Subject<'_>,
    ) -> Result<bool, Error> {
        let read = self.read_replica(destination, write.replica).await?;
        let elsewhere = read.is_ok_and(|current| moved(write.replica, &current));
        if elsewhere {
            self.left_behind(destination, write.repository);
        }
        Ok(elsewhere)
    }

    /// Whether a copy that got `unavailable` from a forge that answers got it as many times
    /// in a row as sets it aside (ENG-14). One already set aside for it failed its daily
    /// retry, and stays so.
    pub(super) fn poisonous(
        &mut self,
        destination: &Destination,
        write: &Subject<'_>,
    ) -> Result<bool, Error> {
        if !write.stands_in {
            let earlier = self.store.rejection(write.origin, &destination.id)?;
            if earlier.is_some_and(|earlier| earlier.is_poison()) {
                return Ok(true);
            }
        }
        let attempts = self
            .store
            .count_unavailable(write.origin, &destination.id)?;
        Ok(attempts >= POISON)
    }

    /// Logs a rejection, and counts it unless the copy was refused so `again`.
    fn note_rejected(
        &mut self,
        destination: &Destination,
        write: &Subject<'_>,
        outcome: &Outcome,
        field: Option<String>,
        again: bool,
    ) -> Result<(), Error> {
        if !again {
            // An attachment's key there may open the file to whoever has it: no entry names it.
            let named = write.origin.kind != ObjectKind::Attachment;
            let key = write.copy.filter(|_| named).map(str::to_string);
            let entry = Entry {
                origin: Some(write.origin.clone()),
                copy: Some(copy_on(&destination.id, key)),
                field,
                after: Some(recorded(outcome).to_string()),
                ..Entry::new(Kind::Rejected, self.clock.now())
            };
            self.log.append(&entry).map_err(Error::Log)?;
            self.report.rejected += 1;
        }
        let why = match class(outcome) {
            Class::Alone | Class::Transient => {
                "set aside: the copy is tried again in a day, or once something changes or with \
                 `strait retry`"
            }
            _ => {
                "rejected: the destination refused the copy, which waits for something to change \
                 or for `strait retry`"
            }
        };
        tracing::warn!(
            object = logged(write.origin),
            kind = %write.origin.kind,
            destination = %destination.id.destination,
            "{why}: {outcome}"
        );
        Ok(())
    }

    /// Logs an asset or an attachment that what holds it syncs without, `field` what of it was
    /// lost, and counts it unless it was lost so `again` (ENG-39).
    fn note_lost_file(
        &mut self,
        destination: &Destination,
        write: &Subject<'_>,
        outcome: &Outcome,
        field: Option<String>,
        again: bool,
    ) -> Result<(), Error> {
        tracing::warn!(
            object = logged(write.origin),
            kind = %write.origin.kind,
            repository = %write.repository.key,
            destination = %destination.id.destination,
            field = field.as_deref(),
            "degraded: the file isn't copied, until something changes or `strait retry`: \
             {outcome}"
        );
        if !again {
            let entry = Entry {
                origin: Some(write.origin.clone()),
                copy: Some(copy_on(&destination.id, None)),
                field,
                ..Entry::new(Kind::Degraded, self.clock.now())
            };
            self.log.append(&entry).map_err(Error::Log)?;
            *if write.origin.kind == ObjectKind::Asset {
                &mut self.report.assets_degraded
            } else {
                &mut self.report.attachments_degraded
            } += 1;
        }
        Ok(())
    }

    /// Sets a copy aside (ENG-78): its `rejected` entry, then its record. A copy refused
    /// again with the same outcome keeps its first time, takes fresh keys and logs nothing
    /// (ST-26). A stub refused in its issue's place is only noted on the issue's record:
    /// the numbers after it shift (ENG-81). An asset or an attachment whose create fails is
    /// degraded rather than rejected: a loss its own value makes, logged as such (ENG-39).
    pub(super) fn reject(
        &mut self,
        destination: &Destination,
        write: &Subject<'_>,
        outcome: &Outcome,
    ) -> Result<(), Error> {
        let earlier = self.store.rejection(write.origin, &destination.id)?;
        if write.stands_in {
            tracing::warn!(
                object = %write.origin.key,
                destination = %destination.id.destination,
                "the stub in place of a rejected issue was refused too, and later numbers \
                 shift: {outcome}"
            );
            return self.no_stub(destination, write.repository, write.origin);
        }
        let now = self.clock.now();
        let file = [ObjectKind::Asset, ObjectKind::Attachment].contains(&write.origin.kind);
        let lost_file = file && write.copy.is_none();
        let field = match lost_file {
            true => Some(lost(outcome).to_string()),
            false => field(outcome, write.mask),
        };
        let again = earlier
            .as_ref()
            .is_some_and(|earlier| earlier.outcome == recorded(outcome) && earlier.field == field);
        if lost_file {
            self.note_lost_file(destination, write, outcome, field.clone(), again)?;
        } else {
            self.note_rejected(destination, write, outcome, field.clone(), again)?;
        }
        let rejection = Rejection {
            origin: write.origin.clone(),
            outcome: recorded(outcome).to_string(),
            field,
            keys: self.keys(
                destination,
                write.replica,
                write.origin,
                write.source_fingerprint,
            )?,
            first: earlier.map_or(now, |earlier| earlier.first),
            last: now,
            stub_refused: false,
        };
        // Where issues keep their source's number, that of one with no copy stays free, and a
        // retry gives it (ENG-81, GL-22). Before the rejection: a stop between the two must
        // not leave an issue rejected whose number nothing keeps.
        if write.origin.kind == ObjectKind::Issue
            && write.copy.is_none()
            && self.numbers_issues(destination, &write.replica.key.key)?
        {
            self.store
                .leave_gap(write.origin, &destination.id, Gap::Refused)?;
        }
        self.store
            .reject(write.repository, &destination.id, &rejection)?;
        Ok(())
    }

    /// Rejects again an issue that left a gap and whose record a person's retry cleared: the
    /// account lost the role that gives it its number (ENG-81).
    fn reject_gap(
        &mut self,
        destination: &Destination,
        repository: &Origin,
        replica: &Replica,
        queued: &Queued,
    ) -> Result<(), Error> {
        let subject = Subject {
            origin: &queued.origin,
            repository,
            replica,
            copy: None,
            mask: &[],
            source_fingerprint: &queued.fingerprint,
            capability: queued.origin.kind.as_str(),
            stands_in: false,
        };
        let outcome = Outcome::refused("the role that gives an issue its source's number");
        self.reject(destination, &subject, &outcome)
    }

    /// After the destination took a copy, or was found holding it at `key`: it is rejected no
    /// more (ENG-78), and its `unavailable`s are no longer in a row (ENG-14). A stub taken
    /// in an issue's place leaves the issue rejected.
    pub(super) fn accepted(
        &mut self,
        destination: &Destination,
        write: &Subject<'_>,
        key: &str,
    ) -> Result<(), Error> {
        self.store
            .forget_unavailable(write.origin, &destination.id)?;
        if write.stands_in {
            return Ok(());
        }
        self.clear_rejection(&destination.id, write.origin, Some(key.to_string()))
    }

    /// Notes on a rejected issue's record that no stub keeps its number: the destination
    /// refused one, and isn't sent another until the issue is tried again (ENG-81).
    pub(super) fn no_stub(
        &mut self,
        destination: &Destination,
        repository: &Origin,
        issue: &Origin,
    ) -> Result<(), Error> {
        if let Some(rejection) = self.store.rejection(issue, &destination.id)? {
            let noted = Rejection {
                stub_refused: true,
                ..rejection
            };
            self.store.reject(repository, &destination.id, &noted)?;
        }
        Ok(())
    }

    /// Deletes a copy's rejection record, if it has one, its `cleared` entry first (ENG-78).
    /// An attachment has no copy that waits: the texts that embed it are rendered again.
    pub(crate) fn clear_rejection(
        &mut self,
        destination: &DestinationId,
        origin: &Origin,
        copy: Option<String>,
    ) -> Result<(), Error> {
        let Some(rejection) = self.store.rejection(origin, destination)? else {
            return Ok(());
        };
        // The texts that embed an attachment wait for its upload, never for its removal.
        let embeds = origin.kind == ObjectKind::Attachment && !of_withdrawn(&rejection);
        let entry = Entry {
            origin: Some(origin.clone()),
            copy: Some(copy_on(destination, copy)),
            field: rejection.field,
            before: Some(rejection.outcome),
            ..Entry::new(Kind::Cleared, self.clock.now())
        };
        self.log.append(&entry).map_err(Error::Log)?;
        self.store.clear_rejection(origin, destination)?;
        if embeds {
            self.store.requeue_embedding(origin, destination)?;
        }
        Ok(())
    }
}

/// The outcome a record and a sync-log entry keep. One that failed alone is kept as the third
/// `unavailable` in a row is, with which it shares its daily retry (ENG-14).
fn recorded(outcome: &Outcome) -> &'static str {
    match outcome {
        Outcome::FailedAlone => Outcome::Unavailable.name(),
        outcome => outcome.name(),
    }
}

/// Whether a copy is a rejection stub whose write was cut short, such as before its lock.
fn unfinished_stub(copy: &RecordedCopy) -> bool {
    copy.rejection_stub && (copy.written_fingerprint.is_none() || copy.writing)
}

/// A copy on a destination as a sync-log entry names it: no key yet for a refused create.
pub(super) fn copy_on(destination: &DestinationId, key: Option<String>) -> CopyOf {
    CopyOf {
        sync: destination.sync.clone(),
        destination: destination.destination.clone(),
        key,
    }
}

/// What of a file kept it from being copied: its size or its type, which no write names, or
/// its name, where the outcome says so; its bytes otherwise.
fn lost(outcome: &Outcome) -> &str {
    match outcome {
        Outcome::Validation { field: Some(field) }
            if ["size", "content_type", "name"].contains(&field.as_str()) =>
        {
            field
        }
        _ => "bytes",
    }
}

/// The field an outcome names, of those the write held: a name that isn't one of them may
/// be a forge's text, which is never kept (ST-8).
fn field(outcome: &Outcome, mask: &[String]) -> Option<String> {
    let named: Vec<&String> = match outcome {
        Outcome::Validation { field } => field.iter().collect(),
        Outcome::Incomplete { fields, .. } => fields.iter().collect(),
        _ => Vec::new(),
    };
    let known: Vec<&str> = named
        .into_iter()
        .filter(|named| mask.contains(named))
        .map(String::as_str)
        .collect();
    (!known.is_empty()).then(|| known.join(", "))
}

#[cfg(test)]
mod tests {
    use strait_sdk::protocol::Unreadable;

    use super::*;

    /// ENG-A18 (part): each outcome lands in its class.
    #[test]
    fn each_outcome_lands_in_its_class() {
        let scoped = Outcome::Refused {
            lacking: "a permission".into(),
            token_scopes: vec!["write:issue".into()],
        };
        for (outcome, expected) in [
            (Outcome::Unavailable, Class::Transient),
            (Outcome::from(Unreadable::Truncated), Class::Transient),
            (
                Outcome::RateLimited {
                    retry_after: Some(5),
                },
                Class::Transient,
            ),
            (Outcome::Validation { field: None }, Class::Rejected),
            (Outcome::refused("a permission"), Class::Rejected),
            (Outcome::PathTaken, Class::Rejected),
            (
                Outcome::ProtocolError {
                    detail: "a write answered no result".into(),
                },
                Class::Rejected,
            ),
            (
                Outcome::Incomplete {
                    fields: vec!["body".into()],
                    reason: "a page is missing".into(),
                },
                Class::Rejected,
            ),
            (Outcome::FailedAlone, Class::Alone),
            (Outcome::NoAccess, Class::Repository),
            (Outcome::NotFound, Class::Repository),
        ] {
            assert_eq!(class(&outcome), expected, "{outcome}");
        }
        let token_scopes = ["write:issue".to_string()];
        assert_eq!(
            class(&scoped),
            Class::Capability {
                token_scopes: &token_scopes
            }
        );
    }

    /// ST-8, ST-A8: a field that isn't one Strait wrote is never kept.
    #[test]
    fn only_a_field_the_write_held_is_named() {
        let mask = ["title".to_string(), "body".to_string()];
        let validation = |field: &str| Outcome::Validation {
            field: Some(field.into()),
        };
        assert_eq!(field(&validation("title"), &mask).as_deref(), Some("title"));
        assert_eq!(field(&validation("SENTINEL is too long"), &mask), None);
        let incomplete = Outcome::Incomplete {
            fields: vec!["body".into(), "SENTINEL".into()],
            reason: "a page is missing".into(),
        };
        assert_eq!(field(&incomplete, &mask).as_deref(), Some("body"));
        assert_eq!(field(&Outcome::PathTaken, &mask), None);
    }
}
