// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Milestones: listed whole when detection flags them (GH-14), recorded by their source
//! fingerprint, and written to each replica before its issues, which carry them natively
//! once their copies exist (SCOPE-17, GIT-28, FJ-33).
//!
//! One closed at the source is closed after its issues where the destination takes none in a
//! closed one: `closed_milestones` does that. A milestone queued that this pass didn't read is looked for in a listing of its
//! repository's milestones. What becomes of the copy of one the source no longer lists is in
//! `kept`. A field the destination can't hold whatever its value, such as
//! `closed_at`, which Forgejo stamps itself and GitLab has no place for, is recorded once per
//! capability scope (ADR 0014).

use std::collections::BTreeSet;

use strait_sdk::fingerprint;
use strait_sdk::model::{Milestone, MilestoneState, ObjectKind, Origin, Snapshot};
use strait_sdk::protocol::{List, Outcome, ReplicaMilestone, ReplicaObject, Swept};

use super::copies::{CopyWrite, Fetched, Wrote};
use super::rereads::Listings;
use super::{Connected, Destination, Run, mask, outcome_error, path_of, second};
use crate::store::{
    ObjectRecord, ObjectStore, Queued, RecordedCopy, Replica, RepositoryStore, Uses, Work,
};
use crate::{ConnectorOperation, Error};

/// The fields of a replica milestone, each with the source field it is written from.
const MILESTONE_FIELDS: [(&str, &str); 4] = [
    ("title", "title"),
    ("description", "description"),
    ("state", "state"),
    ("due", "due"),
];

/// The milestones a pass read from its source, by key, and the repositories whose
/// milestones it listed; with the milestone fields the source's probe declared readable.
pub(super) struct MilestonesRead {
    milestones: Listings<Milestone>,
    readable: BTreeSet<String>,
}

impl MilestonesRead {
    pub(super) fn new(readable: BTreeSet<String>) -> Self {
        MilestonesRead {
            milestones: Listings::new(),
            readable,
        }
    }

    /// A milestone copy's field mask: each field the engine writes that the source reads.
    pub(super) fn mask(&self) -> Vec<String> {
        mask(&MILESTONE_FIELDS, &self.readable)
    }
}

/// How a milestone's copy is written.
#[derive(Default)]
pub(super) struct Landing {
    /// The copy as it was just read, if it was.
    pub(super) read: Option<ReplicaObject>,
    /// Whether it is left open for the issues it is to hold, to be closed after them (GL-37).
    pub(super) to_close: bool,
}

/// A milestone's copy as the destination gets it.
pub(super) fn replica_milestone(milestone: &Milestone) -> ReplicaMilestone {
    ReplicaMilestone {
        title: milestone.title.clone(),
        description: milestone.description.clone().unwrap_or_default(),
        state: milestone.state,
        due: milestone.due,
    }
}

impl Run<'_> {
    /// Lists one repository's milestones into `read`, recording each whose source
    /// fingerprint changed. Returns whether every one was recorded: the detection cursor
    /// advances only then (ENG-19).
    pub(super) async fn read_milestones(
        &mut self,
        source: &Connected,
        swept: &Swept,
        read: &MilestonesRead,
    ) -> bool {
        match self.list_milestones(source, swept, read).await {
            Ok(complete) => complete,
            Err(error) => {
                tracing::warn!(
                    repository = %swept.repository.origin.key,
                    "the repository's milestones weren't read: {error}"
                );
                self.failure();
                false
            }
        }
    }

    async fn list_milestones(
        &mut self,
        source: &Connected,
        swept: &Swept,
        read: &MilestonesRead,
    ) -> Result<bool, Error> {
        let repository = &swept.repository.origin;
        let listed = source
            .connector
            .list(List {
                kind: ObjectKind::Milestone,
                repository: repository.clone(),
                path: path_of(&swept.repository),
                cursor: None,
                issues: Vec::new(),
            })
            .await;
        let listed = self
            .settle(source, listed)?
            .map_err(|outcome| outcome_error(ConnectorOperation::List, outcome))?;
        let mut present = BTreeSet::new();
        for snapshot in listed.snapshots {
            match snapshot {
                Snapshot::Milestone(milestone) if milestone.repository == *repository => {
                    self.record_milestone(&milestone)?;
                    present.insert(milestone.origin.key.clone());
                    read.milestones
                        .insert(milestone.origin.key.clone(), milestone);
                }
                _ => {
                    return Err(outcome_error(
                        ConnectorOperation::List,
                        Outcome::ProtocolError {
                            detail: "a milestone listing answered another object".into(),
                        },
                    ));
                }
            }
        }
        for incomplete in &listed.incomplete {
            present.insert(incomplete.origin.key.clone());
            read.milestones.set_unread(&incomplete.origin.key);
            tracing::warn!(
                milestone = %incomplete.origin.key,
                fields = %incomplete.fields.join(", "),
                "a milestone the source couldn't read whole isn't synced: {}",
                incomplete.reason
            );
        }
        self.withdraw_unlisted(repository, ObjectKind::Milestone, &present)?;
        read.milestones.set_listed(&repository.key);
        Ok(listed.incomplete.is_empty())
    }

    /// Records a milestone as read, if its source fingerprint changed (ENG-17, ST-6).
    fn record_milestone(&mut self, milestone: &Milestone) -> Result<String, Error> {
        let fingerprint = source_fingerprint(milestone);
        if self.store.fingerprint(&milestone.origin)?.as_deref() == Some(fingerprint.as_str()) {
            return Ok(fingerprint);
        }
        let record = ObjectRecord {
            origin: &milestone.origin,
            repository: &milestone.repository,
            number: Some(milestone.number),
            parent: None,
            tag: None,
            created_at: None,
            fingerprint: &fingerprint,
            actors: Vec::new(),
        };
        self.store.record_object(&record, self.clock.now())?;
        self.report.milestones_read += 1;
        Ok(fingerprint)
    }

    /// Brings a replica's milestones on one destination up to date, in source-number
    /// order: each whose copy is missing or behind, written by id with its fields native and
    /// recorded from the write's re-read (FJ-33, FJ-35). Only once the replica exists.
    /// Where the destination takes no issue in a closed milestone, one closed at the source is
    /// written open as long as its copy is, and left to [`Run::close_milestones`]. Returns whether
    /// every milestone's copy is up to date but for that, or set aside: provisioning completes
    /// only then (GIT-28).
    pub(super) async fn drain_milestones(
        &mut self,
        source: &Connected,
        destination: &Destination,
        swept: &Swept,
        read: &MilestonesRead,
        work: Work,
    ) -> Result<bool, Error> {
        let repository = &swept.repository.origin;
        let Some(replica) = self
            .store
            .replica(repository, &destination.id)?
            .filter(|replica| replica.authority.writes())
        else {
            return Ok(false);
        };
        let kind = ObjectKind::Milestone;
        let mut settled = true;
        if work == Work::Changes {
            let withdrawn = self.settle_withdrawn(destination, repository, &replica, kind);
            match withdrawn.await? {
                Some(all) => settled = all,
                None => return Ok(false),
            }
        }
        let closes_last =
            work == Work::Changes && !self.takes_closed_milestones(destination, &replica)?;
        let mut deleted = BTreeSet::new();
        if closes_last {
            let looked = self.look_at_milestones(destination, repository, &replica);
            match looked.await? {
                Some(found) => deleted = found,
                None => return Ok(false),
            }
        }
        let (mut complete, mut written) = (settled, true);
        let due = self.due(destination, repository, &replica, (kind, work))?;
        let mut relisted = false;
        for queued in due.queued {
            // Stopping: what is left stays queued in the state.
            if self.stopping() {
                complete = false;
                break;
            }
            let found = self
                .queued_milestone(source, swept, read, &queued, &mut relisted, &mut complete)
                .await;
            let milestone = match found {
                Fetched::Found(milestone) => milestone,
                Fetched::Gone => {
                    complete &= self.gone_with_no_copy(&queued)?;
                    continue;
                }
                Fetched::Unread => {
                    complete = false;
                    continue;
                }
            };
            let copy = match queued.copy {
                Some(copy) => Some(copy),
                None => {
                    self.take_over(destination, repository, &milestone.origin, &milestone.title)?
                }
            };
            // A copy still to go may have its name, which a forge may refuse to give twice.
            if copy.is_none() && !settled {
                complete = false;
                continue;
            }
            let place = (repository, &replica, copy.as_ref());
            let mut landing = Landing::default();
            if closes_last && milestone.state == MilestoneState::Closed {
                let of = (&milestone, queued.fingerprint.as_str());
                let before = self.land_before_issues(destination, place, read, of, &deleted);
                landing = match before.await? {
                    Ok(landing) => landing,
                    Err(Wrote::ReplicaLost) => return Ok(false),
                    Err(wrote) => {
                        complete &= wrote != Wrote::Failed;
                        continue;
                    }
                };
            }
            match self
                .write_milestone(destination, place, read, &milestone, landing)
                .await?
            {
                Some(up_to_date) => written &= up_to_date,
                None => return Ok(false),
            }
        }
        // One created or edited, and not read back, may still take the issues that follow.
        if closes_last
            && !written
            && self
                .look_at_milestones(destination, repository, &replica)
                .await?
                .is_none()
        {
            return Ok(false);
        }
        Ok(complete && written)
    }

    /// A queued milestone as the source has it. For one not read this pass, its repository's
    /// milestones are listed, once for every destination (ENG-24), and `relisted` once by this
    /// drain: `complete` is whether they all were read.
    pub(super) async fn queued_milestone(
        &mut self,
        source: &Connected,
        swept: &Swept,
        read: &MilestonesRead,
        queued: &Queued,
        relisted: &mut bool,
        complete: &mut bool,
    ) -> Fetched<Milestone> {
        let repository = &swept.repository.origin.key;
        if !read.milestones.holds(&queued.origin.key) && !*relisted {
            *relisted = true;
            let turn = read.milestones.turn(repository);
            let _turn = turn.lock().await;
            if !read.milestones.listed(repository) {
                *complete &= self.read_milestones(source, swept, read).await;
            }
        }
        read.milestones.find(repository, &queued.origin.key)
    }

    /// Writes one milestone's copy and counts what it came to: whether it is up to date, or set
    /// aside; none once nothing more is written to its replica.
    pub(super) async fn write_milestone(
        &mut self,
        destination: &Destination,
        (repository, replica, copy): (&Origin, &Replica, Option<&RecordedCopy>),
        read: &MilestonesRead,
        milestone: &Milestone,
        landing: Landing,
    ) -> Result<Option<bool>, Error> {
        let kind = ObjectKind::Milestone;
        let source_fingerprint = self.record_milestone(milestone)?;
        let mut object = replica_milestone(milestone);
        if landing.to_close {
            object.state = MilestoneState::Open;
        }
        let wrote = self
            .write_copy(
                destination,
                CopyWrite {
                    origin: &milestone.origin,
                    repository,
                    replica,
                    number: None,
                    copy,
                    parent: None,
                    rendered: &object,
                    object: ReplicaObject::Milestone,
                    mask: &read.mask(),
                    source_fingerprint: &source_fingerprint,
                    degraded: Vec::new(),
                    render_restore: None,
                    uses: Uses::default(),
                    stands_in: false,
                    file: None,
                    read: landing.read,
                    header_alone: false,
                    to_close: landing.to_close,
                },
            )
            .await?;
        let Some(up_to_date) = self.count_copy(kind, wrote) else {
            return Ok(None);
        };
        // Also where the copy is as it should be already: a write whose read back failed told
        // only a part.
        if wrote.landed() {
            let lost = ["number", "created_at"];
            self.degraded_in_scope(destination, kind, &read.readable, lost)?;
        }
        // Only once the close landed, whose time a destination may stamp.
        if matches!(wrote, Wrote::Unchanged | Wrote::Written { .. }) && !landing.to_close {
            let closed = milestone.closed_at.map(|_| "closed_at");
            self.degraded_in_scope(destination, kind, &read.readable, closed)?;
        }
        Ok(Some(up_to_date))
    }
}

/// A milestone's source fingerprint: its canonical snapshot with times truncated to
/// seconds (ENG-17, ST-6).
fn source_fingerprint(milestone: &Milestone) -> String {
    let mut milestone = milestone.clone();
    milestone.created_at = second(milestone.created_at);
    milestone.updated_at = second(milestone.updated_at);
    milestone.closed_at = milestone.closed_at.map(second);
    fingerprint::of(&Snapshot::Milestone(milestone))
}
