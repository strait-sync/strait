// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Releases and their assets (FJ-26 to FJ-29): a release by its id, an asset by its own under
//! it, each re-read for the result (FJ-35).
//!
//! No request ever makes a release a draft, even for a moment: Forgejo publishes a draft
//! whenever a tag it names is pushed, which Strait's Git sync does. Each says `draft: false`,
//! so that an edit publishes one a person turned into a draft on the replica. A release's
//! date is its tag's, which no request sets, and its latest is the one Forgejo picks: the one
//! is declared degraded by the probe, the other read for the engine to compare. An asset's
//! label has no field, and goes on the release's fields line.

use bytes::Bytes;
use forgejo_api::structs::{
    Attachment, AttachmentType, CreateReleaseOption, EditAttachmentOptions, EditReleaseOption,
    Release,
};
use http::{Request, StatusCode};
use jiff::Timestamp;
use strait_sdk::blob::BlobBody;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::protocol::{
    Blob, BlobUpload, CopyKey, Outcome, ReplicaAsset, ReplicaKey, ReplicaObject, ReplicaRelease,
    RepositoryPath, Written,
};
use strait_sdk::request::with_query;
use strait_sdk::transport::{HttpService, send};

use crate::endpoints::{Endpoints, Route};
use crate::write::{index, json_request, unfinished};
use crate::{call, decode, missing, outcome};

/// Creates a release, published, on a tag the replica holds (GIT-14), then re-reads it. From
/// the create on, a call that fails leaves the item unfinished, never failed, so that it is
/// never created again (ENG-83).
pub(crate) async fn create(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    release: ReplicaRelease,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let request = create_request(endpoints, &replica.path, &release, mask);
    let created = call(transport, request)
        .await
        .map_err(|outcome| match outcome {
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

/// Uploads one asset into a release's copy, under its file name (FJ-29), then re-reads it.
pub(crate) async fn upload(
    transport: &HttpService,
    endpoints: &Endpoints,
    arguments: BlobUpload,
) -> Result<Written, Outcome> {
    let BlobUpload {
        replica,
        parent,
        object: ReplicaObject::Asset(asset),
        mask,
        blob,
    } = arguments
    else {
        return Err(Outcome::ProtocolError {
            detail: "an upload of something that isn't a release's asset".into(),
        });
    };
    let mask = FieldMask::new(&mask);
    let release = named(Some(&parent))?;
    let request = upload_request(endpoints, &replica.path, release, &asset.name, blob)?;
    let response = send(transport, request).await?;
    let created: Attachment = match response.status() {
        status if status.is_success() => decode(response.into_body())?,
        // A proxy's limit under the one Forgejo states, or an account's quota.
        StatusCode::PAYLOAD_TOO_LARGE => {
            return Err(Outcome::Validation {
                field: Some("size".into()),
            });
        }
        // Its type isn't one of `[repository.release] ALLOWED_TYPES`, which no endpoint tells
        // (FJ-10): the request itself is always whole.
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => {
            return Err(Outcome::Validation {
                field: Some("content_type".into()),
            });
        }
        // Its release is gone, or the instance takes no attachment at all (FJ-10): then no
        // file is ever taken, and the asset is skipped rather than uploaded again.
        StatusCode::NOT_FOUND => {
            let release = Route::Release(&replica.path, release);
            call(transport, endpoints.request(&release, None)).await?;
            return Err(Outcome::Validation { field: None });
        }
        status => {
            return Err(outcome::from_response(
                status,
                response.headers(),
                response.body(),
            ));
        }
    };
    let id = index(created.id, "id")?;
    let reread = reread_asset(
        transport,
        endpoints,
        replica.clone(),
        (release, id),
        &asset,
        mask,
    );
    Ok(reread
        .await
        .unwrap_or_else(|outcome| unfinished(replica, key(id), outcome)))
}

/// Renames an asset, by its release's copy's id and its own. Its bytes never change: an asset
/// whose bytes do is another one at the source.
pub(crate) async fn update_asset(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    (release, copy): (Option<CopyKey>, Option<CopyKey>),
    asset: ReplicaAsset,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let (release, id) = (named(release.as_ref())?, named(copy.as_ref())?);
    let option = EditAttachmentOptions {
        browser_download_url: None,
        name: mask.has("name").then(|| asset.name.clone()),
    };
    let route = Route::EditAsset(&replica.path, release, id);
    let request = json_request(endpoints, &route, &option);
    let _: Attachment = decode(call(transport, request).await?)?;
    reread_asset(transport, endpoints, replica, (release, id), &asset, mask).await
}

/// Deletes an asset, by its release's copy's id and its own. With no release, it went with
/// it, and Forgejo keeps nothing of it apart.
pub(crate) async fn delete_asset(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    (release, copy): (Option<CopyKey>, Option<CopyKey>),
) -> Result<Written, Outcome> {
    if let Some(release) = release {
        let (release, id) = (named(Some(&release))?, named(copy.as_ref())?);
        let route = Route::DeleteAsset(&replica.path, release, id);
        call(transport, endpoints.request(&route, None)).await?;
    }
    Ok(answer(replica))
}

/// An asset's copy as Forgejo stores it, by its release's copy and its own.
pub(crate) async fn read_asset(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: &ReplicaKey,
    (release, copy): (Option<CopyKey>, CopyKey),
) -> Result<ReplicaAsset, Outcome> {
    let (release, id) = (named(release.as_ref())?, named(Some(&copy))?);
    let request = endpoints.request(&Route::Asset(&replica.path, release, id), None);
    let (_, asset) = stored_asset(decode(call(transport, request).await?)?)?;
    Ok(asset)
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

/// An asset's upload: one file part, `attachment`, around the engine's bytes. Its name is in
/// the query too, which the API takes as the asset's.
fn upload_request(
    endpoints: &Endpoints,
    replica: &RepositoryPath,
    release: u64,
    name: &str,
    blob: Blob,
) -> Result<Request<Bytes>, Outcome> {
    let route = Route::CreateAsset(replica, release);
    let url = with_query(endpoints.url(&route), "name", name);
    let mut request = endpoints.request(&route, None);
    *request.uri_mut() = url.as_str().parse().map_err(|_| Outcome::Validation {
        field: Some("name".into()),
    })?;
    let (content_type, body) =
        BlobBody::multipart("attachment", name, "application/octet-stream", blob);
    request
        .headers_mut()
        .insert(http::header::CONTENT_TYPE, content_type);
    request.extensions_mut().insert(body);
    Ok(request)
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

async fn reread_asset(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    (release, id): (u64, u64),
    sent: &ReplicaAsset,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let request = endpoints.request(&Route::Asset(&replica.path, release, id), None);
    let (copy, stored) = stored_asset(decode(call(transport, request).await?)?)?;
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

/// An asset as Forgejo stores it, with its copy's key. It has no label, and a URL only where
/// a person made it a link.
fn stored_asset(stored: Attachment) -> Result<(CopyKey, ReplicaAsset), Outcome> {
    let linked = stored.r#type == Some(AttachmentType::External);
    let asset = ReplicaAsset {
        name: stored.name.ok_or_else(|| missing("name"))?,
        label: None,
        url: stored
            .browser_download_url
            .filter(|_| linked)
            .map(String::from),
    };
    Ok((key(index(stored.id, "id")?), asset))
}

fn key(id: u64) -> CopyKey {
    CopyKey {
        key: id.to_string(),
        number: None,
    }
}

/// The Forgejo id of a release's or an asset's copy.
fn named(copy: Option<&CopyKey>) -> Result<u64, Outcome> {
    copy.and_then(|copy| copy.key.parse().ok())
        .ok_or_else(|| Outcome::ProtocolError {
            detail: "a release or an asset is named by no copy id".into(),
        })
}

/// What a delete answers: what a write says beside its copy.
fn answer(replica: ReplicaKey) -> Written {
    Written {
        dropped: Vec::new(),
        unfinished: None,
        key: replica,
        degraded: Vec::new(),
        copy: None,
        fingerprint: None,
        failed_escapes: Vec::new(),
    }
}
