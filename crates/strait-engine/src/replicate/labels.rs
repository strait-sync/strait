// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Labels: listed whole when detection flags them, and reported by issue reads too (GH-15,
//! GH-20), recorded by their source fingerprint, and written to each replica before its
//! issues, which carry them natively once their copies exist (SCOPE-16, GIT-28, FJ-32).
//!
//! A label has no number and no read of its own: one queued that this pass didn't read is
//! looked for in a listing of its repository's labels. What becomes of the copy of one the
//! source no longer lists is in `kept`.

use std::collections::BTreeSet;

use strait_sdk::fingerprint;
use strait_sdk::model::{Label, ObjectKind, Snapshot};
use strait_sdk::protocol::{List, Outcome, ReplicaLabel, ReplicaObject, Swept};

use super::copies::{CopyWrite, Fetched, Wrote};
use super::rereads::Listings;
use super::{Connected, Destination, Run, mask, outcome_error, path_of};
use crate::store::{ObjectRecord, ObjectStore, RepositoryStore, Uses, Work};
use crate::{ConnectorOperation, Error};

/// The fields of a replica label, each with the source field it is written from.
const LABEL_FIELDS: [(&str, &str); 3] = [
    ("name", "name"),
    ("color", "color"),
    ("description", "description"),
];

/// The labels a pass read from its source, by key, and the repositories whose labels it
/// listed whole; with the label fields the source's probe declared readable.
pub(super) struct LabelsRead {
    labels: Listings<Label>,
    readable: BTreeSet<String>,
}

impl LabelsRead {
    pub(super) fn new(readable: BTreeSet<String>) -> Self {
        LabelsRead {
            labels: Listings::new(),
            readable,
        }
    }
}

impl Run<'_> {
    /// Lists one repository's labels into `read`, recording each whose source fingerprint
    /// changed. Returns whether every one was recorded: the detection cursor advances only
    /// then (ENG-19).
    pub(super) async fn read_labels(
        &mut self,
        source: &Connected,
        swept: &Swept,
        read: &LabelsRead,
    ) -> bool {
        match self.list_labels(source, swept, read).await {
            Ok(complete) => complete,
            Err(error) => {
                tracing::warn!(
                    repository = %swept.repository.origin.key,
                    "the repository's labels weren't read: {error}"
                );
                self.failure();
                false
            }
        }
    }

    async fn list_labels(
        &mut self,
        source: &Connected,
        swept: &Swept,
        read: &LabelsRead,
    ) -> Result<bool, Error> {
        let repository = &swept.repository.origin;
        let listed = source
            .connector
            .list(List {
                kind: ObjectKind::Label,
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
                Snapshot::Label(label) if label.repository == *repository => {
                    present.insert(label.origin.key.clone());
                    self.read_label(label, read)?;
                }
                _ => {
                    return Err(outcome_error(
                        ConnectorOperation::List,
                        Outcome::ProtocolError {
                            detail: "a label listing answered another object".into(),
                        },
                    ));
                }
            }
        }
        for incomplete in &listed.incomplete {
            present.insert(incomplete.origin.key.clone());
            read.labels.set_unread(&incomplete.origin.key);
            tracing::warn!(
                label = %incomplete.origin.key,
                fields = %incomplete.fields.join(", "),
                "a label the source couldn't read whole isn't synced: {}",
                incomplete.reason
            );
        }
        self.withdraw_unlisted(repository, ObjectKind::Label, &present)?;
        read.labels.set_listed(&repository.key);
        Ok(listed.incomplete.is_empty())
    }

    /// Records a label read in this pass, from a listing of labels or of issues (GH-20).
    pub(super) fn read_label(&mut self, label: Label, read: &LabelsRead) -> Result<(), Error> {
        self.record_label(&label)?;
        read.labels.insert(label.origin.key.clone(), label);
        Ok(())
    }

    /// Records a label as read, if its source fingerprint changed (ENG-17, ST-6).
    fn record_label(&mut self, label: &Label) -> Result<String, Error> {
        let fingerprint = fingerprint::of(&Snapshot::Label(label.clone()));
        if self.store.fingerprint(&label.origin)?.as_deref() == Some(fingerprint.as_str()) {
            return Ok(fingerprint);
        }
        let record = ObjectRecord {
            origin: &label.origin,
            repository: &label.repository,
            number: None,
            parent: None,
            tag: None,
            created_at: None,
            fingerprint: &fingerprint,
            actors: Vec::new(),
        };
        self.store.record_object(&record, self.clock.now())?;
        self.report.labels_read += 1;
        Ok(fingerprint)
    }

    /// Brings a replica's labels on one destination up to date: each whose copy is missing
    /// or behind, written with its fields native and recorded from the write's re-read
    /// (FJ-32, FJ-35). Only once the replica exists. Returns whether every label's copy is
    /// up to date, or set aside: provisioning completes only then (GIT-28).
    pub(super) async fn drain_labels(
        &mut self,
        source: &Connected,
        destination: &Destination,
        swept: &Swept,
        read: &LabelsRead,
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
        let kind = ObjectKind::Label;
        let mut settled = true;
        if work == Work::Changes {
            let withdrawn = self.settle_withdrawn(destination, repository, &replica, kind);
            match withdrawn.await? {
                Some(all) => settled = all,
                None => return Ok(false),
            }
        }
        let mut complete = settled;
        let due = self.due(destination, repository, &replica, (kind, work))?;
        let mask = mask(&LABEL_FIELDS, &read.readable);
        let mut relisted = false;
        for queued in due.queued {
            // Stopping: what is left stays queued in the state.
            if self.stopping() {
                complete = false;
                break;
            }
            if !read.labels.holds(&queued.origin.key) && !relisted {
                // Not read this pass: its repository's labels are listed, once for every
                // destination (ENG-24).
                relisted = true;
                let turn = read.labels.turn(&repository.key);
                let _turn = turn.lock().await;
                if !read.labels.listed(&repository.key) {
                    complete &= self.read_labels(source, swept, read).await;
                }
            }
            let label = match read.labels.find(&repository.key, &queued.origin.key) {
                Fetched::Found(label) => label,
                Fetched::Gone => {
                    complete &= self.gone_with_no_copy(&queued)?;
                    continue;
                }
                Fetched::Unread => {
                    complete = false;
                    continue;
                }
            };
            let source_fingerprint = self.record_label(&label)?;
            let copy = match queued.copy {
                Some(copy) => Some(copy),
                None => self.take_over(destination, repository, &label.origin, &label.name)?,
            };
            // A copy still to go may have its name, which a forge may refuse to give twice.
            if copy.is_none() && !settled {
                complete = false;
                continue;
            }
            let object = ReplicaLabel {
                name: label.name.clone(),
                color: label.color.clone(),
                description: label.description.clone().unwrap_or_default(),
            };
            let wrote = self
                .write_copy(
                    destination,
                    CopyWrite {
                        origin: &label.origin,
                        repository,
                        replica: &replica,
                        number: None,
                        copy: copy.as_ref(),
                        parent: None,
                        rendered: &object,
                        object: ReplicaObject::Label,
                        mask: &mask,
                        source_fingerprint: &source_fingerprint,
                        degraded: Vec::new(),
                        render_restore: None,
                        uses: Uses::default(),
                        stands_in: false,
                        file: None,
                        read: None,
                        header_alone: false,
                        to_close: false,
                    },
                )
                .await?;
            match wrote {
                Wrote::Unchanged => {}
                Wrote::Written { created } => self.report.count_written(ObjectKind::Label, created),
                Wrote::Unfinished { created, rejected } => {
                    self.report.count_written(ObjectKind::Label, created);
                    complete &= rejected;
                }
                // Set aside: the issues using it are written without it (ENG-80).
                Wrote::Rejected { .. } => {}
                Wrote::Failed => complete = false,
                Wrote::Halted { created } => {
                    self.report.count_written(ObjectKind::Label, created);
                    return Ok(false);
                }
                Wrote::ReplicaLost => return Ok(false),
            }
        }
        Ok(complete)
    }
}
