// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What became of the writes nothing answered: the process was killed, or the request timed out
//! or got a `5xx` (ADR 0006, ADR 0015). Each create has a pending row before it is sent. Before it
//! is created again, the destination is asked what Strait's account created in its replica since,
//! and a copy found by its origin marker completes the row (ENG-83). A label and a milestone
//! carry none: theirs is the one that has exactly the fields sent. Such a copy is `writing`, as
//! one whose update got no answer (ENG-84): the next write reads it first.
//!
//! An upload's row is completed by the connector that sends it again, from the files already
//! there (ENG-85), and a repository's in `repositories`.

use std::collections::BTreeSet;

use jiff::{SignedDuration, Timestamp};
use serde::Serialize;
use serde_json::Value;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{MilestoneState, ObjectKind, Origin};
use strait_sdk::protocol::{
    Account, Candidate, CandidatesFound, CopyKey, Find, FindFilter, Outcome, PendingUpload,
    ReplicaKey, ReplicaObject,
};

use super::copies::CopyWrite;
use super::drift::fields;
use super::{Destination, Run};
use crate::Error;
use crate::store::{
    AccountStore, Creating, DeletionStore, Earlier, ObjectStore, Pending, PendingStore, Replica,
    RepositoryStore,
};

/// How far behind the engine's clock a destination's may be: what it created is looked for from
/// that long before the engine sent it. More than was asked for is found then, and nothing is
/// taken for a create's by its time alone.
const CLOCK_SKEW: SignedDuration = SignedDuration::from_mins(5);

/// Whether an outcome says that the destination did nothing of the one request it answers. Any
/// other says nothing of it: the request may have landed, and its answer been lost, or its `500`
/// come after the object was made. Neither says anything of an earlier attempt, nor of the calls
/// before it in the same write: one of those that got a `500` is asked about apart, with
/// `Transport::failed_a_write_since`.
pub(super) fn changed_nothing(outcome: &Outcome) -> bool {
    match outcome {
        Outcome::Unavailable
        | Outcome::FailedAlone
        | Outcome::UnreadableResponse { .. }
        | Outcome::ProtocolError { .. }
        | Outcome::Incomplete { .. } => false,
        Outcome::RateLimited { .. }
        | Outcome::Refused { .. }
        | Outcome::Validation { .. }
        | Outcome::NoAccess
        | Outcome::NotFound
        | Outcome::PathTaken
        | Outcome::NamespaceFull
        | Outcome::Moved { .. }
        | Outcome::Deleted
        | Outcome::CursorUnusable => true,
    }
}

impl Run<'_> {
    /// Looks for what the pending creates of a repository's objects of `kind` made in its
    /// replica: each found is recorded, and each other forgotten, to be created again. Where the
    /// destination can't tell, they stay pending, and none of them is created meanwhile.
    pub(super) async fn settle_creates(
        &mut self,
        destination: &Destination,
        repository: &Origin,
        kind: ObjectKind,
    ) -> Result<(), Error> {
        let pending = self.store.pending(repository, kind, &destination.id)?;
        let Some(first) = pending.iter().map(|pending| pending.since).min() else {
            return Ok(());
        };
        let Some(mut replica) = self
            .store
            .replica(repository, &destination.id)?
            .filter(|replica| replica.authority.writes())
        else {
            return Ok(());
        };
        // Looked for where the replica is now: another repository at the path it had doesn't
        // hold them, and each would be created twice.
        let found = match self.replica_path(destination, &replica).await? {
            Ok(path) => {
                replica.key.path = path;
                let within = Some(&replica.key);
                self.find_created(destination, (kind, within), &pending, first)
                    .await?
            }
            Err(outcome) => Err(outcome),
        };
        let found = match found {
            Ok(found) => found.candidates,
            Err(outcome) => {
                if matches!(outcome, Outcome::NotFound | Outcome::NoAccess) {
                    self.check_access(destination, repository, &replica).await?;
                }
                tracing::warn!(
                    repository = %repository.key,
                    kind = %kind,
                    pending = pending.len(),
                    destination = %destination.id.destination,
                    "what became of creates that got no answer couldn't be read: they wait until \
                     it is, so that nothing is created twice: {outcome}"
                );
                self.failure();
                return Ok(());
            }
        };
        let mut taken = BTreeSet::new();
        for create in &pending {
            self.settle_create(
                destination,
                (repository, &replica),
                create,
                &found,
                &mut taken,
            )?;
        }
        Ok(())
    }

    /// What Strait created since `first`, by any of its accounts there.
    pub(super) async fn find_created(
        &mut self,
        destination: &Destination,
        (kind, replica): (ObjectKind, Option<&ReplicaKey>),
        pending: &[Pending],
        first: Timestamp,
    ) -> Result<Result<CandidatesFound, Outcome>, Error> {
        let sent = pending.iter().map(|one| one.account.as_ref());
        let accounts = self.accounts(destination, sent)?;
        let found = destination
            .connected
            .connector
            .find(Find {
                kind,
                namespace: destination.namespace.clone(),
                replica: replica.cloned(),
                accounts,
                filter: FindFilter::CreatedBySelfSince {
                    since: earliest(first),
                },
            })
            .await;
        self.settle(&destination.connected, found)
    }

    /// Records the copy `create` made, if `found` has it, `taken` those of the creates before it;
    /// forgets the create otherwise.
    fn settle_create(
        &mut self,
        destination: &Destination,
        (repository, replica): (&Origin, &Replica),
        create: &Pending,
        found: &[Candidate],
        taken: &mut BTreeSet<String>,
    ) -> Result<(), Error> {
        let origin = &create.origin;
        let instance = &destination.connected.instance;
        let mut copies: Vec<&CopyKey> = Vec::new();
        for candidate in found.iter().filter(|candidate| is_of(create, candidate)) {
            let Some(copy) = &candidate.copy else {
                continue;
            };
            if !taken.contains(&copy.key)
                && !self.store.is_copy(instance, origin.kind, &copy.key)?
            {
                copies.push(copy);
            }
        }
        // The first created, where a request nobody waited for any more landed after another. An
        // object told by its fields alone may be a person's, there before the create was sent:
        // the last one is Strait's.
        copies.sort_by_key(|copy| (copy.number, copy.key.len(), copy.key.clone()));
        let by_fields = matches!(origin.kind, ObjectKind::Label | ObjectKind::Milestone);
        if by_fields {
            copies.reverse();
        }
        let Some((copy, others)) = copies.split_first() else {
            self.store.forget_pending(origin, &destination.id)?;
            return Ok(());
        };
        if !others.is_empty() && !by_fields {
            tracing::warn!(
                object = %origin.key,
                kind = %origin.kind,
                repository = %repository.key,
                destination = %destination.id.destination,
                others = others.len(),
                "the destination holds several copies of it: Strait keeps the first one up to \
                 date"
            );
        }
        taken.insert(copy.key.clone());
        if !create.rejection_stub {
            // Set aside for a `500` that came after it was made: it is there, and is written as
            // any other from now on.
            self.clear_rejection(&destination.id, origin, Some(copy.key.clone()))?;
        }
        let highest = self.store.highest_number(repository, &destination.id)?;
        // One deleted there and created again took its place: what lived in it is gone.
        let replaced = self.store.copy(origin, &destination.id)?.is_some();
        self.store
            .complete(create, &destination.id, (instance, &replica.key), copy)?;
        if replaced {
            self.forget_held(destination, origin)?;
        }
        tracing::info!(
            object = %origin.key,
            kind = %origin.kind,
            repository = %repository.key,
            destination = %destination.id.destination,
            "found the copy a create that got no answer made"
        );
        if origin.kind != ObjectKind::Issue {
            return Ok(());
        }
        match create.number {
            Some(asked) if self.numbers_issues(destination, &replica.key.key)? => {
                self.report_number_taken(destination, (repository, origin), asked, copy)
            }
            _ => self.report_native_numbers(destination, origin, highest.unwrap_or(0), copy),
        }
    }

    /// Records that a copy is about to be created. For an upload whose earlier attempt got no
    /// answer, what its connector is to look for first (ENG-85).
    pub(super) fn begin_create<T: Serialize + Clone>(
        &mut self,
        destination: &Destination,
        write: &CopyWrite<'_, T>,
    ) -> Result<Option<PendingUpload>, Error> {
        let rendered = serde_json::to_value(write.rendered);
        let rendered = rendered.expect("a schema value always serializes");
        let fingerprint = as_sent(write.origin.kind, rendered, write.mask);
        let creating = Creating {
            origin: write.origin,
            repository: write.repository,
            holder: None,
            account: destination.account.as_ref(),
            fingerprint: Some(&fingerprint),
            field_mask: write.mask,
            rejection_stub: write.stands_in,
            path: None,
        };
        let earlier = self
            .store
            .pend(&creating, &destination.id, self.clock.now())?;
        match earlier.filter(|_| write.file.is_some()) {
            Some(earlier) => {
                let upload = (write.repository, write.origin);
                Ok(Some(self.resumed(destination, upload, &earlier)?))
            }
            None => Ok(None),
        }
    }

    /// An upload to `repository`'s replica of which `earlier` got no answer, as its connector
    /// resumes it. `holder` is the object whose copy is to hold an attachment, or the asset
    /// itself, which its release holds.
    pub(super) fn resumed(
        &self,
        destination: &Destination,
        (repository, holder): (&Origin, &Origin),
        earlier: &Earlier,
    ) -> Result<PendingUpload, Error> {
        Ok(PendingUpload {
            since: earliest(earlier.since),
            accounts: self.accounts(destination, [earlier.account.as_ref()])?,
            taken: self
                .store
                .uploads_beside(repository, holder, &destination.id)?,
        })
    }
}

impl Run<'_> {
    /// Strait's accounts on a destination: the one it has now, then those that `sent` a
    /// create, then every other it has written as on that instance (ST-17).
    fn accounts<'a>(
        &self,
        destination: &Destination,
        sent: impl IntoIterator<Item = Option<&'a Account>>,
    ) -> Result<Vec<Account>, Error> {
        let written = self.store.written_as(&destination.connected.instance)?;
        let mut accounts: Vec<Account> = destination.account.iter().cloned().collect();
        for account in sent.into_iter().flatten().cloned().chain(written) {
            if accounts.iter().all(|known| known.id != account.id) {
                accounts.push(account);
            }
        }
        Ok(accounts)
    }
}

/// The earliest a destination may say that it created what was sent at `sent`.
pub(super) fn earliest(sent: Timestamp) -> Timestamp {
    sent.checked_sub(CLOCK_SKEW).unwrap_or(sent)
}

/// The fingerprint of the fields a create sent, over `mask`. A label and a milestone, which
/// carry no marker, are known by theirs: without the space around a label's name or a
/// milestone's title, which a forge may take off, as GitLab does.
fn as_sent(kind: ObjectKind, mut fields: Value, mask: &[String]) -> String {
    let name = match kind {
        ObjectKind::Label => fields.get_mut("name"),
        ObjectKind::Milestone => fields.get_mut("title"),
        _ => None,
    };
    if let Some(Value::String(name)) = name {
        let space = |c: char| c.is_whitespace() || c == '\0';
        *name = name.trim_matches(space).to_string();
    }
    FieldMask::new(mask).fingerprint(&fields)
}

/// Whether a candidate is the copy a create made: by its marker, or, for an object that carries
/// none, by its fields.
fn is_of(create: &Pending, candidate: &Candidate) -> bool {
    let Some(object) = &candidate.object else {
        return candidate.origin.as_ref() == Some(&create.origin);
    };
    let sent = |object: &ReplicaObject| {
        fields(object).is_some_and(|(kind, value)| {
            kind == create.origin.kind
                && create.fingerprint == Some(as_sent(kind, value, &create.field_mask))
        })
    };
    sent(object)
        || match object {
            // A forge that closes a milestone in a second call may never have got it.
            ReplicaObject::Milestone(milestone) if milestone.state == MilestoneState::Open => {
                let mut closed = milestone.clone();
                closed.state = MilestoneState::Closed;
                sent(&ReplicaObject::Milestone(closed))
            }
            _ => false,
        }
}
