// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The destination `read`: the replica itself, read before its visibility changes and as the
//! access check. GitLab answers `404` both for a deleted project and for one the token can no
//! longer see: the engine tells them apart by the account's role in the group (ENG-32).
//! Copies are read once the connector writes them (#31, #33).

use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{Outcome, ReadCopy, ReplicaKey, ReplicaObject, ReplicaRepository};

use crate::client::Client;
use crate::projects::id_of;
use crate::repositories::get;

pub(crate) async fn copy(client: &Client, arguments: ReadCopy) -> Result<ReplicaObject, Outcome> {
    match (arguments.kind, arguments.copy) {
        (ObjectKind::Repository, None) => repository(client, &arguments.replica)
            .await
            .map(ReplicaObject::Repository),
        (kind, _) => Err(Outcome::refused(format!("a read of a {kind} copy"))),
    }
}

/// The replica as GitLab stores it. One GitLab holds only for its grace before deleting it
/// is gone.
async fn repository(client: &Client, replica: &ReplicaKey) -> Result<ReplicaRepository, Outcome> {
    let project = get(client, id_of(replica)?).await?;
    if project.pending_deletion() {
        return Err(Outcome::NotFound);
    }
    Ok(ReplicaRepository {
        namespace: None,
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
