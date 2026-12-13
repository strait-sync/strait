// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Writing one object's copy inside a replica, whatever its kind, and recording it from the
//! write's re-read (ST-7, FJ-35, ENG-83).

use serde::Serialize;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::Origin;
use strait_sdk::protocol::{Action, CopyKey, Outcome, ReplicaObject, WriteItem};

use super::{Destination, Run, outcome_error, write_one};
use crate::render::RENDERING_VERSION;
use crate::store::{CopyRecord, ObjectStore, RecordedCopy, Replica};
use crate::sync_log::CopyOf;
use crate::{ConnectorOperation, Error};

/// One copy to bring up to date.
pub(super) struct CopyWrite<'a, T> {
    /// The source object the copy replicates.
    pub(super) origin: &'a Origin,
    pub(super) replica: &'a Replica,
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
}

impl Run<'_> {
    /// Writes one copy if its rendering isn't what Strait last wrote, and records it. A
    /// failure is logged and counted, and the caller decides what waits behind it.
    pub(super) async fn write_copy<T: Serialize + Clone>(
        &mut self,
        destination: &Destination,
        write: CopyWrite<'_, T>,
    ) -> Result<Wrote, Error> {
        let expected = FieldMask::new(write.mask).fingerprint(write.rendered);
        if let Some(copy) = write.copy
            && copy.written_fingerprint.as_deref() == Some(expected.as_str())
        {
            // Nothing else wrote since, as far as the state knows. Read before write is #23
            // (ENG-29).
            self.store.record_copy(
                write.origin,
                &destination.id,
                &record(destination, &write, &copy.key, Some(&expected)),
            )?;
            return Ok(Wrote::Unchanged);
        }
        let created = write.copy.is_none();
        let item = WriteItem {
            action: if created {
                Action::Create
            } else {
                Action::Update
            },
            replica: Some(write.replica.key.clone()),
            copy: write.copy.map(|copy| copy.key.clone()),
            parent: if created { write.parent.cloned() } else { None },
            object: (write.object)(write.rendered.clone()),
            mask: write.mask.to_vec(),
        };
        let kind = write.origin.kind;
        let written = write_one(&destination.connected, item).await;
        let written = match self.settle(&destination.connected, written)? {
            Ok(written) => written,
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
        let mut degraded = written.degraded.clone();
        degraded.extend(write.degraded);
        let copy = CopyOf {
            sync: destination.id.sync.clone(),
            destination: destination.id.destination.clone(),
            key: written_copy.key.clone(),
        };
        self.log_degraded(write.origin, destination, copy, &degraded)?;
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
