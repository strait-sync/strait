// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Releases as copies (GL-29): a release on a tag the replica holds, its name, its body and
//! its date native, re-read for the result (GL-40). GitLab has no prerelease, which the engine
//! renders, and picks the latest itself, which a read says for the engine to compare.
//!
//! GitLab names a release by its tag, one of the project's: its copy's key holds both, so that
//! it is one of the instance's alone.
//!
//! The `gitlab` crate creates and reads one, and lists the other endpoints as "Todo" (GL-1).

use gitlab::api::common::path_escaped;
use gitlab::api::endpoint_prelude::*;
use gitlab::api::projects::releases::{CreateRelease, ProjectReleaseByTag};
use serde::Deserialize;
use serde_json::json;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::protocol::{CopyKey, Outcome, ReplicaKey, ReplicaRelease, Written};

use crate::client::Client;
use crate::outcome::Refusal;
use crate::projects::id_of;
use crate::repositories::built;
use crate::written::{unfinished, written};

/// A release, as GitLab answers one.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Release {
    pub(crate) tag_name: String,
    pub(crate) name: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) released_at: Option<jiff::Timestamp>,
}

/// `GET /projects/:id/releases`, the first alone: they come by date, the newest first, and that
/// one is the project's latest. The crate's asks for no page of one.
#[derive(Debug)]
pub(crate) struct LatestRelease {
    pub(crate) project: u64,
}

impl Endpoint for LatestRelease {
    fn method(&self) -> Method {
        Method::GET
    }

    fn endpoint(&self) -> Cow<'static, str> {
        format!("projects/{}/releases", self.project).into()
    }

    fn parameters(&self) -> QueryParams<'_> {
        let mut parameters = QueryParams::default();
        parameters
            .push("order_by", "released_at")
            .push("sort", "desc")
            .push("per_page", 1);
        parameters
    }
}

/// `PUT /projects/:id/releases/:tag_name`: the fields given, and nothing else.
#[derive(Debug)]
pub(crate) struct EditRelease<'a> {
    pub(crate) project: u64,
    pub(crate) tag_name: &'a str,
    pub(crate) name: Option<&'a str>,
    pub(crate) description: Option<&'a str>,
    pub(crate) released_at: Option<jiff::Timestamp>,
}

impl Endpoint for EditRelease<'_> {
    fn method(&self) -> Method {
        Method::PUT
    }

    fn endpoint(&self) -> Cow<'static, str> {
        path(self.project, self.tag_name)
    }

    fn body(&self) -> Result<Option<(&'static str, Vec<u8>)>, BodyError> {
        let mut body = json!({});
        for (field, value) in [("name", self.name), ("description", self.description)] {
            if let Some(value) = value {
                body[field] = json!(value);
            }
        }
        if let Some(at) = self.released_at {
            body["released_at"] = json!(at);
        }
        JsonParams::into_body(&body)
    }
}

/// `DELETE /projects/:id/releases/:tag_name`: the release, never its tag.
#[derive(Debug)]
pub(crate) struct DeleteRelease<'a> {
    pub(crate) project: u64,
    pub(crate) tag_name: &'a str,
}

impl Endpoint for DeleteRelease<'_> {
    fn method(&self) -> Method {
        Method::DELETE
    }

    fn endpoint(&self) -> Cow<'static, str> {
        path(self.project, self.tag_name)
    }
}

/// A release's path: its tag is one segment, encoded for it (GL-3).
pub(crate) fn path(project: u64, tag_name: &str) -> Cow<'static, str> {
    format!("projects/{project}/releases/{}", path_escaped(tag_name)).into()
}

impl Release {
    /// The replica release a written fingerprint and a read before write take (GL-39).
    fn copy(self) -> ReplicaRelease {
        ReplicaRelease {
            name: self.name.unwrap_or_else(|| self.tag_name.clone()),
            tag: self.tag_name,
            body: self.description.unwrap_or_default(),
            prerelease: false,
            published_at: self.released_at,
            latest: None,
        }
    }
}

/// Creates a release on its tag, with the date the source published it at, then re-reads it.
/// It names no ref: GitLab would make a tag that isn't there from one, and refuses instead
/// (GIT-14). From the create on, a request that fails leaves the item unfinished, never
/// failed, so that it is never created again (ENG-83).
pub(crate) async fn create(
    client: &Client,
    replica: ReplicaKey,
    release: ReplicaRelease,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let project = id_of(&replica)?;
    let mut create = CreateRelease::builder();
    create.project(project).tag_name(release.tag.as_str());
    if mask.has("name") {
        create.name(release.name.as_str());
    }
    if mask.has("body") {
        create.description(release.body.as_str());
    }
    if let Some(at) = release.published_at.filter(|_| mask.has("published_at")) {
        // The crate takes another library's date.
        create.released_at(at.to_string().parse().map_err(|_| Outcome::Validation {
            field: Some("published_at".into()),
        })?);
    }
    let created = client.call(&built(create.build())?).await;
    created.map_err(|refusal| match refusal.conflict() {
        // The replica has a release on that tag already.
        true => refusal.of_field("tag"),
        false => refused_field(refusal),
    })?;
    let copy = CopyKey {
        key: format!("{project}/{}", release.tag),
        number: None,
    };
    Ok(reread(client, replica.clone(), &copy, &release, mask)
        .await
        .unwrap_or_else(|outcome| unfinished(replica, copy, Vec::new(), outcome)))
}

/// Edits a release's fields the mask names, and re-reads it.
pub(crate) async fn update(
    client: &Client,
    replica: ReplicaKey,
    copy: Option<CopyKey>,
    release: ReplicaRelease,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let project = id_of(&replica)?;
    let copy = copy.ok_or_else(unnamed)?;
    let edit = EditRelease {
        project,
        tag_name: tag_of(&copy)?,
        name: mask.has("name").then_some(release.name.as_str()),
        description: mask.has("body").then_some(release.body.as_str()),
        released_at: release.published_at.filter(|_| mask.has("published_at")),
    };
    // GitLab refuses an edit of nothing.
    let edits = edit.name.is_some() || edit.description.is_some() || edit.released_at.is_some();
    if edits && let Err(refusal) = client.call(&edit).await {
        let refused = refused_field(refusal);
        return Err(refused_or_gone(client, project, edit.tag_name, refused).await);
    }
    reread(client, replica, &copy, &release, mask).await
}

/// Deletes a release with its links. Its tag stays, and so do its assets' uploads, each
/// deleted by its own (GL-33).
pub(crate) async fn delete(
    client: &Client,
    replica: ReplicaKey,
    copy: Option<CopyKey>,
) -> Result<Written, Outcome> {
    let project = id_of(&replica)?;
    let copy = copy.ok_or_else(unnamed)?;
    let tag_name = tag_of(&copy)?;
    if let Err(refusal) = client.call(&DeleteRelease { project, tag_name }).await {
        return Err(refused_or_gone(client, project, tag_name, refusal.into()).await);
    }
    Ok(written(replica, Vec::new(), Vec::new()))
}

/// A release's copy as GitLab stores it (GL-39), and whether it is the project's latest.
pub(crate) async fn read(
    client: &Client,
    replica: &ReplicaKey,
    copy: CopyKey,
) -> Result<ReplicaRelease, Outcome> {
    let project = id_of(replica)?;
    let stored = get(client, project, tag_of(&copy)?).await?;
    let latest: Vec<Release> = client.get(&LatestRelease { project }).await?;
    let latest = latest.first().map(|latest| latest.tag_name.as_str());
    Ok(ReplicaRelease {
        latest: Some(latest == Some(stored.tag_name.as_str())),
        ..stored.copy()
    })
}

/// The tag a release's copy names.
pub(crate) fn tag_of(copy: &CopyKey) -> Result<&str, Outcome> {
    let (_, tag) = copy.key.split_once('/').ok_or_else(unnamed)?;
    Ok(tag)
}

fn unnamed() -> Outcome {
    Outcome::ProtocolError {
        detail: "a release's copy names no tag".into(),
    }
}

async fn get(client: &Client, project: u64, tag: &str) -> Result<Release, Outcome> {
    // The crate puts the tag in the path as it is given.
    let tag = path_escaped(tag).to_string();
    let get = ProjectReleaseByTag::builder()
        .project(project)
        .tag(tag)
        .build();
    Ok(client.get(&built(get)?).await?)
}

/// What a refused edit or deletion means: GitLab answers `403` for a release that isn't there,
/// as for one the account can't change, and only a read tells which.
async fn refused_or_gone(client: &Client, project: u64, tag: &str, refused: Outcome) -> Outcome {
    if !matches!(refused, Outcome::Refused { .. }) {
        return refused;
    }
    match get(client, project, tag).await {
        Err(Outcome::NotFound) => Outcome::NotFound,
        _ => refused,
    }
}

/// The written result from a re-read, never the write's answer (GL-40).
async fn reread(
    client: &Client,
    replica: ReplicaKey,
    copy: &CopyKey,
    sent: &ReplicaRelease,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let stored = get(client, id_of(&replica)?, tag_of(copy)?).await?.copy();
    let degraded = mask.differing(sent, &stored);
    Ok(Written {
        copy: Some(copy.clone()),
        fingerprint: Some(mask.fingerprint(&stored)),
        ..written(replica, Vec::new(), degraded)
    })
}

/// The outcome of a refused write, the field GitLab names under the protocol's name.
fn refused_field(refusal: Refusal) -> Outcome {
    refusal.of_named(&[
        ("name", "name"),
        ("description", "body"),
        ("released_at", "published_at"),
    ])
}
