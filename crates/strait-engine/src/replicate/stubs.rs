// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Stubs: what a replica holds in place of an issue the source no longer has, its copy
//! replaced and its number kept (ENG-69, ENG-71), or of one the destination refused (ENG-81);
//! and the removal of Strait's comments on them.

use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{ReplicaIssue, ReplicaObject, Swept};

use super::copies::{CopyWrite, Wrote};
use super::issues::{ISSUE_FIELDS, Progress};
use super::removals::{Removal, Removed};
use super::{Connected, Destination, Run, path_of};
use crate::Error;
use crate::render;
use crate::store::{Gap, GapStore, Queued, RecordedCopy, Replica, Tombstone, TombstoneStore, Uses};

/// What a stub in an issue's place stands for.
#[derive(Debug, Clone, Copy)]
enum Stub<'a> {
    /// The source no longer has the issue.
    Gone(&'a Tombstone),
    /// The destination refused the issue.
    Rejected,
}

/// An issue's place on a destination: its repository, the replica, and its copy there.
pub(super) type StubPlace<'a> = (&'a Origin, &'a Replica, Option<&'a RecordedCopy>);

impl Run<'_> {
    /// Brings the copy of an issue the source no longer has up to date: it becomes a stub
    /// (ENG-69, ENG-71). With no copy, a stub takes its number, and the creates after it go
    /// on, or its number stays free where the destination gives issues theirs (ENG-92).
    /// Returns whether the replica still takes writes.
    pub(super) async fn write_gone(
        &mut self,
        (source, destination): (&Connected, &Destination),
        swept: &Swept,
        place: StubPlace<'_>,
        (queued, tombstone): (&Queued, &Tombstone),
        progress: &mut Progress,
    ) -> Result<bool, Error> {
        let (repository, replica, copy) = place;
        if copy.is_none() && self.numbers_issues(destination, &replica.key.key)? {
            self.store
                .leave_gap(&queued.origin, &destination.id, Gap::Deleted)?;
            self.clear_rejection(&destination.id, &queued.origin, None)?;
            return Ok(true);
        }
        let rendered = match tombstone {
            Tombstone::Deleted => (render::deleted_issue_stub(&queued.origin), Uses::default()),
            Tombstone::Moved(successor, at) => {
                let path = path_of(&swept.repository);
                let of = (repository, &path);
                let mut resolver = self.resolver(source, destination, &queued.origin, of);
                let pointer = resolver.target(at.clone(), successor)?;
                // It names nothing else of the source, its repository's own name included.
                let uses = Uses {
                    source_name: None,
                    ..resolver.uses
                };
                let text = render::moved_issue_text(&queued.origin, pointer);
                let [body] = destination.compose([text], false)?;
                (render::moved_issue_stub(body), uses)
            }
        };
        let stub = (queued, Stub::Gone(tombstone));
        self.write_stub(destination, place, stub, rendered, progress)
            .await
    }

    /// Writes a stub in place of an issue the destination refused (ENG-81).
    pub(super) async fn write_rejected(
        &mut self,
        destination: &Destination,
        place: StubPlace<'_>,
        queued: &Queued,
        progress: &mut Progress,
    ) -> Result<bool, Error> {
        let rendered = (render::rejected_issue_stub(&queued.origin), Uses::default());
        let stub = (queued, Stub::Rejected);
        self.write_stub(destination, place, stub, rendered, progress)
            .await
    }

    /// Writes a stub in place of an issue: over its copy, or, for one with none, created, so
    /// that a destination's numbers keep the source's where it numbers issues in creation
    /// order, as Forgejo does (FJ-20). A copy may be a stub an earlier write created and was
    /// cut short: it is finished. The creates after it go on when the destination refuses the
    /// stub too, and later numbers shift. Returns whether the replica still takes writes.
    async fn write_stub(
        &mut self,
        destination: &Destination,
        (repository, replica, copy): StubPlace<'_>,
        (queued, stub): (&Queued, Stub<'_>),
        (object, uses): (ReplicaIssue, Uses),
        progress: &mut Progress,
    ) -> Result<bool, Error> {
        let (source_fingerprint, stands_in) = match stub {
            Stub::Gone(tombstone) => (tombstone.fingerprint(), false),
            Stub::Rejected => (queued.fingerprint.clone(), true),
        };
        let mask = ISSUE_FIELDS.map(|(field, _)| field.to_string());
        let wrote = self
            .write_copy(
                destination,
                CopyWrite {
                    origin: &queued.origin,
                    repository,
                    replica,
                    number: queued.number,
                    copy,
                    parent: None,
                    rendered: &object,
                    object: ReplicaObject::Issue,
                    mask: &mask,
                    source_fingerprint: &source_fingerprint,
                    degraded: Vec::new(),
                    render_restore: None,
                    uses,
                    stands_in,
                    file: None,
                },
            )
            .await?;
        match wrote {
            Wrote::Unchanged => {}
            Wrote::Written { created } => self.count_stub(stub, created),
            Wrote::Unfinished { created, rejected } => {
                self.count_stub(stub, created);
                progress.complete &= rejected;
            }
            Wrote::Rejected { .. } => {
                if !stands_in {
                    self.no_stub(destination, repository, &queued.origin)?;
                }
            }
            // One created already keeps its number.
            Wrote::Failed => {
                progress.creating &= copy.is_some();
                progress.complete = false;
            }
            Wrote::Halted { created } => {
                self.count_stub(stub, created);
                return Ok(false);
            }
            Wrote::ReplicaLost => return Ok(false),
        }
        Ok(true)
    }

    fn count_stub(&mut self, stub: Stub<'_>, created: bool) {
        if created {
            self.report.stubs_created += 1;
        } else if matches!(stub, Stub::Gone(_)) {
            self.report.count_written(ObjectKind::Issue, false);
        }
    }

    /// Removes the copies of the comments that went with their issues, whatever became of the
    /// issues' own copies; native comments stay (ENG-69, ENG-71). Returns whether each is gone,
    /// and none once the replica takes no more writes.
    pub(super) async fn remove_withdrawn_comments(
        &mut self,
        destination: &Destination,
        repository: &Origin,
        replica: &Replica,
    ) -> Result<Option<bool>, Error> {
        let mut done = true;
        for (origin, copy) in self.store.withdrawn_comments(repository, &destination.id)? {
            if self.stopping() {
                return Ok(Some(false));
            }
            let removal = Removal {
                origin: &origin,
                repository,
                replica,
                copy: &copy,
                parent: None,
            };
            match self.remove(destination, removal).await? {
                Removed::Gone => self.report.count_removed(ObjectKind::Comment),
                Removed::Waits => done = false,
                Removed::ReplicaLost => return Ok(None),
                Removed::Refused(outcome) => {
                    tracing::warn!(
                        comment = %origin.key,
                        destination = %destination.id.destination,
                        "the destination refused to remove the copy of a comment whose issue is \
                         gone, which is tried again next cycle: {outcome}"
                    );
                    self.failure();
                    done = false;
                }
            }
        }
        Ok(Some(done))
    }
}
