// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Milestones closed at the source, on a destination that takes no issue in a closed one, as
//! GitLab before 19.8, which ignores it without a word (GL-37). There a milestone is created open, its issues
//! are put in it, and it is closed after them (GIT-28): its copy stays queued meanwhile, so that a
//! pass cut short in between leaves the closing to the next. An issue that comes to it once it is
//! closed names it on its fields line (ENG-48), until the milestone is reopened.
//!
//! The closing waits for the issues still to be created, whose milestone isn't known before they
//! are read; for one whose update failed, its own milestone alone does. An issue the destination
//! refused holds none open: it is tried again only once something changes (ENG-78). Nor does one
//! that has a copy and that the source doesn't serve, which it may never do again.

use std::collections::BTreeSet;

use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{Milestone, MilestoneReference, MilestoneState, ObjectKind, Origin};
use strait_sdk::protocol::{ReplicaObject, Swept};

use super::capabilities::{CLOSED_MILESTONE, MILESTONE};
use super::copies::{Fetched, Wrote, closed, wrote};
use super::drift::Found;
use super::issues::IssuesRead;
use super::milestones::{Landing, MilestonesRead, replica_milestone};
use super::rejections::{Sorted, Subject};
use super::{Connected, Destination, Run};
use crate::Error;
use crate::store::{MilestoneStore, ObjectStore, RecordedCopy, Replica, RepositoryStore, Work};

/// The source fingerprint recorded with the copy of a milestone still to be closed: it is
/// queued as long as it has it.
pub(super) const TO_CLOSE: &str = "to-close";

/// The milestones an issue still to be written may be put in, as the drain of the issues left it.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Awaited {
    /// Any of them: what is left to write wasn't read.
    Any,
    /// Those with these keys.
    These(BTreeSet<String>),
}

impl Awaited {
    fn holds(&self, milestone: &Origin) -> bool {
        match self {
            Awaited::Any => true,
            Awaited::These(keys) => keys.contains(&milestone.key),
        }
    }
}

/// Which milestones a replica takes an issue in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Takes {
    /// None: it keeps no milestone on an issue (ENG-37).
    None,
    /// Those that are open, and the one its copy is in already, by its key.
    Open {
        held: Option<String>,
    },
    Any,
}

impl Run<'_> {
    /// Whether an issue can be put in a closed milestone in `replica`.
    pub(super) fn takes_closed_milestones(
        &self,
        destination: &Destination,
        replica: &Replica,
    ) -> Result<bool, Error> {
        let replica = Some(replica.key.key.as_str());
        Ok(!self.lowered(destination, replica, CLOSED_MILESTONE)?)
    }

    /// Reads the milestones' copies of which nothing says whether they are closed, before an issue
    /// is put in one: those an earlier release wrote, and those whose last write got no answer.
    /// The keys of those deleted there, or none where the replica takes no more writes.
    pub(super) async fn look_at_milestones(
        &mut self,
        destination: &Destination,
        repository: &Origin,
        replica: &Replica,
    ) -> Result<Option<BTreeSet<String>>, Error> {
        let mut deleted = BTreeSet::new();
        for unknown in self.store.unknown_milestones(repository, &destination.id)? {
            if self.stopping() {
                break;
            }
            let subject = Subject {
                origin: &unknown.origin,
                repository,
                replica,
                copy: Some(&unknown.copy.key),
                mask: &[],
                source_fingerprint: &unknown.fingerprint,
                capability: ObjectKind::Milestone.as_str(),
                stands_in: false,
            };
            let read = self.read_written(destination, &subject, &unknown.copy, None);
            match read.await? {
                Ok(stored) => {
                    if let Some(closed) = closed(&stored) {
                        self.store
                            .record_closed(&unknown.origin, &destination.id, closed)?;
                    }
                }
                Err(Found::Failed(Sorted::ReplicaLost)) => return Ok(None),
                // Told and counted: its issues name it on their fields line until it is read.
                Err(Found::Failed(_)) => {}
                Err(_) => {
                    self.store
                        .requeue_milestone(&unknown.origin, &destination.id)?;
                    deleted.insert(unknown.origin.key);
                }
            }
        }
        Ok(Some(deleted))
    }

    /// Which milestones the replica takes the issue of `subject` in, whose copy is `copy`. That
    /// copy is read first, into `read`, where its milestone is closed there: it stays in the one
    /// it is in. What became of it instead, where it couldn't be read.
    pub(super) async fn takes_milestone(
        &mut self,
        destination: &Destination,
        subject: &Subject<'_>,
        milestone: Option<&MilestoneReference>,
        copy: Option<&RecordedCopy>,
        read: &mut Option<ReplicaObject>,
    ) -> Result<Result<Takes, Wrote>, Error> {
        if self.lowered(destination, Some(&subject.replica.key.key), MILESTONE)? {
            return Ok(Ok(Takes::None));
        }
        if self.takes_closed_milestones(destination, subject.replica)? {
            return Ok(Ok(Takes::Any));
        }
        let of = match milestone {
            Some(milestone) => self.store.copy(&milestone.origin, &destination.id)?,
            None => None,
        };
        let is_open = of.is_none_or(|of| of.closed == Some(false));
        let Some(copy) = copy.filter(|_| !is_open) else {
            return Ok(Ok(Takes::Open { held: None }));
        };
        if read.is_none() {
            let stored = self.read_written(destination, subject, &copy.key, None);
            match stored.await? {
                Ok(stored) => *read = Some(stored),
                Err(Found::Failed(sorted)) => return Ok(Err(wrote(sorted, false))),
                // Deleted there: its write finds it so, and creates it again.
                Err(_) => {}
            }
        }
        let held = match read {
            Some(ReplicaObject::Issue(issue)) => issue.milestone.clone(),
            _ => None,
        };
        Ok(Ok(Takes::Open { held }))
    }

    /// Brings the copies of the milestones closed at the source up to date, once their issues are
    /// written: each still open there is closed, but those an issue may still be put in, which
    /// `awaited` or the state says. Nothing to do on a destination that takes an issue in a closed
    /// one. Returns whether every one of them is up to date, set aside, or left to its issues.
    pub(super) async fn close_milestones(
        &mut self,
        source: &Connected,
        destination: &Destination,
        swept: &Swept,
        read: &MilestonesRead,
        issues: &IssuesRead,
        awaited: &Awaited,
    ) -> Result<bool, Error> {
        let repository = &swept.repository.origin;
        let Some(replica) = self
            .store
            .replica(repository, &destination.id)?
            .filter(|replica| replica.authority.writes())
        else {
            return Ok(false);
        };
        if self.takes_closed_milestones(destination, &replica)? {
            return Ok(true);
        }
        let queue = (ObjectKind::Milestone, Work::Changes);
        let due = self.due(destination, repository, &replica, queue)?;
        let (mut complete, mut relisted) = (true, false);
        for queued in due.queued {
            if self.stopping() {
                return Ok(false);
            }
            // Any other is written before the issues: one with no copy, one closed there already,
            // and one that couldn't be read, which may be open without the issues kept out of it.
            let Some(copy) = queued
                .copy
                .as_ref()
                .filter(|copy| copy.closed == Some(false))
            else {
                continue;
            };
            let found = self
                .queued_milestone(source, swept, read, &queued, &mut relisted, &mut complete)
                .await;
            let milestone = match found {
                Fetched::Found(milestone) if milestone.state == MilestoneState::Closed => milestone,
                _ => continue,
            };
            let origin = &milestone.origin;
            let sides = (source, destination);
            if awaited.holds(origin) || self.awaits_issue(sides, swept, issues, origin).await? {
                tracing::debug!(
                    milestone = %origin.key,
                    repository = %repository.key,
                    destination = %destination.id.destination,
                    "closed at the source, the milestone stays open until its issues are written"
                );
                continue;
            }
            let place = (repository, &replica, copy);
            let landing = match self
                .land_closed(destination, place, read, &milestone, &queued.fingerprint)
                .await?
            {
                Ok(landing) => landing,
                Err(Wrote::ReplicaLost) => return Ok(false),
                Err(wrote) => {
                    complete &= wrote != Wrote::Failed;
                    continue;
                }
            };
            let place = (repository, &replica, Some(copy));
            match self
                .write_milestone(destination, place, read, &milestone, landing)
                .await?
            {
                Some(up_to_date) => complete &= up_to_date,
                None => return Ok(false),
            }
        }
        Ok(complete)
    }

    /// Whether an issue whose copy is there is still to be put in `milestone`. One the source
    /// doesn't serve isn't: it may never do so again.
    async fn awaits_issue(
        &mut self,
        (source, destination): (&Connected, &Destination),
        swept: &Swept,
        read: &IssuesRead,
        milestone: &Origin,
    ) -> Result<bool, Error> {
        for (issue, number) in self.store.issues_awaiting(milestone, &destination.id)? {
            if read.issues.contains_key(&issue.key) {
                return Ok(true);
            }
            let of = (&issue, number);
            let reading = self.read_issue((&destination.id.sync, source), swept, of);
            let fetched = read
                .reread
                .take(&destination.id.destination, &issue.key, reading);
            if matches!(fetched.await?, Fetched::Found(_)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// How a milestone closed at the source is written before the issues: open, until they are in
    /// it, unless its copy is closed already. What became of it instead, where nothing says
    /// whether it is: written open, it may be reopened. One `deleted` there is created again.
    pub(super) async fn land_before_issues(
        &mut self,
        destination: &Destination,
        (repository, replica, copy): (&Origin, &Replica, Option<&RecordedCopy>),
        read: &MilestonesRead,
        (milestone, source_fingerprint): (&Milestone, &str),
        deleted: &BTreeSet<String>,
    ) -> Result<Result<Landing, Wrote>, Error> {
        let open = Landing {
            read: None,
            to_close: true,
        };
        let Some(copy) = copy else {
            return Ok(Ok(open));
        };
        match copy.closed {
            Some(false) => Ok(Ok(open)),
            Some(true) => {
                let place = (repository, replica, copy);
                self.land_closed(destination, place, read, milestone, source_fingerprint)
                    .await
            }
            None if deleted.contains(&milestone.origin.key) => Ok(Ok(open)),
            None => Ok(Err(Wrote::Failed)),
        }
    }

    /// How the copy of a milestone closed at the source is written closed. It is read first,
    /// unless it holds what is to be written: deleted there, it is created again open, for the
    /// issues it held. What became of it instead, where it couldn't be read.
    async fn land_closed(
        &mut self,
        destination: &Destination,
        (repository, replica, copy): (&Origin, &Replica, &RecordedCopy),
        read: &MilestonesRead,
        milestone: &Milestone,
        source_fingerprint: &str,
    ) -> Result<Result<Landing, Wrote>, Error> {
        let mask = read.mask();
        let mut landing = Landing::default();
        let rendered = FieldMask::new(&mask).fingerprint(&replica_milestone(milestone));
        if copy.written_fingerprint.as_ref() == Some(&rendered) {
            return Ok(Ok(landing));
        }
        let subject = Subject {
            origin: &milestone.origin,
            repository,
            replica,
            copy: Some(&copy.key.key),
            mask: &mask,
            source_fingerprint,
            capability: ObjectKind::Milestone.as_str(),
            stands_in: false,
        };
        let stored = self.read_written(destination, &subject, &copy.key, None);
        match stored.await? {
            Ok(stored) => landing.read = Some(stored),
            Err(Found::Failed(sorted)) => return Ok(Err(wrote(sorted, false))),
            Err(_) => landing.to_close = true,
        }
        Ok(Ok(landing))
    }
}
