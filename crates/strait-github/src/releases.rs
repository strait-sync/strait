// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reading releases (GH-15, GH-21, GH-28, GH-33).
//!
//! A flagged repository's releases are listed whole through REST, since GraphQL has no
//! asset `label`: `GET /repos/{o}/{r}/releases`, every page, each release with all its
//! assets, drafts among them where the token has push access. The one GitHub shows as the
//! latest is `GET /repos/{o}/{r}/releases/latest`, which the listing doesn't say. A
//! release's origin is its `id`. What is an asset's own is in [`crate::assets`].

use jiff::Timestamp;
use serde::Deserialize;
use strait_sdk::model::{Dialect, Markdown, ObjectKind, Origin, Release, Snapshot};
use strait_sdk::protocol::{Cursor, IncompleteObject, List, Listed, Outcome, RepositoryPath};
use strait_sdk::request::{url_with_segments, with_query};

use crate::actor::RestUser;
use crate::assets::RestAsset;
use crate::client::Client;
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
        match release.into_release(client, instance, &arguments.repository, latest) {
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

/// `/repos/{o}/{r}/releases`, or `under` it.
pub(crate) fn releases_url(
    endpoints: &Endpoints,
    path: &RepositoryPath,
    under: &[&str],
) -> url::Url {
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

impl RestRelease {
    /// The release's snapshot, or the fields that keep it from being one (GH-36).
    fn into_release(
        self,
        client: &Client,
        instance: &str,
        repository: &Origin,
        latest: Option<u64>,
    ) -> Result<Release, IncompleteObject> {
        let origin = Origin {
            instance: instance.to_string(),
            kind: ObjectKind::Release,
            key: self.id.to_string(),
        };
        let author = self.author.as_ref();
        let author = author.map(|author| author.actor(client, instance));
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
