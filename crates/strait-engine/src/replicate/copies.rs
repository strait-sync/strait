// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Writing one object's copy inside a replica, whatever its kind: read before an update and
//! compared with what Strait last wrote (ENG-29 to ENG-32), then recorded from the write's
//! re-read (ST-7, FJ-35, ENG-83). What the destination answers instead of a result is sorted
//! in `rejections` (ENG-77).

use futures_util::future::LocalBoxFuture;
use serde::Serialize;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{MilestoneState, ObjectKind, Origin};
use strait_sdk::protocol::{
    Action, BlobUpload, Composed, CopyKey, Outcome, PendingUpload, ReplicaObject, WriteItem,
    Written,
};

use super::capabilities::Why;
use super::closed_milestones::TO_CLOSE;
use super::downloads::SourceFile;
use super::drift::{Found, fields};
use super::pending::changed_nothing;
use super::rejections::{Sorted, Subject};
use super::removals::{Removal, Removed};
use super::{Connected, Destination, Run, write_one};
use crate::Error;
use crate::pacing::blobs::HeldBlob;
use crate::render::RENDERING_VERSION;
use crate::store::{
    CopyRecord, ObjectStore, PendingStore, RecordedCopy, ReleaseStore, Replica, Uses,
};

/// One copy to bring up to date.
pub(super) struct CopyWrite<'a, T> {
    /// The source object the copy replicates.
    pub(super) origin: &'a Origin,
    /// The source repository it belongs to, and its replica.
    pub(super) repository: &'a Origin,
    pub(super) replica: &'a Replica,
    /// For an issue, the number the source gives it: a first create checks that no native
    /// object took a number on the destination before it (ENG-33).
    pub(super) number: Option<u64>,
    /// The copy the state records, if any: an update writes to it.
    pub(super) copy: Option<&'a RecordedCopy>,
    /// For an object inside another's copy, that copy: a comment's issue, an asset's release.
    pub(super) parent: Option<&'a CopyKey>,
    /// The object as rendered for the destination, and the replica object it is written as.
    pub(super) rendered: &'a T,
    pub(super) object: fn(T) -> ReplicaObject,
    pub(super) mask: &'a [String],
    pub(super) source_fingerprint: &'a str,
    /// The fields the rendering itself degraded, such as a `compose` fallback (ENG-39).
    pub(super) degraded: Vec<String>,
    /// Renders the object again for its restore, once the destination ran a command in it
    /// (ENG-57); absent for a kind whose text no destination takes for one, and for a stub,
    /// whose text is Strait's: those are restored as they were rendered.
    pub(super) render_restore: Option<&'a (dyn RenderRestore<T> + 'a)>,
    /// What the rendering used, recorded with the copy (ST-10): nothing for a stub, or for a
    /// kind whose copy holds nothing of another object.
    pub(super) uses: Uses,
    /// Whether it is the stub standing in for an issue the destination refused: the issue
    /// stays rejected, and queued, until it is written itself (ENG-81).
    pub(super) stands_in: bool,
    /// For an asset the destination holds the bytes of, where they come from: a create uploads
    /// them (PROTO-24).
    pub(super) file: Option<&'a SourceFile<'a>>,
    /// The copy as it was just read, where something else already did: it isn't read again
    /// before the write.
    pub(super) read: Option<ReplicaObject>,
    /// Whether the copy's header block is all that changes: what the rest of it uses stays
    /// recorded (ENG-55).
    pub(super) header_alone: bool,
    /// Whether it is a milestone closed at the source, written open for the issues that are to
    /// be in it: its copy stays queued, to be closed after them (GL-37).
    pub(super) to_close: bool,
}

/// An object as rendered for a destination.
pub(super) struct Rendered<T> {
    pub(super) object: T,
    /// The fields the rendering degraded.
    pub(super) degraded: Vec<String>,
}

/// Renders an object so that no line of its text is a command.
pub(super) trait RenderRestore<T> {
    fn render<'r>(&'r self, run: &'r Run<'_>) -> LocalBoxFuture<'r, Result<Rendered<T>, Error>>;
}

impl<T, F> RenderRestore<T> for F
where
    F: AsyncFn(&Run<'_>) -> Result<Rendered<T>, Error>,
{
    fn render<'r>(&'r self, run: &'r Run<'_>) -> LocalBoxFuture<'r, Result<Rendered<T>, Error>> {
        Box::pin(self(run))
    }
}

/// What a source `read` of one queued object answered.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Fetched<T> {
    Found(T),
    /// The source no longer has it: deleted, or moved, which its tombstone tells apart for an
    /// issue.
    Gone,
    /// The source couldn't read it whole: it is read again next pass.
    Unread,
}

/// What became of a copy write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Wrote {
    /// The rendering is what Strait last wrote: nothing was written.
    Unchanged,
    /// Created or updated, and recorded.
    Written { created: bool },
    /// Created, then a later call of the item failed: recorded with no written fingerprint,
    /// it is written again as an update, never created again (ENG-83): next pass, or, when
    /// the destination `rejected` that call, once something changes (ENG-78).
    Unfinished { created: bool, rejected: bool },
    /// The destination refused it, and it is set aside until something changes (ENG-78):
    /// `missing` when there is no copy of it there, its create refused.
    Rejected { missing: bool },
    /// The destination couldn't be reached, or can't take it yet: nothing recorded, and it
    /// is tried again next pass.
    Failed,
    /// Created or updated with a command run in it: its repository is halted, and the copy was
    /// restored once, or couldn't be. Nothing more is written to its replica (ENG-57).
    Halted { created: bool },
    /// Its replica can't be read or is gone, and is `disconnected` or `missing` now, or it
    /// moved: nothing more is written to it by this drain (ENG-32).
    ReplicaLost,
}

/// The fields a body's `compose` fallbacks degrade: the body, where it used one (ENG-39).
pub(super) fn degraded_body(body: &Composed) -> Vec<String> {
    let used = !body.degraded.is_empty();
    used.then(|| "body".to_string()).into_iter().collect()
}

impl Wrote {
    /// Whether the copy is there now, as this write left it or found it.
    pub(super) fn landed(self) -> bool {
        matches!(
            self,
            Wrote::Unchanged | Wrote::Written { .. } | Wrote::Unfinished { .. }
        )
    }
}

impl<T> CopyWrite<'_, T> {
    /// The copy a call names beside its own: a comment's issue at its create alone, and an
    /// asset's release always, under which a forge finds it.
    pub(super) fn parent_in(&self, created: bool) -> Option<CopyKey> {
        let named = created || self.origin.kind == ObjectKind::Asset;
        self.parent.filter(|_| named).cloned()
    }

    /// What its outcomes are sorted for.
    pub(super) fn subject(&self) -> Subject<'_> {
        Subject {
            origin: self.origin,
            repository: self.repository,
            replica: self.replica,
            copy: self.copy.map(|copy| copy.key.key.as_str()),
            mask: self.mask,
            source_fingerprint: self.source_fingerprint,
            capability: self.origin.kind.as_str(),
            stands_in: self.stands_in,
        }
    }
}

impl Run<'_> {
    /// Writes one copy if its rendering isn't what Strait last wrote, and records it. An
    /// update is read first: a copy found as rendered is only recorded, drift is logged
    /// before it is overwritten, and a copy deleted on the destination is created again
    /// (ENG-29 to ENG-32). What the destination refuses is set aside, and a failure is logged
    /// and counted (ENG-77); the caller decides what waits behind it.
    pub(super) async fn write_copy<T: Serialize + Clone>(
        &mut self,
        destination: &Destination,
        write: CopyWrite<'_, T>,
    ) -> Result<Wrote, Error> {
        let kind = write.origin.kind;
        let replica_key = write.replica.key.key.clone();
        // A kind the destination refused waits, unwritten, until a probe or `strait retry`
        // lifts that (ENG-37, ENG-38).
        if self.lowered(destination, Some(&replica_key), kind.as_str())? {
            return Ok(Wrote::Failed);
        }
        // A field whose capability is lower than full isn't held: it leaves the mask, so it
        // is neither written nor cleared (ENG-37).
        let mut mask = Vec::with_capacity(write.mask.len());
        for field in write.mask {
            if !self.lowered(destination, Some(&replica_key), &format!("{kind}.{field}"))? {
                mask.push(field.clone());
            }
        }
        // The drain loaded its replica before what it wrote since may have found it elsewhere.
        let replica = self.last_found(destination, write.repository, write.replica)?;
        let write = CopyWrite {
            mask: &mask,
            replica: &replica,
            ..write
        };
        let expected = FieldMask::new(write.mask).fingerprint(write.rendered);
        if let Some(copy) = write.copy
            && !copy.writing
            && copy.written_fingerprint.as_deref() == Some(expected.as_str())
            && copy.field_mask == write.mask
        {
            // Nothing to update: the rendering is what Strait last wrote, over the same
            // fields.
            self.store.record_copy(
                write.origin,
                &destination.id,
                &record(destination, &write, &copy.key, Some(&expected)),
            )?;
            self.accepted(destination, &write.subject(), &copy.key.key)?;
            return Ok(Wrote::Unchanged);
        }
        let mut copy = write.copy;
        let mut recreated = false;
        let mut unchanged = Vec::new();
        // The highest issue number a copy holds in the replica, before a first create: what
        // tells a native object's number where numbers follow the order of creation.
        let highest = match (copy, write.number) {
            (None, Some(_)) => Some(
                self.store
                    .highest_number(write.repository, &destination.id)?
                    .unwrap_or(0),
            ),
            _ => None,
        };
        if let Some(recorded) = copy {
            let compared = self
                .read_before_write(destination, &write, recorded)
                .await?;
            unchanged = compared.unchanged;
            match compared.found {
                Found::AsRendered { fingerprint } => {
                    self.store.record_copy(
                        write.origin,
                        &destination.id,
                        &record(destination, &write, &recorded.key, Some(&fingerprint)),
                    )?;
                    self.accepted(destination, &write.subject(), &recorded.key.key)?;
                    return Ok(Wrote::Unchanged);
                }
                Found::AsWritten => {}
                Found::Drifted(overwritten) => self.log_correction(
                    destination,
                    write.origin,
                    recorded,
                    Some(overwritten),
                    &expected,
                )?,
                Found::Deleted => {
                    self.log_correction(destination, write.origin, recorded, None, &expected)?;
                    if !self
                        .remove_apart(destination, &write, &recorded.key)
                        .await?
                    {
                        return Ok(Wrote::Failed);
                    }
                    copy = None;
                    recreated = true;
                }
                Found::Failed(sorted) => return Ok(wrote(sorted, false)),
            }
        }
        let created = copy.is_none();
        if created
            && write.origin.kind != ObjectKind::Asset
            && self.store.is_pending(write.origin, &destination.id)?
        {
            // An earlier create of it got no answer, and what stands in its place is to be
            // created in turn: the destination is asked what became of it first. What it made is
            // written next cycle, and while nothing says, nothing is created (ENG-83).
            self.settle_creates(destination, write.repository, kind)
                .await?;
            if self.store.is_pending(write.origin, &destination.id)?
                || self.store.copy(write.origin, &destination.id)?.is_some()
            {
                return Ok(Wrote::Failed);
            }
        }
        // Its other fields were just read as Strait wrote them: the body alone is sent.
        let body_alone =
            write.header_alone && copy.is_some_and(|copy| copy.field_mask == write.mask);
        let mut set = match body_alone {
            true => vec!["body".to_string()],
            false => write.mask.to_vec(),
        };
        set.retain(|field| !unchanged.contains(&field.as_str()));
        let part = (set.len() < write.mask.len())
            .then(|| FieldMask::new(&set).fingerprint(write.rendered));
        if created {
            set.extend(self.fields_at_create(destination, &replica_key, kind, write.rendered)?);
        }
        // An archived replica is unarchived first, once a batch (ENG-25).
        if !self.ready(destination).await? {
            return Ok(Wrote::Failed);
        }
        // One deleted there has no copy left to name.
        let copy_key = copy.map(|copy| copy.key.key.as_str());
        // Its bytes, for an asset: they are uploaded with it.
        let bytes = match write.file.filter(|_| created) {
            Some(bytes) => {
                let subject = Subject {
                    copy: copy_key,
                    ..write.subject()
                };
                match self.download(destination, &subject, bytes).await? {
                    Ok(held) => Some(held.blob),
                    Err(sorted) => {
                        if sorted == Sorted::Rejected && recreated {
                            self.forget_deleted(destination, write.origin)?;
                        }
                        return Ok(wrote(sorted, true));
                    }
                }
            }
            None => None,
        };
        let looked_for = match created {
            true => {
                self.replica_to_create_in(destination, write.repository, &replica)
                    .await?
            }
            false => Ok(self.last_found(destination, write.repository, &replica)?),
        };
        let replica = match looked_for {
            Ok(replica) => replica,
            Err(sorted) => return Ok(wrote(sorted, true)),
        };
        let write = CopyWrite {
            replica: &replica,
            ..write
        };
        // The number the create asks for, if the destination gives it one.
        let asked = write
            .number
            .filter(|_| set.iter().any(|field| field == "number"));
        let item = WriteItem {
            action: if created {
                Action::Create
            } else {
                Action::Update
            },
            replica: Some(write.replica.key.clone()),
            copy: copy.map(|copy| copy.key.clone()),
            parent: write.parent_in(created),
            object: (write.object)(write.rendered.clone()),
            mask: set,
        };
        let subject = Subject {
            copy: copy_key,
            ..write.subject()
        };
        let resume = if created {
            self.begin_create(destination, &write)?
        } else {
            let now = self.clock.now();
            self.store
                .begin_update(write.origin, &destination.id, now)?;
            None
        };
        let answered = self.answers(&destination.connected);
        let failed = destination.connected.paced.failed_writes();
        let written = match &bytes {
            Some(held) => upload(&destination.connected, item, held, resume).await,
            None => write_one(&destination.connected, item).await,
        };
        let written = match self.settle(&destination.connected, written)? {
            Ok(written) => written,
            Err(outcome) => {
                // A create's error is its first call's, since it is answered unfinished once
                // its object exists. An update may have landed in part before the call that
                // failed, and an upload whole: what each did is still to be found out. So is
                // what a create did that got a `500` before the answer it ends in.
                if created
                    && kind != ObjectKind::Asset
                    && changed_nothing(&outcome)
                    && destination.connected.paced.failed_writes() == failed
                {
                    self.store.forget_pending(write.origin, &destination.id)?;
                }
                let sorted = self.sort(destination, &subject, &outcome, answered).await?;
                if sorted == Sorted::Rejected && recreated {
                    // Deleted there and refused again: no copy of it is left.
                    self.forget_deleted(destination, write.origin)?;
                }
                return Ok(wrote(sorted, created));
            }
        };
        if written.copy.is_none() && !written.failed_escapes.is_empty() {
            // Its text was commands alone, which leave no copy: there is none to restore.
            self.store.forget_pending(write.origin, &destination.id)?;
            self.halt_for_escape(destination, &write, None, &written.failed_escapes)??;
            return Ok(Wrote::Halted { created: false });
        }
        let Some(written_copy) = &written.copy else {
            let outcome = Outcome::ProtocolError {
                detail: format!("a {kind}'s write answered no copy"),
            };
            let sorted = self.sort(destination, &subject, &outcome, answered).await?;
            return Ok(wrote(sorted, created));
        };
        let unfinished = match (&written.unfinished, &written.fingerprint) {
            (Some(outcome), None) => {
                let settled = self.settle(&destination.connected, Err::<(), _>(outcome.clone()))?;
                Some(settled.unwrap_err())
            }
            (None, Some(_)) => None,
            _ => Some(Outcome::ProtocolError {
                detail: format!(
                    "a {kind}'s write answered a fingerprint and unfinished, or neither"
                ),
            }),
        };
        // Nothing says what the copy holds once a command ran in it.
        let ran = !written.failed_escapes.is_empty();
        let fingerprint = match (&unfinished, &part) {
            (Some(_), _) => None,
            (None, _) if ran => None,
            (None, None) => written.fingerprint.clone(),
            // The answer's is of the fields sent alone. Stored as they were sent, the copy is as
            // rendered.
            (None, Some(part)) if written.fingerprint.as_ref() == Some(part) => {
                Some(expected.clone())
            }
            // The next pass writes it whole, for a fingerprint of all of it.
            (None, Some(_)) if body_alone => None,
            (None, Some(_)) => {
                self.fingerprint_there(destination, &write, written_copy)
                    .await?
            }
        };
        // Halted before the copy is even recorded: cut short in between, no later run sends the
        // line again (NEU-21).
        let logged = match ran {
            true => {
                let copy = Some(written_copy);
                self.halt_for_escape(destination, &write, copy, &written.failed_escapes)?
            }
            false => Ok(()),
        };
        let record = record(destination, &write, written_copy, fingerprint.as_deref());
        let recorded = self.record_written(destination, write.origin, &record, recreated);
        self.count_attributed();
        if ran {
            // Whatever the state and the log answered: no later run restores it.
            self.restore(destination, &write, written_copy).await?;
        }
        recorded?;
        // One the destination dropped is no native object's.
        let asked = asked.filter(|_| !written.dropped.iter().any(|field| field == "number"));
        match (asked, highest) {
            (Some(asked), _) => {
                let of = (write.repository, write.origin);
                self.report_number_taken(destination, of, asked, written_copy)?;
            }
            (None, Some(highest)) => {
                self.report_native_numbers(destination, write.origin, highest, written_copy)?;
            }
            (None, None) => {}
        }
        if ran {
            logged?;
            self.accepted(destination, &write.subject(), &written_copy.key)?;
            return Ok(Wrote::Halted { created });
        }
        // Its later call failed: the copy is there, and waits as any other (ENG-83).
        let rejected = match &unfinished {
            Some(outcome) => {
                let subject = Subject {
                    copy: Some(&written_copy.key),
                    ..write.subject()
                };
                match self.sort(destination, &subject, outcome, answered).await? {
                    Sorted::Waits => false,
                    Sorted::Rejected => true,
                    Sorted::ReplicaLost => return Ok(Wrote::ReplicaLost),
                }
            }
            None => {
                self.accepted(destination, &write.subject(), &written_copy.key)?;
                false
            }
        };
        let mut degraded = written.degraded.clone();
        degraded.extend(write.degraded);
        let copy = destination.copy_of(&written_copy.key);
        self.log_degraded(write.origin, destination, copy, &degraded)?;
        // A field the read-back found dropped downgrades its capability for its scope: the
        // copies of its kind there are queued again, to be rewritten with the field's
        // rendering or without it (ENG-37, PROTO-A10).
        for field in &written.dropped {
            let capability = format!("{kind}.{field}");
            self.downgrade(destination, Some(&replica_key), &capability, Why::Dropped)?;
        }
        Ok(if unfinished.is_some() {
            Wrote::Unfinished { created, rejected }
        } else {
            Wrote::Written { created }
        })
    }

    /// The fingerprint of a copy as it is on the destination, over the fields its rendering
    /// covers; none where it couldn't be read, which has it written again.
    async fn fingerprint_there<T: Serialize + Clone>(
        &mut self,
        destination: &Destination,
        write: &CopyWrite<'_, T>,
        copy: &CopyKey,
    ) -> Result<Option<String>, Error> {
        let (subject, parent) = (write.subject(), write.parent_in(false));
        let read = self.read_written(destination, &subject, copy, parent);
        let stored = read.await?.ok();
        let stored = stored.as_ref().and_then(fields);
        Ok(stored.map(|(_, stored)| FieldMask::new(write.mask).fingerprint(&stored)))
    }

    /// Removes what a forge kept apart of an asset deleted there, its upload, before the asset
    /// is uploaded again (GL-33). Whether the write may go on: also where the forge refuses,
    /// which leaves an upload nothing links to.
    async fn remove_apart<T>(
        &mut self,
        destination: &Destination,
        write: &CopyWrite<'_, T>,
        copy: &CopyKey,
    ) -> Result<bool, Error> {
        if write.origin.kind != ObjectKind::Asset || copy.number.is_none() {
            return Ok(true);
        }
        let removal = Removal {
            origin: write.origin,
            repository: write.repository,
            replica: write.replica,
            copy,
            parent: None,
            holder: None,
        };
        let removed = self.remove(destination, removal).await?;
        if let Removed::Refused(outcome) = &removed {
            tracing::warn!(
                asset = %write.origin.key,
                destination = %destination.id.destination,
                "the upload of an asset deleted there stays: {outcome}"
            );
        }
        Ok(matches!(removed, Removed::Gone | Removed::Refused(_)))
    }

    /// Records a copy just written. Where it was `recreated`, what lived in it went with it:
    /// an issue's comments are forgotten, to be created again under the new copy, and a
    /// release's assets are written again.
    fn record_written(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        record: &CopyRecord<'_>,
        recreated: bool,
    ) -> Result<(), Error> {
        self.store.record_copy(origin, &destination.id, record)?;
        if recreated {
            self.forget_held(destination, origin)?;
        }
        Ok(())
    }

    /// Forgets what lived in a copy that another replaced: an issue's comments, and a release's
    /// assets, which are written again.
    pub(super) fn forget_held(
        &mut self,
        destination: &Destination,
        origin: &Origin,
    ) -> Result<(), Error> {
        match origin.kind {
            ObjectKind::Issue => {
                self.store.forget_comment_copies(origin, &destination.id)?;
            }
            ObjectKind::Release => {
                self.store.requeue_assets(origin, &destination.id)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Forgets a copy deleted on the destination that it refused to take again, and an
    /// issue's comments with it, which went with it. A release's assets are then copies to
    /// remove, for what the forge keeps apart of them.
    fn forget_deleted(&mut self, destination: &Destination, origin: &Origin) -> Result<(), Error> {
        if origin.kind == ObjectKind::Issue {
            self.store.forget_comment_copies(origin, &destination.id)?;
        }
        Ok(self.store.forget_copy(origin, &destination.id)?)
    }
}

/// Creates an asset with its bytes, as `item` describes it; `resume` says what to look for of an
/// earlier attempt that got no answer (ENG-85).
async fn upload(
    connected: &Connected,
    item: WriteItem,
    held: &HeldBlob,
    resume: Option<PendingUpload>,
) -> Result<Written, Outcome> {
    let (Some(replica), Some(parent)) = (item.replica, item.parent) else {
        return Err(Outcome::ProtocolError {
            detail: "an upload names no release's copy".into(),
        });
    };
    connected
        .connector
        .blob_upload(BlobUpload {
            replica,
            parent: Some(parent),
            object: item.object,
            mask: item.mask,
            blob: held.blob.clone(),
            resume,
        })
        .await
}

/// What a write came to, once what the destination answered is sorted; `missing` when no
/// copy of the object is there.
pub(super) fn wrote(sorted: Sorted, missing: bool) -> Wrote {
    match sorted {
        Sorted::Waits => Wrote::Failed,
        Sorted::Rejected => Wrote::Rejected { missing },
        Sorted::ReplicaLost => Wrote::ReplicaLost,
    }
}

/// A copy as the state records it, written from the source fingerprint by this rendering
/// version, its written fingerprint over the mask; none for an unfinished write.
pub(super) fn record<'a, T: Clone>(
    destination: &'a Destination,
    write: &'a CopyWrite<'_, T>,
    copy: &'a CopyKey,
    written_fingerprint: Option<&'a str>,
) -> CopyRecord<'a> {
    let closed = match write.origin.kind {
        ObjectKind::Milestone if written_fingerprint.is_some() => {
            closed(&(write.object)(write.rendered.clone()))
        }
        _ => None,
    };
    CopyRecord {
        instance: &destination.connected.instance,
        replica: &write.replica.key,
        copy,
        written_fingerprint,
        field_mask: write.mask.join(","),
        source_fingerprint: match write.to_close {
            true => TO_CLOSE,
            false => write.source_fingerprint,
        },
        rendering_version: RENDERING_VERSION,
        rejection_stub: write.stands_in,
        header_alone: write.header_alone,
        closed,
        uses: &write.uses,
    }
}

/// Whether a milestone, as it was written or read, is closed; none for another object.
pub(super) fn closed(object: &ReplicaObject) -> Option<bool> {
    match object {
        ReplicaObject::Milestone(milestone) => Some(milestone.state == MilestoneState::Closed),
        _ => None,
    }
}
