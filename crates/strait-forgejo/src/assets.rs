// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The assets of releases (FJ-29), each by its id under its release's, re-read for the result
//! (FJ-35).
//!
//! An asset is a release attachment under its file name, so that its download keeps GitHub's
//! URL shape. Its label has no field, and goes on its release's fields line.

use forgejo_api::structs::{Attachment, AttachmentType, EditAttachmentOptions};
use strait_sdk::field_mask::FieldMask;
use strait_sdk::protocol::{
    BlobUpload, CopyKey, Outcome, ReplicaAsset, ReplicaKey, ReplicaObject, Written,
};
use strait_sdk::request::uri;
use strait_sdk::transport::HttpService;

use crate::endpoints::{Endpoints, Route};
use crate::releases::key;
use crate::write::{answer, index, json_request, named, unfinished};
use crate::{call, decode, missing, uploads};

/// The copies a call about an asset names: its release's, under which the forge finds it, and
/// its own.
pub(crate) struct AssetCopies {
    pub(crate) release: Option<CopyKey>,
    pub(crate) asset: Option<CopyKey>,
}

/// Uploads one asset into a release's copy, under its file name (FJ-29), then re-reads it. The
/// release is a replica, whose assets' names are unique: when an earlier upload may have landed,
/// the one that has the name is it if its size is the file's, and is replaced if it isn't
/// (FJ-31).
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
        resume,
    } = arguments
    else {
        return Err(Outcome::ProtocolError {
            detail: "an upload of something that isn't a release's asset".into(),
        });
    };
    let mask = FieldMask::new(&mask);
    let release = named(parent.as_ref())?;
    let path = &replica.path;
    let holder = Route::Release(path, release);
    let mut landed = None;
    if let Some(pending) = &resume {
        let list = (Route::Assets(path, release), holder);
        let mut others = Vec::new();
        for held in uploads::named(transport, endpoints, list, &asset.name, pending).await? {
            if uploads::is_of_size(&held, blob.size)? {
                landed = Some(held);
                break;
            }
            others.push(index(held.id, "id")?);
        }
        if landed.is_none() {
            for id in others {
                let route = Route::DeleteAsset(path, release, id);
                match call(transport, endpoints.request(&route, None)).await {
                    Ok(_) | Err(Outcome::NotFound) => {}
                    Err(outcome) => return Err(outcome),
                }
            }
        }
    }
    let stored = match landed {
        Some(landed) => landed,
        None => {
            let into = (Route::CreateAsset(path, release), holder);
            uploads::file(transport, endpoints, into, &asset.name, blob).await?
        }
    };
    let id = index(stored.id, "id")?;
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
            .map(|url| uri(&url)),
    };
    Ok((key(index(stored.id, "id")?), asset))
}
