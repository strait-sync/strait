// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The assets of releases (FJ-29), each by its id under its release's, re-read for the result
//! (FJ-35).
//!
//! An asset is a release attachment under its file name, so that its download keeps GitHub's
//! URL shape. Its label has no field, and goes on its release's fields line.

use bytes::Bytes;
use forgejo_api::structs::{Attachment, AttachmentType, EditAttachmentOptions};
use http::{Request, StatusCode};
use strait_sdk::blob::BlobBody;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::protocol::{
    Blob, BlobUpload, CopyKey, Outcome, ReplicaAsset, ReplicaKey, ReplicaObject, RepositoryPath,
    Written,
};
use strait_sdk::request::with_query;
use strait_sdk::transport::{HttpService, send};

use crate::endpoints::{Endpoints, Route};
use crate::releases::{answer, key, named};
use crate::write::{index, json_request, unfinished};
use crate::{call, decode, missing, outcome};

/// The copies a call about an asset names: its release's, under which the forge finds it, and
/// its own.
pub(crate) struct AssetCopies {
    pub(crate) release: Option<CopyKey>,
    pub(crate) asset: Option<CopyKey>,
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
    let release = named(parent.as_ref())?;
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
        // file is ever taken, and the asset is left out rather than uploaded again.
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
    let reread = reread(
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
pub(crate) async fn update(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    copies: AssetCopies,
    asset: ReplicaAsset,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let (release, id) = (
        named(copies.release.as_ref())?,
        named(copies.asset.as_ref())?,
    );
    let option = EditAttachmentOptions {
        browser_download_url: None,
        name: mask.has("name").then(|| asset.name.clone()),
    };
    let route = Route::EditAsset(&replica.path, release, id);
    let request = json_request(endpoints, &route, &option);
    let _: Attachment = decode(call(transport, request).await?)?;
    reread(transport, endpoints, replica, (release, id), &asset, mask).await
}

/// Deletes an asset, by its release's copy's id and its own. With no release, it went with
/// it, and Forgejo keeps nothing of it apart.
pub(crate) async fn delete(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    copies: AssetCopies,
) -> Result<Written, Outcome> {
    if let Some(release) = copies.release {
        let (release, id) = (named(Some(&release))?, named(copies.asset.as_ref())?);
        let route = Route::DeleteAsset(&replica.path, release, id);
        call(transport, endpoints.request(&route, None)).await?;
    }
    Ok(answer(replica))
}

/// An asset's copy as Forgejo stores it, by its release's copy and its own.
pub(crate) async fn read(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: &ReplicaKey,
    copies: AssetCopies,
) -> Result<ReplicaAsset, Outcome> {
    let (release, id) = (
        named(copies.release.as_ref())?,
        named(copies.asset.as_ref())?,
    );
    let request = endpoints.request(&Route::Asset(&replica.path, release, id), None);
    let (_, asset) = stored(decode(call(transport, request).await?)?)?;
    Ok(asset)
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

async fn reread(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    (release, id): (u64, u64),
    sent: &ReplicaAsset,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let request = endpoints.request(&Route::Asset(&replica.path, release, id), None);
    let (copy, stored) = stored(decode(call(transport, request).await?)?)?;
    Ok(Written {
        degraded: mask.differing(sent, &stored),
        copy: Some(copy),
        fingerprint: Some(mask.fingerprint(&stored)),
        ..answer(replica)
    })
}

/// An asset as Forgejo stores it, with its copy's key. It has no label, and a URL only where
/// a person made it a link.
fn stored(stored: Attachment) -> Result<(CopyKey, ReplicaAsset), Outcome> {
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
