// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Writing one object's copy inside a replica, whatever its kind: read before an update and
//! compared with what Strait last wrote (ENG-29 to ENG-32), then recorded from the write's
//! re-read (ST-7, FJ-35, ENG-83).

use serde::Serialize;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{Action, CopyKey, Outcome, ReplicaObject, WriteItem};

use super::capabilities::Why;
use super::drift::Found;
use super::{Destination, Run, outcome_error, write_one};
use crate::render::RENDERING_VERSION;
use crate::store::{CopyRecord, ObjectStore, RecordedCopy, Replica};
use crate::{ConnectorOperation, Error};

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
    /// For a create inside another object's copy, that copy: a comment's issue.
    pub(super) parent: Option<&'a CopyKey>,
    /// The object as rendered for the destination, and the replica object it is written as.
    pub(super) rendered: &'a T,
    pub(super) object: fn(T) -> ReplicaObject,
    pub(super) mask: &'a [String],
    pub(super) source_fingerprint: &'a str,
    /// The fields the rendering itself degraded, such as a `compose` fallback (ENG-39).
    pub(super) degraded: Vec<String>,
}

/// What a source `read` of one queued object answered.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Fetched<T> {
    Found(T),
    /// The source reports it not found: deleted, or moved, which #38 tells apart.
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
    /// it is written again next pass as an update, never created again (ENG-83).
    Unfinished { created: bool },
    /// The destination refused it or couldn't be reached: nothing recorded.
    Failed,
    /// Its replica can't be read or is gone, and is `disconnected` or `missing` now: nothing
    /// more is written to it (ENG-32).
    ReplicaLost,
}

impl Run<'_> {
    /// Writes one copy if its rendering isn't what Strait last wrote, and records it. An
    /// update is read first: a copy found as rendered is only recorded, drift is logged
    /// before it is overwritten, and a copy deleted on the destination is created again
    /// (ENG-29 to ENG-32). A failure is logged and counted, and the caller decides what
    /// waits behind it.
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
        let write = CopyWrite {
            mask: &mask,
            ..write
        };
        let expected = FieldMask::new(write.mask).fingerprint(write.rendered);
        if let Some(copy) = write.copy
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
            return Ok(Wrote::Unchanged);
        }
        let mut copy = write.copy;
        let mut recreated = false;
        // The highest issue number a copy holds in the replica, before a first create.
        let highest = match (copy, write.number) {
            (None, Some(_)) => Some(
                self.store
                    .highest_number(write.repository, &destination.id)?
                    .unwrap_or(0),
            ),
            _ => None,
        };
        if let Some(recorded) = copy {
            match self
                .read_before_write(destination, &write, recorded)
                .await?
            {
                Found::AsRendered { fingerprint } => {
                    self.store.record_copy(
                        write.origin,
                        &destination.id,
                        &record(destination, &write, &recorded.key, Some(&fingerprint)),
                    )?;
                    return Ok(Wrote::Unchanged);
                }
                Found::AsWritten => {}
                Found::Drifted(overwritten) => self.log_correction(
                    destination,
                    write.origin,
                    &recorded.key,
                    Some(overwritten),
                    &expected,
                )?,
                Found::Deleted => {
                    self.log_correction(destination, write.origin, &recorded.key, None, &expected)?;
                    copy = None;
                    recreated = true;
                }
                Found::ReplicaLost => return Ok(Wrote::ReplicaLost),
                Found::Unread => return Ok(Wrote::Failed),
            }
        }
        let created = copy.is_none();
        let item = WriteItem {
            action: if created {
                Action::Create
            } else {
                Action::Update
            },
            replica: Some(write.replica.key.clone()),
            copy: copy.map(|copy| copy.key.clone()),
            parent: if created { write.parent.cloned() } else { None },
            object: (write.object)(write.rendered.clone()),
            mask: write.mask.to_vec(),
        };
        // An archived replica is unarchived first, once a batch (ENG-25).
        if !self.ready(destination).await? {
            return Ok(Wrote::Failed);
        }
        let written = write_one(&destination.connected, item).await;
        let written = match self.settle(&destination.connected, written)? {
            Ok(written) => written,
            // A refusal naming the token scopes it lacks: the account can't write the kind
            // there, and the capability waits, not the copy (ENG-77, FJ-6).
            Err(Outcome::Refused { token_scopes, .. }) if !token_scopes.is_empty() => {
                let why = Why::Refused {
                    token_scopes: &token_scopes,
                };
                if self.downgrade(destination, Some(&replica_key), kind.as_str(), why)? {
                    self.report.failures += 1;
                }
                return Ok(Wrote::Failed);
            }
            Err(outcome) => {
                tracing::warn!(
                    object = %write.origin.key,
                    %kind,
                    destination = %destination.id.destination,
                    "the copy wasn't written: {outcome}"
                );
                self.report.failures += 1;
                return Ok(Wrote::Failed);
            }
        };
        let unfinished = match written.unfinished.clone() {
            Some(outcome) => {
                let outcome = self
                    .settle(&destination.connected, Err::<(), _>(outcome))?
                    .unwrap_err();
                tracing::warn!(
                    object = %write.origin.key,
                    %kind,
                    destination = %destination.id.destination,
                    "the copy was written, not finished: {outcome}"
                );
                self.report.failures += 1;
                true
            }
            None => false,
        };
        let (Some(written_copy), written_fingerprint) = (&written.copy, &written.fingerprint)
        else {
            return Err(outcome_error(
                ConnectorOperation::Write,
                Outcome::ProtocolError {
                    detail: format!("a {kind}'s write answered no copy"),
                },
            ));
        };
        if written_fingerprint.is_none() != unfinished {
            return Err(outcome_error(
                ConnectorOperation::Write,
                Outcome::ProtocolError {
                    detail: format!(
                        "a {kind}'s write answered a fingerprint and unfinished, or neither"
                    ),
                },
            ));
        }
        self.store.record_copy(
            write.origin,
            &destination.id,
            &record(
                destination,
                &write,
                written_copy,
                written_fingerprint.as_deref(),
            ),
        )?;
        if recreated && kind == ObjectKind::Issue {
            // Its comments went with it: they are created again under the new copy.
            self.store
                .forget_comment_copies(write.origin, &destination.id)?;
        }
        if let Some(highest) = highest {
            self.report_native_numbers(destination, write.origin, highest, written_copy)?;
        }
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
        Ok(if unfinished {
            Wrote::Unfinished { created }
        } else {
            Wrote::Written { created }
        })
    }
}

/// A copy as the state records it, written from the source fingerprint by this rendering
/// version, its written fingerprint over the mask; none for an unfinished write.
fn record<'a, T>(
    destination: &'a Destination,
    write: &'a CopyWrite<'_, T>,
    copy: &'a CopyKey,
    written_fingerprint: Option<&'a str>,
) -> CopyRecord<'a> {
    CopyRecord {
        instance: &destination.connected.instance,
        replica: &write.replica.key,
        copy,
        written_fingerprint,
        field_mask: write.mask.join(","),
        source_fingerprint: write.source_fingerprint,
        rendering_version: RENDERING_VERSION,
    }
}
