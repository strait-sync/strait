// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Releases (FJ-26 to FJ-28), by their id, each re-read for the result (FJ-35). What is an
//! asset's own is in [`crate::assets`].
//!
//! No request ever makes a release a draft, even for a moment: Forgejo publishes a draft
//! whenever a tag it names is pushed, which Strait's Git sync does. Each says `draft: false`,
//! so that an edit publishes one a person turned into a draft on the replica. A release's
//! date is its tag's, which no request sets, and its latest is the one Forgejo picks: the one
//! is declared degraded by the probe, the other read for the engine to compare.

use bytes::Bytes;
use forgejo_api::structs::{CreateReleaseOption, EditReleaseOption, Release};
use http::Request;
use jiff::Timestamp;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::protocol::{CopyKey, Outcome, ReplicaKey, ReplicaRelease, RepositoryPath, Written};
use strait_sdk::transport::HttpService;

use crate::endpoints::{Endpoints, Route};
use crate::write::{answer, index, json_request, named, unfinished};
use crate::{call, decode, missing};

/// Creates a release, published, on a tag the replica holds (GIT-14), then re-reads it. From
/// the create on, a call that fails leaves the item unfinished, never failed, so that it is
/// never created again (ENG-83).
///
/// Forgejo records a pushed tag as a release of its own a moment after the push, and on
/// PostgreSQL answers a `500` to a create that crosses it. So one that fails alone is sent once
/// more: a tag has one release, so it can't make two.
pub(crate) async fn create(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    release: ReplicaRelease,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let request = create_request(endpoints, &replica.path, &release, mask);
    let created = match call(transport, request.clone()).await {
        Err(Outcome::FailedAlone) => {
            call(transport, request)
                .await
                .map_err(|outcome| match outcome {
                    Outcome::Unavailable => Outcome::Unavailable,
                    // Whatever this one is refused for, the first may have made the release.
                    _ => Outcome::FailedAlone,
                })
        }
        answered => answered,
    };
    let created = created.map_err(|outcome| match outcome {
        // The replica has a release on that tag already.
        Outcome::PathTaken => Outcome::Validation {
            field: Some("tag".into()),
        },
        outcome => outcome,
    })?;
    let created: Release = decode(created)?;
    let id = index(created.id, "id")?;
    let copy = key(id);
    Ok(
        reread(transport, endpoints, replica.clone(), id, &release, mask)
            .await
            .unwrap_or_else(|outcome| unfinished(replica, copy, outcome)),
    )
}

/// Edits a release's fields in the mask by its copy's id, then re-reads it.
pub(crate) async fn update(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    copy: Option<CopyKey>,
    release: ReplicaRelease,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let id = named(copy.as_ref())?;
    let request = edit_request(endpoints, &replica.path, id, &release, mask);
    let _: Release = decode(call(transport, request).await?)?;
    reread(transport, endpoints, replica, id, &release, mask).await
}

/// Deletes a release with its assets. Its tag stays (FJ-26).
pub(crate) async fn delete(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    copy: Option<CopyKey>,
) -> Result<Written, Outcome> {
    let id = named(copy.as_ref())?;
    let request = endpoints.request(&Route::DeleteRelease(&replica.path, id), None);
    call(transport, request).await?;
    Ok(answer(replica))
}

/// A release's copy as Forgejo stores it, and whether it is the one Forgejo shows as the
/// latest (FJ-27).
pub(crate) async fn read(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: &ReplicaKey,
    copy: &CopyKey,
) -> Result<ReplicaRelease, Outcome> {
    let id = named(Some(copy))?;
    let request = endpoints.request(&Route::Release(&replica.path, id), None);
    let (_, mut release) = stored_release(decode(call(transport, request).await?)?)?;
    let request = endpoints.request(&Route::LatestRelease(&replica.path), None);
    release.latest = match call(transport, request).await {
        Ok(latest) => {
            let latest: Release = decode(latest)?;
            Some(index(latest.id, "id")? == id)
        }
        // Prereleases and drafts alone: none is the latest.
        Err(Outcome::NotFound) => Some(false),
        Err(outcome) => return Err(outcome),
    };
    Ok(release)
}

/// A release's create: published, on its tag, with its name, its body and whether it is a
/// prerelease when the mask holds them (FJ-26, FJ-27).
pub(crate) fn create_request(
    endpoints: &Endpoints,
    replica: &RepositoryPath,
    release: &ReplicaRelease,
    mask: FieldMask<'_>,
) -> Request<Bytes> {
    let option = CreateReleaseOption {
        body: mask.has("body").then(|| release.body.clone()),
        draft: Some(false),
        hide_archive_links: None,
        name: mask.has("name").then(|| release.name.clone()),
        prerelease: mask.has("prerelease").then_some(release.prerelease),
        tag_name: release.tag.clone(),
        target_commitish: None,
    };
    json_request(endpoints, &Route::CreateRelease(replica), &option)
}

/// A release's edit: the fields in the mask, never its tag, and that it is published.
pub(crate) fn edit_request(
    endpoints: &Endpoints,
    replica: &RepositoryPath,
    id: u64,
    release: &ReplicaRelease,
    mask: FieldMask<'_>,
) -> Request<Bytes> {
    let option = EditReleaseOption {
        body: mask.has("body").then(|| release.body.clone()),
        draft: Some(false),
        hide_archive_links: None,
        name: mask.has("name").then(|| release.name.clone()),
        prerelease: mask.has("prerelease").then_some(release.prerelease),
        tag_name: None,
        target_commitish: None,
    };
    json_request(endpoints, &Route::EditRelease(replica, id), &option)
}

/// The written result from a re-read, never the write's response (FJ-35).
async fn reread(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    id: u64,
    sent: &ReplicaRelease,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let request = endpoints.request(&Route::Release(&replica.path, id), None);
    let (copy, stored) = stored_release(decode(call(transport, request).await?)?)?;
    Ok(Written {
        degraded: mask.differing(sent, &stored),
        copy: Some(copy),
        fingerprint: Some(mask.fingerprint(&stored)),
        ..answer(replica)
    })
}

/// A release as Forgejo stores it, with its copy's key: the replica release a written
/// fingerprint and a read before write take (FJ-35).
fn stored_release(stored: Release) -> Result<(CopyKey, ReplicaRelease), Outcome> {
    let copy = key(index(stored.id, "id")?);
    let published_at = stored
        .published_at
        .and_then(|at| Timestamp::from_second(at.unix_timestamp()).ok());
    let release = ReplicaRelease {
        tag: stored.tag_name.ok_or_else(|| missing("tag_name"))?,
        name: stored.name.ok_or_else(|| missing("name"))?,
        body: stored.body.unwrap_or_default(),
        prerelease: stored.prerelease.ok_or_else(|| missing("prerelease"))?,
        published_at,
        latest: None,
    };
    Ok((copy, release))
}

pub(crate) fn key(id: u64) -> CopyKey {
    CopyKey {
        key: id.to_string(),
        number: None,
    }
}
