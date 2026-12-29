// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The assets of releases: the download of one's bytes described for the engine, from the fake
//! forge as a source; and written to it as a destination, their bytes from the engine's handle
//! to them (PROTO-24), or a link alone.

use bytes::Bytes;
use http::{Method, Request, StatusCode};
use strait_sdk::blob::BlobBody;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{Asset, AssetKind, ObjectKind};
use strait_sdk::protocol::{
    Blob, BlobRequest, BlobSource, BlobUpload, CopyKey, Outcome, ReplicaAsset, ReplicaKey,
    ReplicaObject, RepositoryPath, Written,
};
use strait_sdk::request::with_query;
use strait_sdk::transport::send;
use url::Url;

use crate::attachments::may_be;
use crate::issues::id;
use crate::releases::{deleted, named, refused, written};
use crate::{API, FakeForge, answered, api};

impl FakeForge {
    /// An asset as its release's snapshot holds it.
    pub(crate) fn asset(&self, asset: api::Asset) -> Asset {
        Asset {
            origin: self.origin(ObjectKind::Asset, asset.id),
            kind: match asset.url {
                Some(_) => AssetKind::Link,
                None => AssetKind::File,
            },
            name: asset.name,
            label: asset.label,
            content_type: asset.content_type,
            size: asset.size,
            digest: asset.digest,
            created_at: asset.created_at,
            url: asset.url,
        }
    }

    /// The download of an asset's bytes, which the forge answers with a redirect to its
    /// storage, on another origin.
    pub(crate) fn download(&self, arguments: BlobSource) -> Result<BlobRequest, Outcome> {
        if arguments.origin.kind != ObjectKind::Asset {
            return Err(Outcome::refused("a download of an asset's bytes"));
        }
        let path = &arguments.path;
        let url = self.api([
            "repositories",
            &path.owner,
            &path.name,
            "assets",
            &arguments.origin.key,
        ]);
        Ok(BlobRequest {
            url: url.to_string(),
            headers: Vec::new(),
            bucket: API.0.to_string(),
            anonymous: None,
            name: None,
        })
    }

    /// Uploads an asset to its release's copy, its bytes the engine's to send, and answers
    /// with what the forge holds. One to resume may hold its name already: it is that upload
    /// where its size is the same, and is replaced otherwise (ENG-85).
    pub(crate) async fn upload_asset(&self, arguments: BlobUpload) -> Result<Written, Outcome> {
        let ReplicaObject::Asset(asset) = arguments.object else {
            return Err(Outcome::refused("an upload of an asset's bytes"));
        };
        let mask = FieldMask::new(&arguments.mask);
        let Some(parent) = &arguments.parent else {
            return Err(Outcome::refused("an asset's upload with no release"));
        };
        if let Some(pending) = &arguments.resume
            && let Some(held) = self.asset_named(&arguments.replica, parent, &asset).await?
        {
            let same = held.size == Some(arguments.blob.size);
            if same && may_be(pending, held.id, held.created_at) {
                let id = held.id;
                let stored = stored_asset(held);
                return Ok(written(arguments.replica, id, &asset, &stored, mask));
            }
            // Cut short, or another file's: it holds the name.
            let release = named(Some(parent))?;
            let url = self.asset_url(&arguments.replica.path, release, held.id);
            self.send(Method::DELETE, url, None::<&()>).await?;
        }
        let url = self.new_asset_url(&arguments.replica, parent, &asset, mask)?;
        let created = self.send_blob(url, arguments.blob).await?;
        asset_created(arguments.replica, &created, &asset, mask)
    }

    /// Sends the engine's bytes, alone in the body, and returns the answer whatever its status.
    pub(crate) async fn send_blob(
        &self,
        url: Url,
        blob: Blob,
    ) -> Result<http::Response<Bytes>, Outcome> {
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(url.as_str())
            .header(http::header::ACCEPT, "application/json")
            .header(http::header::CONTENT_TYPE, "application/octet-stream")
            .body(Bytes::new())
            .expect("a request built from a parsed URL is valid");
        request.extensions_mut().insert(API);
        request.extensions_mut().insert(self.check());
        request.extensions_mut().insert(BlobBody {
            before: Bytes::new(),
            blob,
            after: Bytes::new(),
        });
        Ok(send(&self.transport, request).await?)
    }

    /// Creates an asset that is a link alone, for a forge that takes no bytes (SCOPE-11).
    pub(crate) async fn create_asset(
        &self,
        replica: ReplicaKey,
        parent: Option<CopyKey>,
        asset: ReplicaAsset,
        mask: FieldMask<'_>,
    ) -> Result<Written, Outcome> {
        let (Some(parent), Some(target)) = (parent, &asset.url) else {
            return Err(Outcome::ProtocolError {
                detail: "an asset created as a write item names no release, or no URL".into(),
            });
        };
        let url = self.new_asset_url(&replica, &parent, &asset, mask)?;
        let url = with_query(url, "url", target);
        let created = self.exchange(Method::POST, url, None::<&()>).await?;
        if created.status() == StatusCode::CONFLICT
            && let Some(held) = self.asset_named(&replica, &parent, &asset).await?
            && held.url == asset.url
        {
            // The same link, under its unique name: an earlier create of it landed.
            let id = held.id;
            return Ok(written(replica, id, &asset, &stored_asset(held), mask));
        }
        asset_created(replica, &created, &asset, mask)
    }

    /// The asset of a release's copy that has the name of `asset`, which no other of it has.
    async fn asset_named(
        &self,
        replica: &ReplicaKey,
        release: &CopyKey,
        asset: &ReplicaAsset,
    ) -> Result<Option<api::Asset>, Outcome> {
        let url = self.releases_url(&replica.path, &[id(&release.key)?]);
        let release: api::Release = self.get(url).await?;
        Ok(release
            .assets
            .into_iter()
            .find(|one| one.name == asset.name))
    }

    /// Edits an asset by its release's copy and its own, the fields in the mask only.
    pub(crate) async fn update_asset(
        &self,
        replica: ReplicaKey,
        parent: Option<CopyKey>,
        copy: Option<CopyKey>,
        asset: ReplicaAsset,
        mask: FieldMask<'_>,
    ) -> Result<Written, Outcome> {
        let (release, asset_id) = (named(parent.as_ref())?, named(copy.as_ref())?);
        let edit = api::EditAsset {
            name: mask.has("name").then(|| asset.name.clone()),
            label: mask
                .has("label")
                .then(|| asset.label.clone().unwrap_or_default()),
            url: asset.url.clone().filter(|_| mask.has("url")),
        };
        let url = self.asset_url(&replica.path, release, asset_id);
        let stored: api::Asset = self.call(Method::PATCH, url, Some(&edit)).await?;
        let stored = stored_asset(stored);
        Ok(written(replica, asset_id, &asset, &stored, mask))
    }

    pub(crate) async fn delete_asset(
        &self,
        replica: ReplicaKey,
        parent: Option<CopyKey>,
        copy: Option<CopyKey>,
    ) -> Result<Written, Outcome> {
        // It went with its release, and this forge keeps nothing of it apart.
        if parent.is_none() {
            return Ok(deleted(replica));
        }
        let (release, asset) = (named(parent.as_ref())?, named(copy.as_ref())?);
        let url = self.asset_url(&replica.path, release, asset);
        self.send(Method::DELETE, url, None::<&()>).await?;
        Ok(deleted(replica))
    }

    /// An asset's copy as the forge stores it, by its release's copy and its own.
    pub(crate) async fn read_asset_copy(
        &self,
        replica: &ReplicaKey,
        parent: Option<&CopyKey>,
        copy: &CopyKey,
    ) -> Result<ReplicaAsset, Outcome> {
        let url = self.asset_url(&replica.path, named(parent)?, id(&copy.key)?);
        Ok(stored_asset(self.get(url).await?))
    }

    fn asset_url(&self, repository: &RepositoryPath, release: u64, asset: u64) -> Url {
        self.api([
            "repositories",
            &repository.owner,
            &repository.name,
            "releases",
            &release.to_string(),
            "assets",
            &asset.to_string(),
        ])
    }

    /// Where an asset is created, with its name, and its label where the write sets it.
    fn new_asset_url(
        &self,
        replica: &ReplicaKey,
        parent: &CopyKey,
        asset: &ReplicaAsset,
        mask: FieldMask<'_>,
    ) -> Result<Url, Outcome> {
        let url = self.api([
            "repositories",
            &replica.path.owner,
            &replica.path.name,
            "releases",
            &id(&parent.key)?.to_string(),
            "assets",
        ]);
        let url = with_query(url, "name", &asset.name);
        Ok(match asset.label.as_deref().filter(|_| mask.has("label")) {
            Some(label) => with_query(url, "label", label),
            None => url,
        })
    }
}

/// What the forge answers an asset's create: too big, of a type it refuses, or under a name
/// another asset has, each a refusal of that field.
fn asset_created(
    replica: ReplicaKey,
    response: &http::Response<Bytes>,
    sent: &ReplicaAsset,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    match response.status() {
        StatusCode::PAYLOAD_TOO_LARGE => return Err(refused("size")),
        StatusCode::CONFLICT => return Err(refused("name")),
        StatusCode::UNPROCESSABLE_ENTITY if refused_for(response, api::ASSET_TYPE) => {
            return Err(refused("content_type"));
        }
        _ => {}
    }
    let created: api::Asset = answered(response)?;
    let asset_id = created.id;
    let stored = stored_asset(created);
    Ok(written(replica, asset_id, sent, &stored, mask))
}

/// Whether the forge's refusal names this reason.
pub(crate) fn refused_for(response: &http::Response<Bytes>, reason: &str) -> bool {
    serde_json::from_slice::<api::Refusal>(response.body())
        .is_ok_and(|refusal| refusal.reason == reason)
}

fn stored_asset(stored: api::Asset) -> ReplicaAsset {
    ReplicaAsset {
        name: stored.name,
        label: stored.label,
        url: stored.url,
    }
}
