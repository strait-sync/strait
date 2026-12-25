// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Releases and their assets: listed whole from the fake forge as a source, with the download
//! of an asset's bytes described for the engine; and written to it as a destination, an
//! asset's bytes from the engine's handle to them (PROTO-24).
//!
//! No release is ever created or updated as a draft: Forgejo publishes a draft whenever its
//! tag is pushed (FJ-26). The forge dates a release itself, as Forgejo does, unless it is one
//! that takes dates (see [`FakeForge::numbering`]).

use bytes::Bytes;
use http::{Method, Request, StatusCode};
use strait_sdk::blob::BlobBody;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{
    Actor, ActorKind, Asset, AssetKind, Dialect, Markdown, ObjectKind, Origin, Release, Snapshot,
};
use strait_sdk::protocol::{
    BlobRequest, BlobSource, BlobUpload, CopyKey, Cursor, IncompleteObject, List, Listed, Outcome,
    ReplicaAsset, ReplicaKey, ReplicaObject, ReplicaRelease, RepositoryPath, Written,
};
use strait_sdk::request::{url_with_segments, with_query};
use strait_sdk::transport::send;
use url::Url;

use crate::issues::id;
use crate::{API, FakeForge, answered, api};

impl FakeForge {
    /// Every release of a repository with its assets, newest first.
    pub(crate) async fn list_releases(&self, arguments: List) -> Result<Listed, Outcome> {
        let releases: Vec<api::Release> = self.get(self.releases_url(&arguments.path, &[])).await?;
        let mut listed = Listed {
            relations: Vec::new(),
            snapshots: Vec::new(),
            incomplete: Vec::new(),
            cursor: Cursor("{}".into()),
        };
        for release in releases {
            match self.release(release, &arguments.repository) {
                Ok(release) => listed.snapshots.push(Snapshot::Release(release)),
                Err(incomplete) => listed.incomplete.push(incomplete),
            }
        }
        Ok(listed)
    }

    /// A release's snapshot, or why it is none: one whose author the forge can't say.
    fn release(
        &self,
        release: api::Release,
        repository: &Origin,
    ) -> Result<Release, IncompleteObject> {
        let origin = self.origin(ObjectKind::Release, release.id);
        let Some(author) = release.author else {
            return Err(IncompleteObject {
                origin,
                fields: vec!["author".into()],
                reason: "the forge can't say who made it".into(),
            });
        };
        Ok(Release {
            origin,
            repository: repository.clone(),
            tag: format!("refs/tags/{}", release.tag),
            name: release.name,
            body: release.body.map(|text| Markdown {
                dialect: Dialect::Gfm,
                text,
            }),
            author: Actor {
                instance: self.instance.clone(),
                id: author.id,
                url: url_with_segments(&self.url, [author.login.as_str()]).to_string(),
                login: author.login,
                kind: ActorKind::User,
            },
            draft: release.draft,
            prerelease: release.prerelease,
            latest: release.latest,
            published_at: release.published_at.filter(|_| !release.draft),
            assets: release
                .assets
                .into_iter()
                .map(|asset| Asset {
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
                })
                .collect(),
        })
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
        })
    }

    /// Creates a release, published, then re-reads it for the result.
    pub(crate) async fn create_release(
        &self,
        replica: ReplicaKey,
        release: ReplicaRelease,
        mask: FieldMask<'_>,
    ) -> Result<Written, Outcome> {
        let create = api::CreateRelease {
            tag: release.tag.clone(),
            name: mask.has("name").then(|| release.name.clone()),
            body: mask.has("body").then(|| release.body.clone()),
            draft: false,
            prerelease: release.prerelease && mask.has("prerelease"),
            published_at: release.published_at.filter(|_| mask.has("published_at")),
        };
        let url = self.releases_url(&replica.path, &[]);
        let created = self.exchange(Method::POST, url, Some(&create)).await?;
        let created: api::Release = match created.status() {
            StatusCode::CONFLICT | StatusCode::UNPROCESSABLE_ENTITY => {
                return Err(refused("tag"));
            }
            _ => answered(&created)?,
        };
        self.reread_release(replica, created.id, &release, mask)
            .await
    }

    /// Edits a release by its copy's id, the fields in the mask only, then re-reads it.
    pub(crate) async fn update_release(
        &self,
        replica: ReplicaKey,
        copy: Option<CopyKey>,
        release: ReplicaRelease,
        mask: FieldMask<'_>,
    ) -> Result<Written, Outcome> {
        let release_id = named(copy.as_ref())?;
        let edit = api::EditRelease {
            name: mask.has("name").then(|| release.name.clone()),
            body: mask.has("body").then(|| release.body.clone()),
            prerelease: mask.has("prerelease").then_some(release.prerelease),
            published_at: release.published_at.filter(|_| mask.has("published_at")),
        };
        let url = self.releases_url(&replica.path, &[release_id]);
        let _: api::Release = self.call(Method::PATCH, url, Some(&edit)).await?;
        self.reread_release(replica, release_id, &release, mask)
            .await
    }

    /// Deletes a release, and the forge its assets with it.
    pub(crate) async fn delete_release(
        &self,
        replica: ReplicaKey,
        copy: Option<CopyKey>,
    ) -> Result<Written, Outcome> {
        let url = self.releases_url(&replica.path, &[named(copy.as_ref())?]);
        self.send(Method::DELETE, url, None::<&()>).await?;
        Ok(deleted(replica))
    }

    /// A release's copy as the forge stores it, by its id.
    pub(crate) async fn read_release_copy(
        &self,
        replica: &ReplicaKey,
        copy: &CopyKey,
    ) -> Result<ReplicaRelease, Outcome> {
        let url = self.releases_url(&replica.path, &[id(&copy.key)?]);
        Ok(stored_release(self.get(url).await?))
    }

    async fn reread_release(
        &self,
        replica: ReplicaKey,
        release_id: u64,
        sent: &ReplicaRelease,
        mask: FieldMask<'_>,
    ) -> Result<Written, Outcome> {
        let url = self.releases_url(&replica.path, &[release_id]);
        let stored = stored_release(self.get(url).await?);
        Ok(written(replica, release_id, sent, &stored, mask))
    }

    /// Uploads an asset to its release's copy, its bytes the engine's to send, and answers
    /// with what the forge holds.
    pub(crate) async fn upload_asset(&self, arguments: BlobUpload) -> Result<Written, Outcome> {
        let ReplicaObject::Asset(asset) = arguments.object else {
            return Err(Outcome::refused("an upload of an asset's bytes"));
        };
        let mask = FieldMask::new(&arguments.mask);
        let url = self.new_asset_url(&arguments.replica, &arguments.parent, &asset, mask)?;
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(url.as_str())
            .header(http::header::ACCEPT, "application/json")
            .header(http::header::CONTENT_TYPE, "application/octet-stream")
            .body(Bytes::new())
            .expect("a request built from a parsed URL is valid");
        request.extensions_mut().insert(API);
        request.extensions_mut().insert(BlobBody {
            before: Bytes::new(),
            blob: arguments.blob,
            after: Bytes::new(),
        });
        let created = send(&self.transport, request).await?;
        asset_created(arguments.replica, &created, &asset, mask)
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
        asset_created(replica, &created, &asset, mask)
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

    /// `/api/repositories/{owner}/{name}/releases`, or one release's under it.
    fn releases_url(&self, repository: &RepositoryPath, release: &[u64]) -> Url {
        let release: Vec<String> = release.iter().map(u64::to_string).collect();
        self.api(
            [
                "repositories",
                &repository.owner,
                &repository.name,
                "releases",
            ]
            .into_iter()
            .chain(release.iter().map(String::as_str)),
        )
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

/// The id a copy the item must name has.
fn named(copy: Option<&CopyKey>) -> Result<u64, Outcome> {
    let copy = copy.ok_or_else(|| Outcome::ProtocolError {
        detail: "a write or a read of a release or an asset names no copy".into(),
    })?;
    id(&copy.key)
}

fn refused(field: &str) -> Outcome {
    Outcome::Validation {
        field: Some(field.to_string()),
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
    let of_a_refused_type = || {
        serde_json::from_slice::<api::Refusal>(response.body())
            .is_ok_and(|refusal| refusal.reason == api::ASSET_TYPE)
    };
    match response.status() {
        StatusCode::PAYLOAD_TOO_LARGE => return Err(refused("size")),
        StatusCode::CONFLICT => return Err(refused("name")),
        StatusCode::UNPROCESSABLE_ENTITY if of_a_refused_type() => {
            return Err(refused("content_type"));
        }
        _ => {}
    }
    let created: api::Asset = answered(response)?;
    let asset_id = created.id;
    let stored = stored_asset(created);
    Ok(written(replica, asset_id, sent, &stored, mask))
}

fn written<T: serde::Serialize>(
    replica: ReplicaKey,
    copy: u64,
    sent: &T,
    stored: &T,
    mask: FieldMask<'_>,
) -> Written {
    Written {
        dropped: Vec::new(),
        unfinished: None,
        key: replica,
        degraded: mask.differing(sent, stored),
        copy: Some(CopyKey {
            key: copy.to_string(),
            number: None,
        }),
        fingerprint: Some(mask.fingerprint(stored)),
        failed_escapes: Vec::new(),
    }
}

fn deleted(replica: ReplicaKey) -> Written {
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

fn stored_release(stored: api::Release) -> ReplicaRelease {
    ReplicaRelease {
        name: stored.name.unwrap_or_default(),
        body: stored.body.unwrap_or_default(),
        tag: stored.tag,
        prerelease: stored.prerelease,
        latest: Some(stored.latest),
        published_at: stored.published_at,
    }
}

fn stored_asset(stored: api::Asset) -> ReplicaAsset {
    ReplicaAsset {
        name: stored.name,
        label: stored.label,
        url: stored.url,
    }
}
