// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A replica's repository fields (ENG-62, FJ-19, GIT-15): its source's description and
//! topics, copied, and its source's default branch, made the replica's default once the
//! replica holds that branch, so that a new default branch is pushed first, and set once
//! its push lands. They are written when they differ from what was last written; a topic
//! the destination refuses is degraded, once per change, and so are fields it refuses
//! altogether, which are then left alone until they change on the source.

use strait_sdk::field_mask::FieldMask;
use strait_sdk::protocol::{Action, Outcome, ReplicaObject, ReplicaRepository, Swept, WriteItem};

use super::copy_of;
use crate::Error;
use crate::replicate::{Destination, Run, write_one};
use crate::store::{Replica, RepositoryStore};

impl Run<'_> {
    /// Writes the replica's repository fields if they differ from those last written.
    /// Whether they are up to date: not when the write failed, which the next cycle tries
    /// again.
    pub(super) async fn write_fields(
        &mut self,
        destination: &Destination,
        swept: &Swept,
        replica: &Replica,
    ) -> Result<bool, Error> {
        let repository = &swept.repository;
        let origin = &repository.origin;
        let pushed = self.store.pushed_refs(origin, &destination.id)?;
        let branch = repository
            .default_branch
            .as_ref()
            .filter(|branch| pushed.contains_key(&format!("refs/heads/{branch}")));
        let fields = ReplicaRepository {
            namespace: None,
            name: replica.key.path.name.clone(),
            visibility: replica.visibility,
            archived: None,
            object_format: None,
            default_branch: branch.cloned(),
            description: repository.description.clone(),
            topics: repository.topics.clone(),
        };
        let mut mask = vec!["description".to_string(), "topics".to_string()];
        if branch.is_some() {
            mask.push("default_branch".to_string());
        }
        let fingerprint = FieldMask::new(&mask).fingerprint(&fields);
        if replica.fields.as_deref() == Some(fingerprint.as_str()) {
            return Ok(true);
        }
        if !self.ready(destination).await? {
            return Ok(false);
        }
        let item = WriteItem {
            action: Action::Update,
            replica: Some(replica.key.clone()),
            copy: None,
            parent: None,
            mask: mask.clone(),
            object: ReplicaObject::Repository(fields),
        };
        let written = write_one(&destination.connected, item).await;
        let copy = copy_of(destination, replica);
        match self.settle(&destination.connected, written)? {
            Ok(written) => {
                self.store
                    .set_fields(origin, &destination.id, &fingerprint)?;
                self.log_degraded(origin, destination, copy, &written.degraded)?;
                Ok(true)
            }
            Err(Outcome::Validation { .. }) => {
                self.store
                    .set_fields(origin, &destination.id, &fingerprint)?;
                self.log_degraded(origin, destination, copy, &mask)?;
                Ok(true)
            }
            Err(outcome) => {
                tracing::warn!(
                    repository = %origin.key,
                    destination = %destination.id.destination,
                    "the replica's description, topics and default branch weren't written: \
                     {outcome}"
                );
                self.report.failures += 1;
                Ok(false)
            }
        }
    }
}
