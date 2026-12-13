// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read before write (ADR 0002, ENG-29 to ENG-33): before an update, the copy is read from
//! the destination and compared with what Strait last wrote. A copy found as Strait renders
//! it now is never drift (ENG-30); any other difference is, and is corrected and logged
//! (ENG-31). A copy deleted on the destination is created again once its replica is found
//! readable; a replica Strait can't read is `disconnected`, and a deleted one `missing`
//! (ENG-32). An issue number taken on the destination by an object Strait didn't write is a
//! native object's, reported and left alone (ENG-33).

use serde::Serialize;
use serde_json::{Map, Value};
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::Origin;
use strait_sdk::protocol::{CopyKey, Outcome, ReadCopy, ReplicaObject};

use super::copies::CopyWrite;
use super::{Destination, Run, outcome_error};
use crate::store::{Authority, ObjectStore, RecordedCopy, Replica, RepositoryStore};
use crate::sync_log::{CopyOf, Entry, Kind};
use crate::{ConnectorOperation, Error};

/// What a read before write found of a copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Found {
    /// As Strait renders it now: nothing to write, and its written fingerprint, taken over
    /// the current mask from the read, is refreshed (ENG-30).
    AsRendered { fingerprint: String },
    /// As Strait last wrote it, or with nothing to compare it with: the update goes on.
    AsWritten,
    /// Changed by something other than Strait: the fingerprint and content of what the
    /// update overwrites, logged as a correction before it (ENG-31).
    Drifted {
        fingerprint: String,
        content: String,
    },
    /// Deleted on the destination, its replica readable: created again (ENG-32).
    Deleted,
    /// The replica can't be read, or is gone: its authority changed, and nothing more is
    /// written to it this pass.
    ReplicaLost,
    /// The read failed, which is logged and counted: the copy waits for the next pass.
    Unread,
}

/// What an access check found of a replica.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Access {
    Readable,
    /// `disconnected` or `missing` now.
    Lost,
    /// The check itself failed, which is logged and counted.
    Unknown,
}

impl Run<'_> {
    /// Reads a copy before its update and compares it with what Strait last wrote, over the
    /// fields in both the recorded mask and the current one (ENG-29).
    pub(super) async fn read_before_write<T: Serialize + Clone>(
        &mut self,
        destination: &Destination,
        write: &CopyWrite<'_, T>,
        copy: &RecordedCopy,
    ) -> Result<Found, Error> {
        let read = destination
            .connected
            .connector
            .read_copy(ReadCopy {
                kind: write.origin.kind,
                replica: write.replica.key.clone(),
                copy: Some(copy.key.clone()),
            })
            .await;
        let stored = match self.settle(&destination.connected, read)? {
            Ok(stored) => stored,
            Err(Outcome::NotFound) => {
                return Ok(
                    match self
                        .check_access(destination, write.repository, write.replica)
                        .await?
                    {
                        Access::Readable => Found::Deleted,
                        Access::Lost => Found::ReplicaLost,
                        Access::Unknown => Found::Unread,
                    },
                );
            }
            Err(Outcome::NoAccess) => {
                self.lose(destination, write.repository, Authority::Disconnected)?;
                return Ok(Found::ReplicaLost);
            }
            Err(outcome) => {
                tracing::warn!(
                    object = %write.origin.key,
                    kind = %write.origin.kind,
                    destination = %destination.id.destination,
                    "the copy wasn't read before its update: {outcome}"
                );
                self.report.failures += 1;
                return Ok(Found::Unread);
            }
        };
        let expected = (write.object)(write.rendered.clone());
        match (fields(&stored), fields(&expected)) {
            (Some((kind, stored)), Some((expected_kind, rendered))) if kind == expected_kind => {
                Ok(compare(&rendered, &stored, copy, write.mask))
            }
            _ => Err(outcome_error(
                ConnectorOperation::Read,
                Outcome::ProtocolError {
                    detail: format!("a {}'s read answered another kind", write.origin.kind),
                },
            )),
        }
    }

    /// Reads a replica itself, as its settings: whether it can be read. A replica gone is
    /// `missing`, and one Strait can't read `disconnected` (ENG-32).
    pub(super) async fn check_access(
        &mut self,
        destination: &Destination,
        repository: &Origin,
        replica: &Replica,
    ) -> Result<Access, Error> {
        let read = destination
            .connected
            .connector
            .read_copy(ReadCopy {
                kind: repository.kind,
                replica: replica.key.clone(),
                copy: None,
            })
            .await;
        Ok(match self.settle(&destination.connected, read)? {
            Ok(_) => Access::Readable,
            Err(Outcome::NotFound) => {
                self.lose(destination, repository, Authority::Missing)?;
                Access::Lost
            }
            Err(Outcome::NoAccess) => {
                self.lose(destination, repository, Authority::Disconnected)?;
                Access::Lost
            }
            Err(outcome) => {
                tracing::warn!(
                    repository = %repository.key,
                    destination = %destination.id.destination,
                    "the replica's access check failed: {outcome}"
                );
                self.report.failures += 1;
                Access::Unknown
            }
        })
    }

    /// Whether a repository's replica on a destination is written to this pass. A
    /// `disconnected` one is checked, and provisioned again once it is readable, which
    /// converges whatever step it had reached; a `missing` one waits for a person (ENG-32).
    pub(super) async fn writable(
        &mut self,
        destination: &Destination,
        repository: &Origin,
    ) -> Result<bool, Error> {
        let Some(replica) = self.store.replica(repository, &destination.id)? else {
            return Ok(true);
        };
        match replica.authority {
            Authority::Provisioning | Authority::Replicating => Ok(true),
            Authority::Missing => Ok(false),
            Authority::Disconnected => {
                if self.check_access(destination, repository, &replica).await? != Access::Readable {
                    return Ok(false);
                }
                tracing::info!(
                    repository = %repository.key,
                    destination = %destination.id.destination,
                    "the replica is readable again"
                );
                self.store.set_authority(
                    repository,
                    &destination.id,
                    Authority::Provisioning,
                    self.clock.now(),
                )?;
                Ok(true)
            }
        }
    }

    /// Puts a replica in `disconnected` or `missing`, counted once when it enters it.
    fn lose(
        &mut self,
        destination: &Destination,
        repository: &Origin,
        authority: Authority,
    ) -> Result<(), Error> {
        let current = self.store.replica(repository, &destination.id)?;
        if current.is_some_and(|replica| replica.authority == authority) {
            return Ok(());
        }
        self.store
            .set_authority(repository, &destination.id, authority, self.clock.now())?;
        match authority {
            Authority::Missing => {
                tracing::warn!(
                    repository = %repository.key,
                    destination = %destination.id.destination,
                    "missing: the replica was deleted on the destination, and isn't created again"
                );
                self.report.missing += 1;
            }
            _ => {
                tracing::warn!(
                    repository = %repository.key,
                    destination = %destination.id.destination,
                    "disconnected: the replica can't be read"
                );
                self.report.disconnected += 1;
            }
        }
        Ok(())
    }

    /// Logs a correction before the write that makes it (ENG-31, ENG-86): what the copy
    /// held, overwritten, or nothing for a copy deleted on the destination.
    pub(super) fn log_correction(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        copy: &CopyKey,
        overwritten: Option<(String, String)>,
        expected: &str,
    ) -> Result<(), Error> {
        let (before, content) = overwritten.unzip();
        let entry = Entry {
            origin: Some(origin.clone()),
            copy: Some(CopyOf {
                sync: destination.id.sync.clone(),
                destination: destination.id.destination.clone(),
                key: copy.key.clone(),
            }),
            before,
            after: Some(expected.to_string()),
            content,
            ..Entry::new(Kind::Correction, self.clock.now())
        };
        self.log.append(&entry).map_err(Error::Log)?;
        tracing::warn!(
            object = %origin.key,
            kind = %origin.kind,
            destination = %destination.id.destination,
            "drift: the copy is written again from the source, and what it held is logged"
        );
        self.report.corrections += 1;
        Ok(())
    }

    /// Reports an issue number the destination gave to an object Strait didn't write: its
    /// copy took the next free number, which the state records (ENG-33).
    pub(super) fn native_number(
        &mut self,
        destination: &Destination,
        write_repository: &Origin,
        origin: &Origin,
        number: u64,
        copy: &CopyKey,
    ) -> Result<(), Error> {
        let Some(taken) = copy.number.filter(|taken| *taken != number) else {
            return Ok(());
        };
        if self
            .store
            .number_held(write_repository, &destination.id, number)?
        {
            return Ok(());
        }
        let entry = Entry {
            origin: Some(origin.clone()),
            copy: Some(CopyOf {
                sync: destination.id.sync.clone(),
                destination: destination.id.destination.clone(),
                key: copy.key.clone(),
            }),
            field: Some("number".into()),
            before: Some(number.to_string()),
            after: Some(taken.to_string()),
            ..Entry::new(Kind::NativeObjectFound, self.clock.now())
        };
        self.log.append(&entry).map_err(Error::Log)?;
        tracing::warn!(
            object = %origin.key,
            number,
            taken,
            destination = %destination.id.destination,
            "a native object holds the issue's number: its copy took the next free one"
        );
        self.report.native_found += 1;
        Ok(())
    }
}

/// A replica object's kind and its fields, as JSON.
fn fields(object: &ReplicaObject) -> Option<(&'static str, Value)> {
    let (kind, value) = match object {
        ReplicaObject::Issue(issue) => ("issue", serde_json::to_value(issue)),
        ReplicaObject::Comment(comment) => ("comment", serde_json::to_value(comment)),
        _ => return None,
    };
    Some((kind, value.expect("a schema value always serializes")))
}

/// What a copy read before its update is: as Strait renders it now over the current mask
/// (ENG-30); else as Strait last wrote it, over the recorded mask, which holds the fields of
/// both a field entering the mask doesn't add to (it takes its baseline from this read); or
/// drifted (ENG-29, ENG-31). A copy with no written fingerprint, an unfinished write, has
/// nothing to compare with.
///
/// A field leaving the mask is still in the recorded fingerprint, which can't be split:
/// a change to it alone counts as drift, logged with what the copy held, and the update
/// leaves it as it is.
fn compare(rendered: &Value, stored: &Value, copy: &RecordedCopy, mask: &[String]) -> Found {
    let current = FieldMask::new(mask);
    if current.differing(rendered, stored).is_empty() {
        return Found::AsRendered {
            fingerprint: current.fingerprint(stored),
        };
    }
    let Some(written) = &copy.written_fingerprint else {
        return Found::AsWritten;
    };
    let recorded = FieldMask::new(&copy.field_mask);
    let found = recorded.fingerprint(stored);
    if found == *written {
        return Found::AsWritten;
    }
    let mut content = Map::new();
    for field in &copy.field_mask {
        content.insert(
            field.clone(),
            stored.get(field).cloned().unwrap_or(Value::Null),
        );
    }
    Found::Drifted {
        fingerprint: found,
        content: Value::Object(content).to_string(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn mask(fields: &[&str]) -> Vec<String> {
        fields.iter().map(|field| field.to_string()).collect()
    }

    fn copy(written: &Value, fields: &[&str]) -> RecordedCopy {
        RecordedCopy {
            key: CopyKey {
                key: "301".into(),
                number: Some(4),
            },
            written_fingerprint: Some(FieldMask::new(&mask(fields)).fingerprint(written)),
            field_mask: mask(fields),
        }
    }

    #[test]
    fn a_copy_as_rendered_now_is_never_drift_whatever_was_written() {
        let fields = ["title", "body"];
        let written = json!({ "title": "Old", "body": "old" });
        let rendered = json!({ "title": "New", "body": "new" });
        // The destination already holds the new rendering: a crash after the write, or a
        // state restored from before it (ADR 0010).
        let found = compare(
            &rendered,
            &rendered,
            &copy(&written, &fields),
            &mask(&fields),
        );
        assert_eq!(
            found,
            Found::AsRendered {
                fingerprint: FieldMask::new(&mask(&fields)).fingerprint(&rendered)
            }
        );
    }

    #[test]
    fn a_copy_as_written_goes_on_and_any_other_difference_is_drift() {
        let fields = ["title", "body"];
        let written = json!({ "title": "Old", "body": "old" });
        let rendered = json!({ "title": "New", "body": "new" });
        let recorded = copy(&written, &fields);
        assert_eq!(
            compare(&rendered, &written, &recorded, &mask(&fields)),
            Found::AsWritten
        );

        let edited = json!({ "title": "Old", "body": "edited on the replica" });
        assert_eq!(
            compare(&rendered, &edited, &recorded, &mask(&fields)),
            Found::Drifted {
                fingerprint: FieldMask::new(&mask(&fields)).fingerprint(&edited),
                content: r#"{"body":"edited on the replica","title":"Old"}"#.into(),
            }
        );
    }

    #[test]
    fn a_field_outside_both_masks_is_never_compared() {
        let fields = ["title"];
        let written = json!({ "title": "Old", "body": "old" });
        let stored = json!({ "title": "Old", "body": "edited" });
        let rendered = json!({ "title": "New", "body": "new" });
        assert_eq!(
            compare(&rendered, &stored, &copy(&written, &fields), &mask(&fields)),
            Found::AsWritten
        );
    }

    #[test]
    fn a_field_entering_the_mask_takes_its_baseline_from_the_read() {
        // `locked` entered the mask: whatever the copy holds there isn't drift.
        let written = json!({ "title": "Old", "locked": false });
        let stored = json!({ "title": "Old", "locked": true });
        let rendered = json!({ "title": "New", "locked": false });
        assert_eq!(
            compare(
                &rendered,
                &stored,
                &copy(&written, &["title"]),
                &mask(&["title", "locked"])
            ),
            Found::AsWritten
        );
    }

    #[test]
    fn an_unfinished_write_has_nothing_to_compare_with() {
        let mut recorded = copy(&json!({ "title": "Old" }), &["title"]);
        recorded.written_fingerprint = None;
        assert_eq!(
            compare(
                &json!({ "title": "New" }),
                &json!({ "title": "Anything" }),
                &recorded,
                &mask(&["title"])
            ),
            Found::AsWritten
        );
    }
}
