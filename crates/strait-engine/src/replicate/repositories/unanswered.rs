// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A replica whose create got no answer: the process was killed between sending it and
//! recording what it made, or the request timed out or got a `5xx` (ENG-83, GIT-28).
//!
//! The marker that says which source repository a replica holds is pushed once the replica is
//! recorded (GIT-20), so that one the state has no record of has none yet. In an organization or
//! a group, the one Strait's account created since, at the path the create asked for, that holds
//! nothing, is the create's: the pending row says so, and nothing is adopted. In a personal
//! namespace the account is a person's too, who may have made it: without its marker it is never
//! taken, and they say which it is (ADR 0017).

use jiff::{SignedDuration, Timestamp};
use strait_sdk::model::{ObjectKind, Origin, Visibility};
use strait_sdk::protocol::{
    CandidatesFound, NamespaceKind, Outcome, ReadCopy, ReplicaKey, ReplicaObject, ReportReason,
    RepositoryPath, Side, Swept,
};

use crate::Error;
use crate::replicate::{Destination, Run, outcome_error};
use crate::store::{NotProvisionedReason, Pending, PendingStore, RefStore};
use crate::{ConnectorOperation, git::MARKER_REF};

/// How long after a create a destination may still not say who made the repository: Forgejo
/// writes its activity feed, which alone tells, from a queue (FJ-38). A path found taken
/// meanwhile may be the create's own.
const UNTOLD: SignedDuration = SignedDuration::from_hours(1);

/// Whether what a create sent at `sent` made may not be told of yet.
pub(super) fn may_be_untold(sent: Timestamp, now: Timestamp) -> bool {
    now.duration_since(sent) < UNTOLD
}

/// What is there of a replica whose create got no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Unanswered {
    /// No create of it is pending, or nothing the destination tells of is what one made: it is
    /// created.
    Nothing,
    /// This, at this visibility.
    Created(ReplicaKey, Visibility),
    /// Nothing says, or a person is to: it isn't created meanwhile.
    Waits,
}

impl Run<'_> {
    /// Looks for the replica an earlier create of it made, if one got no answer.
    pub(super) async fn unanswered_create(
        &mut self,
        destination: &Destination,
        swept: &Swept,
        path: &str,
    ) -> Result<Unanswered, Error> {
        let origin = &swept.repository.origin;
        let kind = ObjectKind::Repository;
        let pending = self.store.pending(origin, kind, &destination.id)?;
        let Some(create) = pending.first() else {
            return Ok(Unanswered::Nothing);
        };
        let found = self
            .find_created(destination, (kind, None), &pending, create.since)
            .await?;
        let found = match found {
            Ok(found) => found,
            Err(outcome) => {
                tracing::warn!(
                    repository = %origin.key,
                    destination = %destination.id.destination,
                    "what became of a replica's create that got no answer couldn't be read: it \
                     waits until it is, so that it isn't created twice: {outcome}"
                );
                self.failure();
                return Ok(Unanswered::Waits);
            }
        };
        let marked = found.candidates.iter();
        let marked = marked.filter(|candidate| candidate.origin.as_ref() == Some(origin));
        if let Some(candidate) = marked.min_by_key(|candidate| &candidate.replica.key) {
            let key = candidate.replica.clone();
            // Its marker is there: the push that put it is settled as any other is.
            let commit = self.marker_commit(swept).await?;
            self.store
                .record_intents(origin, &destination.id, &[(MARKER_REF, Some(&commit))])?;
            return self.found(destination, origin, key).await;
        }
        let Some(key) = unmarked(&found, create) else {
            // The row stays until the create sent again is answered: see `UNTOLD`.
            return Ok(Unanswered::Nothing);
        };
        if destination.namespace.kind == NamespaceKind::User {
            if !key.path.name.eq_ignore_ascii_case(path) {
                // It goes elsewhere now, and what is there is theirs to delete.
                return Ok(Unanswered::Nothing);
            }
            let why = "its path is taken by a repository created with the same account when an \
                       earlier create of the replica got no answer: in a personal namespace, \
                       Strait never takes a repository it can't prove is its own. Delete it, if \
                       it is empty and you didn't create it, and the replica is created";
            let reason = NotProvisionedReason::PathTaken;
            self.report_not_provisioned(destination, origin, reason, why)?;
            return Ok(Unanswered::Waits);
        }
        if !self.holds_nothing(destination, &key.path).await? {
            // Someone's, whatever the create did: it finds the path taken.
            self.store.forget_pending(origin, &destination.id)?;
            return Ok(Unanswered::Nothing);
        }
        self.found(destination, origin, key).await
    }

    /// A replica found, with the visibility it has.
    async fn found(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        key: ReplicaKey,
    ) -> Result<Unanswered, Error> {
        let read = destination
            .connected
            .connector
            .read_copy(ReadCopy {
                kind: ObjectKind::Repository,
                replica: key.clone(),
                copy: None,
                parent: None,
            })
            .await;
        let read = self
            .settle(&destination.connected, read)?
            .map_err(|outcome| outcome_error(ConnectorOperation::ReadCopy, outcome))?;
        let ReplicaObject::Repository(repository) = read else {
            let detail = "a replica's read answered another kind".to_string();
            let outcome = Outcome::ProtocolError { detail };
            return Err(outcome_error(ConnectorOperation::ReadCopy, outcome));
        };
        tracing::info!(
            repository = %origin.key,
            replica = %key.key,
            destination = %destination.id.destination,
            "found the replica a create that got no answer made"
        );
        Ok(Unanswered::Created(key, repository.visibility))
    }

    /// Whether a repository on a destination has no ref at all.
    async fn holds_nothing(
        &self,
        destination: &Destination,
        path: &RepositoryPath,
    ) -> Result<bool, Error> {
        let remote = destination
            .connected
            .git_remote(path, Side::Destination)
            .await?;
        let refs = self
            .git
            .ls_remote(&remote.url, remote.auth.as_ref())
            .await?;
        Ok(refs.is_empty())
    }
}

/// The repository without a marker that Strait's account created where this create asked for one.
fn unmarked(found: &CandidatesFound, create: &Pending) -> Option<ReplicaKey> {
    let asked = create.path.as_ref()?;
    let same = |path: &RepositoryPath| {
        path.owner.eq_ignore_ascii_case(&asked.owner) && path.name.eq_ignore_ascii_case(&asked.name)
    };
    found
        .reported
        .iter()
        .find(|reported| reported.reason == ReportReason::Unmarked && same(&reported.replica.path))
        .map(|reported| reported.replica.clone())
}
