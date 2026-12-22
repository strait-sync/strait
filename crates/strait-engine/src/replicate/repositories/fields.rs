// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A replica's repository fields (ENG-62, FJ-19, GIT-15): its source's description and
//! topics, copied, and its source's default branch, made the replica's default once the
//! replica holds that branch, so that a new default branch is pushed first, and set once
//! its push lands. They are written when they differ from what was last written; a topic
//! the destination refuses is degraded, once per change, and so are fields it refuses
//! altogether, which are then left alone until they change on the source. With the settings,
//! they are the repository's own copy: any other refusal sets it aside like any copy
//! (ENG-77).

use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::Visibility;
use strait_sdk::protocol::{Action, Outcome, ReplicaObject, ReplicaRepository, Swept, WriteItem};

use super::copy_of;
use crate::Error;
use crate::replicate::capabilities::SETTINGS;
use crate::replicate::rejections::{Sorted, Subject};
use crate::replicate::{Destination, Run, write_one};
use crate::store::{RefStore, RejectionStore, Replica, RepositoryStore};

impl Run<'_> {
    /// Writes the replica's repository fields if they differ from those last written.
    /// Up to date, or what becomes of them. Changing them takes Admin on the replica, as its
    /// settings do: without it, they are left as they are (FJ-6). `source_fingerprint` is the
    /// repository's own copy's.
    pub(super) async fn write_fields(
        &mut self,
        destination: &Destination,
        swept: &Swept,
        replica: &Replica,
        source_fingerprint: &str,
    ) -> Result<Result<(), Sorted>, Error> {
        let origin = &swept.repository.origin;
        let (mut fields, mask) = self.fields_of(destination, swept)?;
        let fingerprint = FieldMask::new(&mask).fingerprint(&fields);
        if replica.fields.as_deref() == Some(fingerprint.as_str()) {
            return Ok(Ok(()));
        }
        if self.lowered(destination, Some(&replica.key.key), SETTINGS)? {
            return Ok(Ok(()));
        }
        if !self.ready(destination).await? {
            return Ok(Err(Sorted::Waits));
        }
        fields.name = replica.key.path.name.clone();
        fields.visibility = replica.visibility;
        let item = WriteItem {
            action: Action::Update,
            replica: Some(replica.key.clone()),
            copy: None,
            parent: None,
            mask: mask.clone(),
            object: ReplicaObject::Repository(fields),
        };
        let subject = Subject {
            origin,
            repository: origin,
            replica,
            copy: Some(&replica.key.key),
            mask: &mask,
            source_fingerprint,
            capability: SETTINGS,
            stands_in: false,
        };
        let answered = self.answers(destination);
        let written = write_one(&destination.connected, item).await;
        let copy = copy_of(destination, replica);
        match self.settle(&destination.connected, written)? {
            // What was degraded is logged before the fields are recorded written: a log that
            // fails leaves them to be written, and degraded, again.
            Ok(written) => {
                self.log_degraded(origin, destination, copy, &written.degraded)?;
                self.store
                    .set_fields(origin, &destination.id, &fingerprint)?;
                self.store.forget_unavailable(origin, &destination.id)?;
                Ok(Ok(()))
            }
            // The field the destination refused, when it names one of the mask: the others
            // landed. Otherwise none did.
            Err(Outcome::Validation { field }) => {
                let refused = match field {
                    Some(field) if mask.contains(&field) => vec![field],
                    _ => mask.clone(),
                };
                self.log_degraded(origin, destination, copy, &refused)?;
                self.store
                    .set_fields(origin, &destination.id, &fingerprint)?;
                self.store.forget_unavailable(origin, &destination.id)?;
                Ok(Ok(()))
            }
            Err(outcome) => Ok(Err(self
                .sort(destination, &subject, &outcome, answered)
                .await?)),
        }
    }

    /// The fields the source gives its replica, and their mask: its default branch once the
    /// replica holds it.
    pub(super) fn fields_of(
        &self,
        destination: &Destination,
        swept: &Swept,
    ) -> Result<(ReplicaRepository, Vec<String>), Error> {
        let repository = &swept.repository;
        let pushed = self
            .store
            .pushed_refs(&repository.origin, &destination.id)?;
        let branch = repository
            .default_branch
            .as_ref()
            .filter(|branch| pushed.contains_key(&format!("refs/heads/{branch}")));
        Ok(fields(
            repository.description.clone(),
            repository.topics.clone(),
            branch.cloned(),
        ))
    }
}

/// The fingerprint of the fields a create gives a replica: no description, no topics, and
/// its source's default branch, which the replica keeps as its default when that branch is
/// pushed. A replica whose source has none of the first two is written no fields.
pub(super) fn created(default_branch: Option<&String>) -> String {
    let (fields, mask) = fields(None, Vec::new(), default_branch.cloned());
    FieldMask::new(&mask).fingerprint(&fields)
}

/// The repository fields written to a replica, and their mask: the default branch only
/// when there is one to make the default.
fn fields(
    description: Option<String>,
    topics: Vec<String>,
    default_branch: Option<String>,
) -> (ReplicaRepository, Vec<String>) {
    let mut mask = vec!["description".to_string(), "topics".to_string()];
    if default_branch.is_some() {
        mask.push("default_branch".to_string());
    }
    let fields = ReplicaRepository {
        namespace: None,
        name: String::new(),
        visibility: Visibility::Private,
        archived: None,
        object_format: None,
        default_branch,
        description,
        topics,
    };
    (fields, mask)
}
