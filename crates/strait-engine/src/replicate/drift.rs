// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read before write (ADR 0002, ENG-29 to ENG-33): before an update, the copy is read from
//! the destination and compared with what Strait last wrote. A copy found as Strait renders
//! it now is never drift (ENG-30); any other difference is, and is corrected and logged
//! (ENG-31). A copy deleted on the destination is created again once its replica is found
//! readable; a replica Strait can't read is `disconnected`, and a deleted one `missing`
//! (ENG-32). Issue numbers taken on the destination by objects Strait didn't write are
//! native objects', reported and left alone (ENG-33).

use serde::Serialize;
use serde_json::{Map, Value};
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{CopyKey, Outcome, ReadCopy, ReplicaObject};

use super::copies::CopyWrite;
use super::rejections::{Sorted, Subject};
use super::repositories::moved;
use super::{Destination, Run};
use crate::Error;
use crate::store::{Authority, DeletionStore, GapStore, RecordedCopy, Replica, RepositoryStore};
use crate::sync_log::{Entry, Kind};

/// What a read before write found of a copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Found {
    /// As Strait renders it now: nothing to write, and its written fingerprint, taken over
    /// the current mask from the read, is refreshed (ENG-30).
    AsRendered { fingerprint: String },
    /// As Strait last wrote it, or with nothing to compare it with (an unfinished write,
    /// ENG-83): the update goes on.
    AsWritten,
    /// Changed by something other than Strait: what the update overwrites, logged as a
    /// correction before it (ENG-31).
    Drifted(Overwritten),
    /// Deleted on the destination, its replica readable: created again (ENG-32).
    Deleted,
    /// The read failed, which is logged, and what becomes of the copy.
    Failed(Sorted),
}

/// A copy compared with what Strait last wrote, before its update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Compared {
    pub(super) found: Found,
    /// Of the fields an update sends only where they change, those the copy has as rendered.
    pub(super) unchanged: Vec<&'static str>,
}

/// The fields of an issue an update sends only where they change: a forge may refuse, without a
/// word, to put an issue in a milestone that is closed, even the one it is in (ENG-26, GL-37).
const SENT_IF_CHANGED: [&str; 1] = ["milestone"];

/// What a correction overwrites: the copy's fingerprint over the recorded mask, and those
/// fields' values as JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Overwritten {
    pub(super) fingerprint: String,
    pub(super) content: String,
}

/// What an access check found of a replica.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Access {
    Readable,
    /// Readable, at another path than the one it was recorded at: what was asked of it there
    /// was asked of no repository, or of another. Its path is recorded.
    Moved,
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
    ) -> Result<Compared, Error> {
        let alone = |found| Compared {
            found,
            unchanged: Vec::new(),
        };
        let answered = self.answers(&destination.connected);
        let stored = match &write.read {
            Some(read) => read.clone(),
            None => {
                let (subject, parent) = (write.subject(), write.parent_in(false));
                let read = self.read_written(destination, &subject, &copy.key, parent);
                match read.await? {
                    Ok(stored) => stored,
                    Err(found) => return Ok(alone(found)),
                }
            }
        };
        let expected = (write.object)(write.rendered.clone());
        match (fields(&stored), fields(&expected)) {
            (Some((kind, stored)), Some((expected_kind, rendered))) if kind == expected_kind => {
                let found = compare(&rendered, &stored, copy, write.mask);
                let mut unchanged = Vec::new();
                if kind == ObjectKind::Issue {
                    let same = |field: &&str| {
                        let field = [field.to_string()];
                        FieldMask::new(&field)
                            .differing(&rendered, &stored)
                            .is_empty()
                    };
                    unchanged.extend(SENT_IF_CHANGED.into_iter().filter(same));
                }
                if matches!(found, Found::Drifted(_)) && kind == ObjectKind::Issue {
                    // What the destination took off the copy with a label or a milestone Strait
                    // deleted there is nobody's edit (ENG-74).
                    let instance = &destination.connected.instance;
                    let stripped = self
                        .store
                        .stripped(write.origin, &destination.id, instance)?;
                    let whole = put_back(stored, stripped);
                    if !matches!(
                        compare(&rendered, &whole, copy, write.mask),
                        Found::Drifted(_)
                    ) {
                        let found = Found::AsWritten;
                        return Ok(Compared { found, unchanged });
                    }
                }
                Ok(Compared { found, unchanged })
            }
            _ => {
                let outcome = Outcome::ProtocolError {
                    detail: format!("a {}'s read answered another kind", write.origin.kind),
                };
                let sorted = self
                    .sort(destination, &write.subject(), &outcome, answered)
                    .await?;
                Ok(alone(Found::Failed(sorted)))
            }
        }
    }

    /// Reads a copy Strait wrote, or says what its read found in place of it: it is deleted, or
    /// the read failed, which is sorted for what is to be written.
    pub(super) async fn read_written(
        &mut self,
        destination: &Destination,
        subject: &Subject<'_>,
        copy: &CopyKey,
        parent: Option<CopyKey>,
    ) -> Result<Result<ReplicaObject, Found>, Error> {
        let answered = self.answers(&destination.connected);
        let read = destination
            .connected
            .connector
            .read_copy(ReadCopy {
                kind: subject.origin.kind,
                replica: subject.replica.key.clone(),
                copy: Some(copy.clone()),
                parent,
            })
            .await;
        Ok(Err(match self.settle(&destination.connected, read)? {
            Ok(stored) => return Ok(Ok(stored)),
            // Gone, or its replica with it: the access check tells which (ENG-32).
            Err(outcome @ (Outcome::NotFound | Outcome::NoAccess)) => {
                let access = self
                    .check_access(destination, subject.repository, subject.replica)
                    .await?;
                match (access, outcome) {
                    (Access::Readable, Outcome::NotFound) => Found::Deleted,
                    (Access::Lost, _) => Found::Failed(Sorted::ReplicaLost),
                    (Access::Moved, _) => {
                        self.left_behind(destination, subject.repository);
                        Found::Failed(Sorted::ReplicaLost)
                    }
                    (Access::Readable, _) => {
                        tracing::warn!(
                            object = %subject.origin.key,
                            kind = %subject.origin.kind,
                            destination = %destination.id.destination,
                            "the copy answered no access, and its replica reads: retried"
                        );
                        self.failure();
                        Found::Failed(Sorted::Waits)
                    }
                    (Access::Unknown, _) => Found::Failed(Sorted::Waits),
                }
            }
            Err(outcome) => {
                let sorted = self.sort(destination, subject, &outcome, answered).await?;
                Found::Failed(sorted)
            }
        }))
    }

    /// Reads a replica itself, as its repository: whether it can be read (ENG-32), and whether
    /// it still is where `replica` has it. One Strait can't read is `disconnected`. One its
    /// forge says isn't there is `missing` where the account owns the namespace, which can't
    /// lose access to a repository there; elsewhere a forge answers alike for a repository
    /// deleted and one the account lost, and the replica is `disconnected`, checked each pass.
    pub(super) async fn check_access(
        &mut self,
        destination: &Destination,
        repository: &Origin,
        replica: &Replica,
    ) -> Result<Access, Error> {
        Ok(match self.read_replica(destination, replica).await? {
            Ok(current) if moved(replica, &current) => Access::Moved,
            Ok(_) => Access::Readable,
            Err(Outcome::NotFound) if destination.namespace_owner => {
                self.lose(destination, repository, Authority::Missing)?;
                Access::Lost
            }
            Err(Outcome::NotFound | Outcome::NoAccess) => {
                self.lose(destination, repository, Authority::Disconnected)?;
                Access::Lost
            }
            Err(outcome) => {
                tracing::warn!(
                    repository = %repository.key,
                    destination = %destination.id.destination,
                    "the replica's access check failed: {outcome}"
                );
                self.failure();
                Access::Unknown
            }
        })
    }

    /// Logs and counts a write that waits because its replica moved on the destination: the
    /// next drain of a kind asks at the path it has now.
    pub(super) fn left_behind(&mut self, destination: &Destination, repository: &Origin) {
        tracing::warn!(
            repository = %repository.key,
            destination = %destination.id.destination,
            "the replica isn't at the path its copies were asked at: they are tried again where \
             it is now"
        );
        self.failure();
    }

    /// Whether a repository's replica on a destination is written to this pass. A
    /// `disconnected` one is checked, and returns to `replicating` once it is readable
    /// (ADR 0002): its issues are written only once its own provisioning steps landed, so
    /// none is left behind. A `missing` one waits for a person (ENG-32).
    pub(super) async fn writable(
        &mut self,
        destination: &Destination,
        repository: &Origin,
    ) -> Result<bool, Error> {
        let Some(replica) = self.store.replica(repository, &destination.id)? else {
            return Ok(true);
        };
        match replica.authority {
            authority if authority.writes() => Ok(true),
            Authority::Disconnected => {
                let access = self.check_access(destination, repository, &replica).await?;
                if !matches!(access, Access::Readable | Access::Moved) {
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
                    Authority::Replicating,
                    self.clock.now(),
                )?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Puts a replica in `disconnected` or `missing`, counted once when it enters it. A
    /// `halted` one isn't `disconnected`, which ends by itself: it waits for a person.
    fn lose(
        &mut self,
        destination: &Destination,
        repository: &Origin,
        authority: Authority,
    ) -> Result<(), Error> {
        let current = self.store.replica(repository, &destination.id)?;
        match current.map(|replica| replica.authority) {
            Some(current) if current == authority => return Ok(()),
            Some(Authority::Halted) if authority == Authority::Disconnected => {
                tracing::warn!(
                    repository = %repository.key,
                    destination = %destination.id.destination,
                    "the halted replica can't be read"
                );
                return Ok(());
            }
            _ => {}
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
    /// held, overwritten, or nothing for a copy deleted on the destination. `after a crash`, where
    /// an earlier write of the copy got no answer: what it held may be Strait's own (ENG-84).
    pub(super) fn log_correction(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        copy: &RecordedCopy,
        overwritten: Option<Overwritten>,
        expected: &str,
    ) -> Result<(), Error> {
        let (before, content) = overwritten
            .map(|overwritten| (overwritten.fingerprint, overwritten.content))
            .unzip();
        let entry = Entry {
            origin: Some(origin.clone()),
            copy: Some(destination.copy_of(&copy.key.key)),
            before,
            after: Some(expected.to_string()),
            content,
            after_crash: copy.writing,
            ..Entry::new(Kind::Correction, self.clock.now())
        };
        self.log.append(&entry).map_err(Error::Log)?;
        tracing::warn!(
            object = %origin.key,
            kind = %origin.kind,
            destination = %destination.id.destination,
            after_a_crash = copy.writing,
            "drift: the copy is written again from the source, and what it held is logged"
        );
        self.report.corrections += 1;
        Ok(())
    }

    /// Reports the issue numbers a first create skipped: Forgejo gives numbers in creation
    /// order and never twice, so those between the highest a copy Strait recorded holds and
    /// the one the new copy took are native objects', which the copy went past (ENG-33).
    /// The number map records the one it took.
    pub(super) fn report_native_numbers(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        highest: u64,
        copy: &CopyKey,
    ) -> Result<(), Error> {
        let Some(taken) = copy.number.filter(|taken| *taken > highest + 1) else {
            return Ok(());
        };
        let skipped = if taken == highest + 2 {
            (highest + 1).to_string()
        } else {
            format!("{}-{}", highest + 1, taken - 1)
        };
        self.log_native_numbers(destination, origin, skipped, taken, copy)
    }

    /// Reports a create that asked for its source's number and took another: a native object
    /// holds it, and the copy took the next free one (ENG-33, GL-21). Not where one of
    /// Strait's own copies holds it, having taken it the same way.
    pub(super) fn report_number_taken(
        &mut self,
        destination: &Destination,
        (repository, origin): (&Origin, &Origin),
        asked: u64,
        copy: &CopyKey,
    ) -> Result<(), Error> {
        let Some(taken) = copy.number.filter(|taken| *taken != asked) else {
            return Ok(());
        };
        if self.store.copy_holds(repository, &destination.id, asked)? {
            return Ok(());
        }
        self.log_native_numbers(destination, origin, asked.to_string(), taken, copy)
    }

    /// Logs the numbers native objects were found holding, and the one the copy took.
    fn log_native_numbers(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        skipped: String,
        taken: u64,
        copy: &CopyKey,
    ) -> Result<(), Error> {
        let entry = Entry {
            origin: Some(origin.clone()),
            copy: Some(destination.copy_of(&copy.key)),
            field: Some("number".into()),
            before: Some(skipped.clone()),
            after: Some(taken.to_string()),
            ..Entry::new(Kind::NativeObjectFound, self.clock.now())
        };
        self.log.append(&entry).map_err(Error::Log)?;
        tracing::warn!(
            object = %origin.key,
            skipped,
            taken,
            destination = %destination.id.destination,
            "native objects hold issue numbers: the copy took the next free one"
        );
        self.report.native_found += 1;
        Ok(())
    }
}

/// A replica object's kind and its fields, as JSON.
pub(super) fn fields(object: &ReplicaObject) -> Option<(ObjectKind, Value)> {
    let (kind, value) = match object {
        ReplicaObject::Issue(issue) => (ObjectKind::Issue, serde_json::to_value(issue)),
        ReplicaObject::Comment(comment) => (ObjectKind::Comment, serde_json::to_value(comment)),
        ReplicaObject::Label(label) => (ObjectKind::Label, serde_json::to_value(label)),
        ReplicaObject::Milestone(milestone) => {
            (ObjectKind::Milestone, serde_json::to_value(milestone))
        }
        ReplicaObject::Release(release) => (ObjectKind::Release, serde_json::to_value(release)),
        ReplicaObject::Asset(asset) => (ObjectKind::Asset, serde_json::to_value(asset)),
        _ => return None,
    };
    Some((kind, value.expect("a schema value always serializes")))
}

/// An issue's fields with the labels and the milestone `stripped` off it. One that has a milestone
/// was given another since, which is an edit.
fn put_back(mut issue: Value, stripped: Vec<(ObjectKind, String)>) -> Value {
    for (kind, key) in stripped {
        if kind == ObjectKind::Milestone {
            if issue["milestone"].is_null() {
                issue["milestone"] = Value::from(key);
            }
            continue;
        }
        // An issue with none leaves the field out.
        if !issue["labels"].is_array() {
            issue["labels"] = Value::Array(Vec::new());
        }
        if let Some(labels) = issue["labels"].as_array_mut() {
            labels.push(Value::from(key));
            labels.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        }
    }
    issue
}

/// What a copy read before its update is: as Strait renders it now over the current mask
/// (ENG-30); else as Strait last wrote it, over the recorded mask, which holds the fields of
/// both a field entering the mask doesn't add to (it takes its baseline from this read); or
/// drifted (ENG-29, ENG-31). A copy with no written fingerprint, an unfinished write, has
/// nothing to compare with; but one that is `writing` may hold what a person wrote since, and
/// has drifted (ENG-84).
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
    let recorded = FieldMask::new(&copy.field_mask);
    let found = recorded.fingerprint(stored);
    let as_written = match &copy.written_fingerprint {
        Some(written) => found == *written,
        None => !copy.writing,
    };
    if as_written {
        return Found::AsWritten;
    }
    let mut content = Map::new();
    for field in &copy.field_mask {
        content.insert(
            field.clone(),
            stored.get(field).cloned().unwrap_or(Value::Null),
        );
    }
    Found::Drifted(Overwritten {
        fingerprint: found,
        content: Value::Object(content).to_string(),
    })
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
            rejection_stub: false,
            writing: false,
            closed: None,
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
            Found::Drifted(Overwritten {
                fingerprint: FieldMask::new(&mask(&fields)).fingerprint(&edited),
                content: r#"{"body":"edited on the replica","title":"Old"}"#.into(),
            })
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

    /// ENG-84: an update that landed, unanswered, is found as rendered; one that didn't leaves
    /// the copy as it was; anything else is drift, whatever the state knows of it.
    #[test]
    fn a_copy_whose_update_got_no_answer_is_compared_with_the_new_render_first() {
        let fields = ["title", "body"];
        let written = json!({ "title": "Old", "body": "old" });
        let rendered = json!({ "title": "New", "body": "new" });
        let mut recorded = copy(&written, &fields);
        recorded.writing = true;
        let found = |stored: &Value, recorded: &RecordedCopy| {
            compare(&rendered, stored, recorded, &mask(&fields))
        };
        assert!(matches!(
            found(&rendered, &recorded),
            Found::AsRendered { .. }
        ));
        assert_eq!(found(&written, &recorded), Found::AsWritten);
        let half = json!({ "title": "New", "body": "old" });
        assert!(matches!(found(&half, &recorded), Found::Drifted(_)));

        recorded.written_fingerprint = None;
        assert!(matches!(found(&half, &recorded), Found::Drifted(_)));
    }
}
