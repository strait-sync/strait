// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Milestones: listed whole when detection flags them (GH-14), recorded by their source
//! fingerprint, and written to each replica before its issues, which carry them natively
//! once their copies exist (SCOPE-17, GIT-28, FJ-33).
//!
//! A milestone queued that this pass didn't read is looked for in a listing of its
//! repository's milestones. Deletions are #39's: one the source no longer lists leaves the
//! queue and keeps its copy. A field the destination can't hold whatever its value, such as
//! `closed_at`, which Forgejo stamps itself and GitLab has no place for, is recorded once per
//! capability scope (ADR 0014).

use std::collections::BTreeSet;

use strait_sdk::fingerprint;
use strait_sdk::model::{Milestone, ObjectKind, Snapshot};
use strait_sdk::protocol::{List, Outcome, ReplicaMilestone, ReplicaObject, Swept};

use super::copies::{CopyWrite, Fetched, Wrote};
use super::drain::Work;
use super::rereads::Listings;
use super::{Connected, Destination, Run, mask, outcome_error, path_of, second};
use crate::store::{ObjectRecord, ObjectStore, RepositoryStore, Uses};
use crate::sync_log::{Entry, Kind};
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
        read.milestones.set_listed(&repository.key);
        for snapshot in listed.snapshots {
            match snapshot {
                Snapshot::Milestone(milestone) if milestone.repository == *repository => {
                    self.record_milestone(&milestone)?;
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
            tracing::warn!(
                milestone = %incomplete.origin.key,
                fields = %incomplete.fields.join(", "),
                "a milestone the source couldn't read whole isn't synced: {}",
                incomplete.reason
            );
        }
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
    /// Returns whether every milestone's copy is up to date, or set aside: provisioning
    /// completes only then (GIT-28).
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
        let due = self.due(
            destination,
            repository,
            &replica,
            (ObjectKind::Milestone, work),
        )?;
        let mask = mask(&MILESTONE_FIELDS, &read.readable);
        let (mut complete, mut relisted) = (true, false);
        for queued in due.queued {
            // Stopping: what is left stays queued in the state.
            if self.stopping() {
                complete = false;
                break;
            }
            if !read.milestones.holds(&queued.origin.key) && !relisted {
                // Not read this pass: its repository's milestones are listed, once for every
                // destination (ENG-24).
                relisted = true;
                let turn = read.milestones.turn(&repository.key);
                let _turn = turn.lock().await;
                if !read.milestones.listed(&repository.key) {
                    complete &= self.read_milestones(source, swept, read).await;
                }
            }
            let milestone = match read.milestones.find(&repository.key, &queued.origin.key) {
                Fetched::Found(milestone) => milestone,
                Fetched::Gone => {
                    // Off the queue; a copy stays until deletions are confirmed (#39).
                    self.store.forget(&queued.origin)?;
                    continue;
                }
                Fetched::Unread => {
                    complete = false;
                    continue;
                }
            };
            let source_fingerprint = self.record_milestone(&milestone)?;
            let object = ReplicaMilestone {
                title: milestone.title.clone(),
                description: milestone.description.clone().unwrap_or_default(),
                state: milestone.state,
                due: milestone.due,
            };
            let wrote = self
                .write_copy(
                    destination,
                    CopyWrite {
                        origin: &milestone.origin,
                        repository,
                        replica: &replica,
                        number: None,
                        copy: queued.copy.as_ref(),
                        parent: None,
                        rendered: &object,
                        object: ReplicaObject::Milestone,
                        mask: &mask,
                        source_fingerprint: &source_fingerprint,
                        degraded: Vec::new(),
                        render_restore: None,
                        uses: Uses::default(),
                        stands_in: false,
                    },
                )
                .await?;
            match wrote {
                // Also where the copy is as it should be already: a write whose read back
                // failed told only a part.
                Wrote::Unchanged | Wrote::Written { .. } => {
                    if let Wrote::Written { created } = wrote {
                        self.report.count_written(ObjectKind::Milestone, created);
                    }
                    self.degraded_in_scope(destination, read, ["number", "created_at"])?;
                    // Only once the close landed, whose time a destination may stamp.
                    let closed = milestone.closed_at.map(|_| "closed_at");
                    self.degraded_in_scope(destination, read, closed)?;
                }
                Wrote::Unfinished { created, rejected } => {
                    self.report.count_written(ObjectKind::Milestone, created);
                    self.degraded_in_scope(destination, read, ["number", "created_at"])?;
                    complete &= rejected;
                }
                // Set aside: the issues using it are written without it (ENG-80).
                Wrote::Rejected { .. } => {}
                Wrote::Failed => complete = false,
                Wrote::Halted { created } => {
                    self.report.count_written(ObjectKind::Milestone, created);
                    return Ok(false);
                }
                Wrote::ReplicaLost => return Ok(false),
            }
        }
        Ok(complete)
    }

    /// Records, once per capability scope, each of a milestone's `fields` the source reads and
    /// the destination can't hold whatever its value, if its probe declared it so: Forgejo stamps its own close time on a
    /// milestone (FJ-33), and GitLab holds neither that, nor its number, nor when it was
    /// created (GL-37, ADR 0014). The scope is the destination's instance, where that holds.
    fn degraded_in_scope(
        &mut self,
        destination: &Destination,
        read: &MilestonesRead,
        fields: impl IntoIterator<Item = &'static str>,
    ) -> Result<(), Error> {
        for field in fields {
            let declared = (ObjectKind::Milestone, field.to_string());
            if read.readable.contains(field) && destination.degraded.contains(&declared) {
                self.log_in_scope(destination, field)?;
            }
        }
        Ok(())
    }

    fn log_in_scope(&mut self, destination: &Destination, field: &str) -> Result<(), Error> {
        let scope = &destination.connected.instance;
        let field = format!("{}.{field}", ObjectKind::Milestone);
        if self
            .log
            .has_scoped(Kind::Degraded, scope, &field)
            .map_err(Error::Log)?
        {
            return Ok(());
        }
        let entry = Entry {
            scope: Some(scope.clone()),
            field: Some(field.clone()),
            ..Entry::new(Kind::Degraded, self.clock.now())
        };
        self.log.append(&entry).map_err(Error::Log)?;
        tracing::warn!(
            instance = %scope,
            field,
            "degraded: the destination can't hold this field, on any object"
        );
        Ok(())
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
