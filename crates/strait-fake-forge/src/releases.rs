// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Releases: listed whole from the fake forge as a source, with their assets, and written to it
//! as a destination. What is an asset's own is in [`crate::assets`].
//!
//! No release is ever created or updated as a draft: Forgejo publishes a draft whenever its
//! tag is pushed (FJ-26). The forge dates a release itself, as Forgejo does, unless it is one
//! that takes dates (see [`FakeForge::numbering`]).

use http::{Method, StatusCode};
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{Dialect, Markdown, ObjectKind, Origin, Release, Snapshot};
use strait_sdk::protocol::{
    CopyKey, Cursor, IncompleteObject, List, Listed, Outcome, ReplicaKey, ReplicaRelease,
    RepositoryPath, Written,
};
use strait_sdk::transport::sent_twice;
use url::Url;

use crate::assets::refused_for;
use crate::issues::id;
use crate::{FakeForge, answered, api};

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
            author: self.actor(author),
            draft: release.draft,
            prerelease: release.prerelease,
            latest: release.latest,
            published_at: release.published_at.filter(|_| !release.draft),
            assets: release
                .assets
                .into_iter()
                .map(|asset| self.asset(asset))
                .collect(),
        })
    }

    /// Creates a release, published, then re-reads it for the result. One that fails alone is
    /// sent once more, as to Forgejo (FJ-26).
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
        let send = async || {
            let url = url.clone();
            let created = self.exchange(Method::POST, url, Some(&create)).await?;
            match created.status() {
                StatusCode::UNPROCESSABLE_ENTITY if refused_for(&created, api::TITLE_TOO_LONG) => {
                    Err(refused("name"))
                }
                StatusCode::CONFLICT | StatusCode::UNPROCESSABLE_ENTITY => Err(refused("tag")),
                _ => answered::<api::Release>(&created),
            }
        };
        let created = match send().await {
            Err(Outcome::FailedAlone) => send().await.map_err(sent_twice)?,
            created => created?,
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

    /// `/api/repositories/{owner}/{name}/releases`, or one release's under it.
    pub(crate) fn releases_url(&self, repository: &RepositoryPath, release: &[u64]) -> Url {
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
}

/// The id a copy the item must name has.
pub(crate) fn named(copy: Option<&CopyKey>) -> Result<u64, Outcome> {
    let copy = copy.ok_or_else(|| Outcome::ProtocolError {
        detail: "a write or a read names no copy".into(),
    })?;
    id(&copy.key)
}

pub(crate) fn refused(field: &str) -> Outcome {
    Outcome::Validation {
        field: Some(field.to_string()),
    }
}

pub(crate) fn written<T: serde::Serialize>(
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
        url: None,
        fingerprint: Some(mask.fingerprint(stored)),
        failed_escapes: Vec::new(),
    }
}

pub(crate) fn deleted(replica: ReplicaKey) -> Written {
    Written {
        dropped: Vec::new(),
        unfinished: None,
        key: replica,
        degraded: Vec::new(),
        copy: None,
        url: None,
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
