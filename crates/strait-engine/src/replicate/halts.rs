// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Halting a repository on a destination: Strait stops writing to it, but for a narrowing
//! (ENG-61), until a person resumes it (ADR 0006). A narrowing the destination refuses does, and a command it ran in a copy's
//! text, whose copy is restored once after that (ENG-57, NEU-21).

use serde::Serialize;
use strait_sdk::model::Origin;
use strait_sdk::protocol::{Action, CopyKey, WriteItem};

use super::capabilities::Why;
use super::copies::{CopyWrite, record};
use super::pending::changed_nothing;
use super::rejections::copy_on;
use super::repositories::copy_of;
use super::{Destination, Run, write_one};
use crate::Error;
use crate::store::{CopyRecord, ObjectStore, PendingStore, Replica, RepositoryStore};
use crate::sync_log::{Entry, Kind};

/// What a restore writes of a copy, of the fields its write names: what holds the line the
/// destination ran, and the state the command may have changed (ENG-57), with the lock a
/// write that stopped there may have lifted to reopen it, or not have put yet (GL-24).
const RESTORED: [&str; 3] = ["body", "state", "locked"];

impl Run<'_> {
    /// Halts a repository on a destination, `field` naming what of the repository itself it
    /// couldn't write. The `halted` entry names the replica, and the state the entry that
    /// caused it (ST-12): the first one, where it was halted already. Returns how naming it
    /// went, once the repository is halted all the same.
    pub(super) fn halt(
        &mut self,
        destination: &Destination,
        repository: &Origin,
        replica: &Replica,
        field: Option<&str>,
    ) -> Result<Result<(), Error>, Error> {
        self.halt_first(destination, repository)?;
        Ok(self.log_halted(destination, repository, replica, field, None))
    }

    /// Halts it in the state, before anything is logged: a run cut short in between writes
    /// nothing more to it.
    fn halt_first(&mut self, destination: &Destination, repository: &Origin) -> Result<(), Error> {
        let now = self.clock.now();
        let newly = self.store.halt(repository, &destination.id, None, now)?;
        self.report.halted += usize::from(newly);
        Ok(())
    }

    /// Logs that a repository is halted, and names in the state the entry that caused it:
    /// `cause`, or the `halted` one itself.
    fn log_halted(
        &mut self,
        destination: &Destination,
        repository: &Origin,
        replica: &Replica,
        field: Option<&str>,
        cause: Option<i64>,
    ) -> Result<(), Error> {
        let now = self.clock.now();
        let entry = Entry {
            origin: Some(repository.clone()),
            copy: Some(copy_of(destination, replica)),
            field: field.map(str::to_string),
            ..Entry::new(Kind::Halted, now)
        };
        let halted = self.log.append(&entry);
        if let Some(entry) = cause.or(halted.as_ref().ok().copied()) {
            self.store
                .halt(repository, &destination.id, Some(entry), now)?;
        }
        halted.map(|_| ()).map_err(Error::Log)
    }

    /// Halts the repository of a write whose text the destination ran a command in, `fields`
    /// naming the texts that held it, and `copy` what it made, if anything: the command may
    /// have done what can't be undone. What escapes them failed, which a person must know of:
    /// it is logged once for the object, and the run failed (NEU-21). Returns how logging it
    /// went, as `halt` does.
    pub(super) fn halt_for_escape<T>(
        &mut self,
        destination: &Destination,
        write: &CopyWrite<'_, T>,
        copy: Option<&CopyKey>,
        fields: &[String],
    ) -> Result<Result<(), Error>, Error> {
        let repository = write.repository;
        self.halt_first(destination, repository)?;
        // Of a write that was sent, whatever time this run has left.
        self.report.failures += 1;
        let fields = fields.join(", ");
        tracing::error!(
            object = %write.origin.key,
            kind = %write.origin.kind,
            repository = %repository.key,
            destination = %destination.id.destination,
            fields,
            "halted: failed escape, the destination ran a line of the copy's text as a \
             command, and stripped it; a person checks what it did"
        );
        let copy = copy.map(|copy| copy.key.clone());
        let entry = Entry {
            origin: Some(write.origin.clone()),
            copy: Some(copy_on(&destination.id, copy)),
            field: Some(fields),
            ..Entry::new(Kind::FailedEscape, self.clock.now())
        };
        let escape = self.log.append(&entry);
        let cause = escape.as_ref().ok().copied();
        let halted = self.log_halted(destination, repository, write.replica, None, cause);
        Ok(escape.map_err(Error::Log).and(halted))
    }

    /// Restores a copy the destination ran a command in, once its repository is halted: one
    /// write of its body and its state, no line of which it can run (ENG-57). It is then
    /// recorded as up to date, so that nothing sends the line again by itself: what else the
    /// command changed, such as a title, or a field the destination didn't take, is for
    /// whoever resumes the repository to see to. Never sent twice: where it fails, nothing
    /// says what the copy holds, and resuming the repository writes it again (ENG-70).
    pub(super) async fn restore<T: Serialize + Clone>(
        &mut self,
        destination: &Destination,
        write: &CopyWrite<'_, T>,
        copy: &CopyKey,
    ) -> Result<(), Error> {
        let (rendered, mut degraded) = match write.render_restore {
            Some(render) => {
                let rendered = render(self)?;
                (rendered.object, rendered.degraded)
            }
            None => (write.rendered.clone(), Vec::new()),
        };
        let mut mask = write.mask.to_vec();
        mask.retain(|field| RESTORED.contains(&field.as_str()));
        if mask.is_empty() {
            return Ok(());
        }
        let item = WriteItem {
            action: Action::Update,
            replica: Some(write.replica.key.clone()),
            copy: Some(copy.clone()),
            parent: write.parent_in(false),
            object: (write.object)(rendered),
            mask: mask.clone(),
        };
        let now = self.clock.now();
        self.store
            .begin_update(write.origin, &destination.id, now)?;
        let answered = write_one(&destination.connected, item).await;
        let answered = self.settle(&destination.connected, answered)?;
        if answered.as_ref().err().is_none_or(changed_nothing) {
            self.store.end_update(write.origin, &destination.id)?;
        }
        let mut dropped = Vec::new();
        let failed = match answered {
            Err(outcome) => Some(outcome.to_string()),
            Ok(written) if !written.failed_escapes.is_empty() => {
                Some("the destination ran a command in it too".to_string())
            }
            Ok(written) => match (&written.unfinished, &written.fingerprint) {
                (None, Some(fingerprint)) => {
                    let restored = CopyRecord {
                        field_mask: mask.join(","),
                        ..record(destination, write, copy, Some(fingerprint))
                    };
                    self.store
                        .record_copy(write.origin, &destination.id, &restored)?;
                    // What the read back found otherwise than Strait asked (GL-40).
                    let kept = [&written.degraded[..], &written.dropped].concat();
                    degraded.extend(written.degraded);
                    dropped = written.dropped;
                    if !kept.is_empty() {
                        tracing::error!(
                            object = %write.origin.key,
                            kind = %write.origin.kind,
                            destination = %destination.id.destination,
                            fields = %kept.join(", "),
                            "the destination didn't take these fields of the restored copy: \
                             a person sets them"
                        );
                    }
                    None
                }
                (Some(outcome), _) => Some(outcome.to_string()),
                (None, None) => Some("its write answered no fingerprint".to_string()),
            },
        };
        let Some(failed) = failed else {
            tracing::warn!(
                object = %write.origin.key,
                kind = %write.origin.kind,
                destination = %destination.id.destination,
                "restored the copy the destination ran a command in, its line as inline code"
            );
            let copy = destination.copy_of(&copy.key);
            self.log_degraded(write.origin, destination, copy, &degraded)?;
            for field in &dropped {
                let capability = format!("{}.{field}", write.origin.kind);
                let replica = Some(write.replica.key.key.as_str());
                self.downgrade(destination, replica, &capability, Why::Dropped)?;
            }
            return Ok(());
        };
        tracing::error!(
            object = %write.origin.key,
            kind = %write.origin.kind,
            destination = %destination.id.destination,
            "the copy the destination ran a command in wasn't restored, and lacks the line \
             until the repository is resumed: {failed}"
        );
        self.failure();
        Ok(())
    }
}
