// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reading releases and their assets (GH-15, GH-21, GH-28, GH-33, GH-34, GH-38).
//!
//! A flagged repository's releases are listed whole through REST, since GraphQL has no
//! asset `label`: `GET /repos/{o}/{r}/releases`, every page, each release with all its
//! assets, drafts among them where the token has push access. The one GitHub shows as the
//! latest is `GET /repos/{o}/{r}/releases/latest`, which the listing doesn't say. A
//! release's origin is its `id` and so is an asset's: one replaced under the same name is
//! another asset. An asset's bytes are never read here: [`download`] describes the request
//! the engine sends for them.

use jiff::Timestamp;
use serde::Deserialize;
use strait_sdk::model::{
    Asset, AssetKind, Dialect, Markdown, ObjectKind, Origin, Release, Snapshot,
};
use strait_sdk::protocol::{
    BlobRequest, BlobSource, Cursor, HttpHeader, IncompleteObject, List, Listed, Outcome,
    RepositoryPath,
};
use strait_sdk::request::{url_with_segments, with_query};

use crate::actor::RestUser;
use crate::client::{Client, REST};
use crate::endpoints::Endpoints;
use crate::{WHOLE_LISTING, rest};

/// Every release of a repository.
pub(crate) async fn list(
    client: &Client,
    endpoints: &Endpoints,
    instance: &str,
    arguments: List,
) -> Result<Listed, Outcome> {
    let url = with_query(
        releases_url(endpoints, &arguments.path, &[]),
        "per_page",
        "100",
    );
    let listing: rest::Listing<RestRelease> =
        rest::all_pages(client, url.as_str(), "releases").await?;
    // GitHub never shows a draft or a prerelease as the latest.
    let latest = if listing
        .items
        .iter()
        .any(|release| !release.draft && !release.prerelease)
    {
        latest(client, endpoints, &arguments.path).await?
    } else {
        None
    };
    let mut listed = Listed {
        relations: Vec::new(),
        snapshots: Vec::new(),
        incomplete: Vec::new(),
        cursor: Cursor(WHOLE_LISTING.to_string()),
    };
    for release in listing.items {
        match release.into_release(instance, &arguments.repository, latest) {
            Ok(release) => listed.snapshots.push(Snapshot::Release(release)),
            Err(incomplete) => listed.incomplete.push(incomplete),
        }
    }
    Ok(listed)
}

/// The `id` of the release GitHub shows as the repository's latest, if it shows one.
async fn latest(
    client: &Client,
    endpoints: &Endpoints,
    path: &RepositoryPath,
) -> Result<Option<u64>, Outcome> {
    #[derive(Deserialize)]
    struct Latest {
        id: u64,
    }
    let url = releases_url(endpoints, path, &["latest"]);
    match rest::get(client, url.as_str()).await {
        Ok(answer) => Ok(Some(rest::decode::<Latest>(&answer.body)?.id)),
        // The listing was readable: there is none.
        Err(Outcome::NotFound) => Ok(None),
        Err(outcome) => Err(outcome),
    }
}

/// The download of an asset's bytes (GH-38). GitHub answers it with a redirect to signed
/// storage, on another origin, which gets no credential: the engine strips it (PROTO-23).
pub(crate) fn download(
    endpoints: &Endpoints,
    arguments: &BlobSource,
) -> Result<BlobRequest, Outcome> {
    if arguments.origin.kind != ObjectKind::Asset {
        return Err(Outcome::refused(format!(
            "a download of a {}'s bytes",
            arguments.origin.kind
        )));
    }
    let url = releases_url(
        endpoints,
        &arguments.path,
        &["assets", &arguments.origin.key],
    );
    Ok(BlobRequest {
        url: url.to_string(),
        headers: vec![HttpHeader {
            name: "accept".into(),
            value: "application/octet-stream".into(),
        }],
        bucket: REST.0.to_string(),
    })
}

/// `/repos/{o}/{r}/releases`, or `under` it.
fn releases_url(endpoints: &Endpoints, path: &RepositoryPath, under: &[&str]) -> url::Url {
    let releases = ["repos", path.owner.as_str(), &path.name, "releases"];
    url_with_segments(
        &endpoints.api,
        releases.into_iter().chain(under.iter().copied()),
    )
}

/// A release as GitHub's REST API answers it, with only the fields the model reads.
#[derive(Debug, Clone, Deserialize)]
struct RestRelease {
    id: u64,
    tag_name: String,
    name: Option<String>,
    body: Option<String>,
    draft: bool,
    prerelease: bool,
    published_at: Option<Timestamp>,
    author: Option<RestUser>,
    #[serde(default)]
    assets: Vec<RestAsset>,
}

#[derive(Debug, Clone, Deserialize)]
struct RestAsset {
    id: u64,
    name: String,
    label: Option<String>,
    state: String,
    content_type: Option<String>,
    size: u64,
    digest: Option<String>,
    created_at: Timestamp,
}

impl RestRelease {
    /// The release's snapshot, or the fields that keep it from being one (GH-36).
    fn into_release(
        self,
        instance: &str,
        repository: &Origin,
        latest: Option<u64>,
    ) -> Result<Release, IncompleteObject> {
        let origin = Origin {
            instance: instance.to_string(),
            kind: ObjectKind::Release,
            key: self.id.to_string(),
        };
        let author = self.author.as_ref().map(|author| author.actor(instance));
        // REST keeps the last publication's time on a release turned back into a draft
        // (GH-33, ADR 0004).
        let published_at = self.published_at.filter(|_| !self.draft);
        let mut unread = Vec::new();
        if !matches!(author, Some(Ok(_))) {
            unread.push("author".to_string());
        }
        if published_at.is_none() && !self.draft {
            unread.push("published_at".to_string());
        }
        let Some(Ok(author)) = author.filter(|_| unread.is_empty()) else {
            return Err(IncompleteObject {
                origin,
                fields: unread,
                reason: "GitHub answered the release without a field it always has".into(),
            });
        };
        Ok(Release {
            repository: repository.clone(),
            tag: format!("refs/tags/{}", self.tag_name),
            name: self.name.filter(|name| !name.is_empty()),
            body: self
                .body
                .filter(|body| !body.is_empty())
                .map(|text| Markdown {
                    dialect: Dialect::Gfm,
                    text,
                }),
            author,
            draft: self.draft,
            prerelease: self.prerelease,
            latest: latest == Some(self.id),
            published_at,
            assets: self
                .assets
                .into_iter()
                .filter(RestAsset::is_uploaded)
                .map(|asset| asset.into_asset(instance))
                .collect(),
            origin,
        })
    }
}

impl RestAsset {
    /// Whether its bytes are there: one whose upload failed or goes on has none to copy, and
    /// GitHub shows it to nobody. Its upload's end moves its release's update time.
    fn is_uploaded(&self) -> bool {
        self.state == "uploaded"
    }

    fn into_asset(self, instance: &str) -> Asset {
        Asset {
            origin: Origin {
                instance: instance.to_string(),
                kind: ObjectKind::Asset,
                key: self.id.to_string(),
            },
            kind: AssetKind::File,
            name: self.name,
            label: self.label.filter(|label| !label.is_empty()),
            content_type: self.content_type.filter(|value| !value.is_empty()),
            size: Some(self.size),
            digest: self.digest.as_deref().and_then(sha256),
            created_at: self.created_at,
            url: None,
        }
    }
}

/// A digest as the model holds it, the SHA-256 in lowercase hexadecimal: GitHub writes its
/// algorithm before it, and an asset uploaded before it kept digests has none.
fn sha256(digest: &str) -> Option<String> {
    let digits = digest.strip_prefix("sha256:")?;
    (digits.len() == 64 && digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| digits.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_digest_is_its_sha256_in_lowercase_hex() {
        let digits = "26A34E75D326C6E0466DC6680784AB787A509E70BB8B2C7B5C48C2A9C6CEBB30";
        assert_eq!(
            sha256(&format!("sha256:{digits}")),
            Some(digits.to_ascii_lowercase())
        );
        for other in ["", digits, "sha512:26a34e", "sha256:26a34e", "sha256:"] {
            assert_eq!(sha256(other), None, "{other:?}");
        }
    }
}
