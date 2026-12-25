// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The destination `read`: one copy as Forgejo stores it, for read before write (FJ-35), or
//! the replica itself, read before its visibility changes and as the access check. Forgejo
//! answers `404` both for a missing object
//! and for a repository the token can no longer see, so a copy's `404` is `not_found` only
//! once the replica answers (FJ-36). The replica's own `404` is `not_found`: whether it was
//! deleted or lost, the engine tells by the account's role in the namespace (ENG-32).

use forgejo_api::structs::{Comment, Issue, Label, Milestone, ObjectFormatName, Repository};
use strait_sdk::model::{ObjectFormat, ObjectKind, Visibility};
use strait_sdk::protocol::{
    CopyKey, Outcome, ReadCopy, ReplicaKey, ReplicaObject, ReplicaRepository,
};
use strait_sdk::transport::HttpService;

use crate::assets::{self, AssetCopies};
use crate::comments::stored_comment;
use crate::endpoints::{Endpoints, Route};
use crate::labels::stored_label;
use crate::milestones::stored_milestone;
use crate::write::stored_issue;
use crate::{call, decode, missing, releases};

pub(crate) async fn copy(
    transport: &HttpService,
    endpoints: &Endpoints,
    arguments: ReadCopy,
) -> Result<ReplicaObject, Outcome> {
    let ReadCopy {
        kind,
        replica,
        copy,
        parent,
    } = arguments;
    let Some(copy) = copy else {
        return repository(transport, endpoints, &replica)
            .await
            .map(ReplicaObject::Repository);
    };
    let read = match kind {
        ObjectKind::Issue => issue(transport, endpoints, &replica, &copy).await,
        ObjectKind::Comment => comment(transport, endpoints, &replica, &copy).await,
        ObjectKind::Label => label(transport, endpoints, &replica, &copy).await,
        ObjectKind::Milestone => milestone(transport, endpoints, &replica, &copy).await,
        ObjectKind::Release => releases::read(transport, endpoints, &replica, &copy)
            .await
            .map(ReplicaObject::Release),
        ObjectKind::Asset => assets::read(
            transport,
            endpoints,
            &replica,
            AssetCopies {
                release: parent,
                asset: Some(copy),
            },
        )
        .await
        .map(ReplicaObject::Asset),
        kind => {
            return Err(Outcome::refused(format!("a read of a {kind} copy")));
        }
    };
    match read {
        Err(Outcome::NotFound) => Err(not_found_or_no_access(transport, endpoints, &replica).await),
        read => read,
    }
}

/// An issue's copy by its number, the replica issue a written fingerprint takes. Another
/// issue at that number is not the copy: Forgejo never gives a number twice, so it can only
/// be gone.
async fn issue(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: &ReplicaKey,
    copy: &CopyKey,
) -> Result<ReplicaObject, Outcome> {
    let Some(number) = copy.number else {
        return Err(Outcome::ProtocolError {
            detail: "an issue read names no copy number".into(),
        });
    };
    let request = endpoints.request(&Route::Issue(&replica.path, number), None);
    let stored: Issue = decode(call(transport, request).await?)?;
    let (found, issue) = stored_issue(stored)?;
    if found.key != copy.key {
        return Err(Outcome::NotFound);
    }
    Ok(ReplicaObject::Issue(issue))
}

/// A comment's copy by its id.
async fn comment(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: &ReplicaKey,
    copy: &CopyKey,
) -> Result<ReplicaObject, Outcome> {
    let Ok(id) = copy.key.parse::<u64>() else {
        return Err(Outcome::ProtocolError {
            detail: "a comment read names no copy id".into(),
        });
    };
    let request = endpoints.request(&Route::Comment(&replica.path, id), None);
    let stored: Comment = decode(call(transport, request).await?)?;
    let (_, comment) = stored_comment(stored)?;
    Ok(ReplicaObject::Comment(comment))
}

/// A label's copy by its id.
async fn label(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: &ReplicaKey,
    copy: &CopyKey,
) -> Result<ReplicaObject, Outcome> {
    let id = copy_id(copy, "label")?;
    let request = endpoints.request(&Route::Label(&replica.path, id), None);
    let stored: Label = decode(call(transport, request).await?)?;
    let (_, label) = stored_label(stored)?;
    Ok(ReplicaObject::Label(label))
}

/// A milestone's copy by its id (FJ-33).
async fn milestone(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: &ReplicaKey,
    copy: &CopyKey,
) -> Result<ReplicaObject, Outcome> {
    let id = copy_id(copy, "milestone")?;
    let request = endpoints.request(&Route::Milestone(&replica.path, id), None);
    let stored: Milestone = decode(call(transport, request).await?)?;
    let (_, milestone) = stored_milestone(stored)?;
    Ok(ReplicaObject::Milestone(milestone))
}

fn copy_id(copy: &CopyKey, kind: &str) -> Result<u64, Outcome> {
    copy.key.parse().map_err(|_| Outcome::ProtocolError {
        detail: format!("a {kind} read names no copy id"),
    })
}

/// What a copy's `404` means once the replica is checked (FJ-36): `not_found` while the
/// replica answers, `no_access` when it answers `404` too, and the check's own outcome
/// otherwise.
pub(crate) async fn not_found_or_no_access(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: &ReplicaKey,
) -> Outcome {
    match repository(transport, endpoints, replica).await {
        Ok(_) => Outcome::NotFound,
        Err(Outcome::NotFound) => Outcome::NoAccess,
        Err(outcome) => outcome,
    }
}

/// The replica as Forgejo stores it: its name, its visibility, whether it is archived, its
/// object format and its default branch (FJ-9, FJ-18). A `404` is `not_found`, which
/// Forgejo answers for a deleted repository and for one the token lost alike: the engine
/// tells them apart by the account's role (ENG-32). Another repository at the replica's
/// path is `not_found` too: replicas are keyed by id, and one is never taken for another.
pub(crate) async fn repository(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: &ReplicaKey,
) -> Result<ReplicaRepository, Outcome> {
    let request = endpoints.request(&Route::Repository(&replica.path), None);
    let stored: Repository = decode(call(transport, request).await?)?;
    if stored.id.ok_or_else(|| missing("id"))?.to_string() != replica.key {
        return Err(Outcome::NotFound);
    }
    stored_repository(stored)
}

/// A repository as Forgejo answered it, as the protocol reads a replica. Its visibility and
/// its archived flag must be stated: neither is ever guessed.
pub(crate) fn stored_repository(stored: Repository) -> Result<ReplicaRepository, Outcome> {
    let private = stored.private.ok_or_else(|| missing("private"))?;
    Ok(ReplicaRepository {
        namespace: None,
        name: stored.name.ok_or_else(|| missing("name"))?,
        visibility: if private {
            Visibility::Private
        } else {
            Visibility::Public
        },
        archived: Some(stored.archived.ok_or_else(|| missing("archived"))?),
        object_format: stored.object_format_name.map(|format| match format {
            ObjectFormatName::Sha1 => ObjectFormat::Sha1,
            ObjectFormatName::Sha256 => ObjectFormat::Sha256,
        }),
        default_branch: stored.default_branch.filter(|branch| !branch.is_empty()),
        features_off: None,
        description: stored
            .description
            .filter(|description| !description.is_empty()),
        topics: stored.topics.unwrap_or_default(),
    })
}
