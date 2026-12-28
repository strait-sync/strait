// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The destination `read`: one copy as GitLab stores it, for read before write (GL-39), or
//! the replica itself, read before its visibility changes and as the access check.
//!
//! GitLab answers `404` both for a missing object and for one the token can no longer see. A
//! copy's `404` is `not_found` only once the replica answers (GL-41). The replica's own is
//! `not_found`: whether it was deleted or lost, the engine tells by the account's role in
//! the group (ENG-32).

use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{Outcome, ReadCopy, ReplicaKey, ReplicaObject, ReplicaRepository};

use crate::assets::{self, AssetCopies};
use crate::client::Client;
use crate::projects::id_of;
use crate::repositories::get;
use crate::{comments, issues, labels, milestones, releases};

pub(crate) async fn copy(client: &Client, arguments: ReadCopy) -> Result<ReplicaObject, Outcome> {
    let replica = &arguments.replica;
    let read = match (arguments.kind, arguments.copy) {
        (ObjectKind::Repository, None) => {
            let repository = repository(client, replica).await?;
            return Ok(ReplicaObject::Repository(repository));
        }
        (ObjectKind::Issue, Some(copy)) => issues::read(client, replica, copy)
            .await
            .map(ReplicaObject::Issue),
        (ObjectKind::Comment, Some(copy)) => comments::read(client, replica, copy)
            .await
            .map(ReplicaObject::Comment),
        (ObjectKind::Label, Some(copy)) => labels::read(client, replica, copy)
            .await
            .map(ReplicaObject::Label),
        (ObjectKind::Milestone, Some(copy)) => milestones::read(client, replica, copy)
            .await
            .map(ReplicaObject::Milestone),
        (ObjectKind::Release, Some(copy)) => releases::read(client, replica, copy)
            .await
            .map(ReplicaObject::Release),
        (ObjectKind::Asset, Some(copy)) => {
            let copies = AssetCopies {
                release: arguments.parent,
                asset: Some(copy),
            };
            let asset = assets::read(client, replica, copies).await;
            asset.map(ReplicaObject::Asset)
        }
        (kind, _) => return Err(Outcome::refused(format!("a read of a {kind} copy"))),
    };
    match read {
        Err(Outcome::NotFound) => Err(not_found_or_no_access(client, replica).await),
        read => read,
    }
}

/// What a copy's `404` means once the replica is checked (GL-41): `not_found` while the
/// replica answers, `no_access` when it is out of sight too, and the check's own outcome
/// otherwise.
pub(crate) async fn not_found_or_no_access(client: &Client, replica: &ReplicaKey) -> Outcome {
    match repository(client, replica).await {
        Ok(_) => Outcome::NotFound,
        Err(Outcome::NotFound) => Outcome::NoAccess,
        Err(outcome) => outcome,
    }
}

/// The replica as GitLab stores it, found by its id, with its path now. One GitLab holds only
/// for its grace before deleting it is gone.
async fn repository(client: &Client, replica: &ReplicaKey) -> Result<ReplicaRepository, Outcome> {
    let project = get(client, id_of(replica)?).await?;
    if project.pending_deletion() {
        return Err(Outcome::NotFound);
    }
    Ok(ReplicaRepository {
        namespace: None,
        path: Some(project.key().path),
        visibility: project.visibility.into(),
        archived: Some(project.archived),
        object_format: project.object_format()?,
        name: project.path,
        default_branch: project.default_branch.filter(|branch| !branch.is_empty()),
        features_off: None,
        description: project
            .description
            .filter(|description| !description.is_empty()),
        topics: project.topics,
    })
}
