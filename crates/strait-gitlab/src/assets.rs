// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A release's assets as copies (GL-30, GL-31): a project upload of the bytes, then a release
//! link to it by the project's id, which outlives a rename. Where GitLab takes no bytes, the
//! link alone, to the file at its source (SCOPE-11). A copy's key is its link's id, and its
//! number the upload's, by which the bytes are deleted (GL-33).
//!
//! A link has one name, the asset's label or else its file name, and a path under its release,
//! `/<file name>`, where GitLab takes that one. What a copy holds is read back from the two.

use gitlab::api::Endpoint;
use gitlab::api::projects::releases::links::{
    CreateReleaseLink, DeleteReleaseLink, GetReleaseLink, LinkType, UpdateReleaseLink,
};
use serde::Deserialize;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::protocol::{
    BlobUpload, CopyKey, Outcome, PendingUpload, ReplicaAsset, ReplicaKey, ReplicaObject, Written,
};
use strait_sdk::request::{path_segments, uri};
use url::Url;

use crate::client::Client;
use crate::listing::Listing;
use crate::outcome::Refusal;
use crate::projects::{id_of, identified};
use crate::releases::{self, tag_of};
use crate::repositories::built;
use crate::uploads;
use crate::written::{unfinished, written};

/// The longest path GitLab takes for a link under its release, in characters.
const DIRECT_PATH_LIMIT: usize = 128;

/// The copies a call about an asset names: its release's, under which GitLab finds it, and its
/// own.
pub(crate) struct AssetCopies {
    pub(crate) release: Option<CopyKey>,
    pub(crate) asset: Option<CopyKey>,
}

/// A release link, as GitLab answers one.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Link {
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) url: String,
    /// Its URL under the release, or `url` again for one with no path there.
    pub(crate) direct_asset_url: Option<String>,
}

/// Uploads an asset's bytes, then links them in its release's copy, and re-reads the link.
/// Bytes whose link GitLab refused are deleted: nothing would name them. One sent before, whose
/// answer never came, is completed when its link landed (GL-34).
pub(crate) async fn upload(client: &Client, arguments: BlobUpload) -> Result<Written, Outcome> {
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
    let project = id_of(&replica)?;
    let parent = parent.ok_or_else(unnamed)?;
    tag_of(&parent)?;
    if let Some(pending) = &resume
        && let Some(landed) = landed(client, project, &parent, (&asset, blob.size), pending).await?
    {
        let mask = FieldMask::new(&mask);
        return created(client, replica, &parent, landed, &asset, mask).await;
    }
    let uploaded = uploads::upload(client, project, &asset.name, blob).await?;
    let linked = async {
        let url = uploaded.url()?;
        let linked = link(client, project, &parent, &url, &asset).await;
        linked.map_err(refused_field)
    };
    match linked.await {
        Ok(link) => {
            let mask = FieldMask::new(&mask);
            let number = uploaded.id;
            created(client, replica, &parent, (link, number), &asset, mask).await
        }
        Err(outcome) => {
            let answered = matches!(
                outcome,
                Outcome::Validation { .. } | Outcome::NotFound | Outcome::Refused { .. }
            );
            if let Some(id) = uploaded.id.filter(|_| answered) {
                // The link's outcome is the write's, whatever becomes of this.
                let _ = uploads::delete(client, project, id).await;
            }
            Err(outcome)
        }
    }
}

/// What is left of an asset's upload whose answer never came: its link and its upload's id,
/// where GitLab lists it, when both landed. What landed alone is deleted, since nothing says an
/// upload's secret, and it is all to do again.
///
/// The link is known by its name, which is its release's alone, and by its file. Its bytes are
/// the one upload of the same file in the listing. With none, they are gone, and with several,
/// nothing says which are its: with another asset's, a deletion of the one would take the
/// bytes of the other.
async fn landed(
    client: &Client,
    project: u64,
    release: &CopyKey,
    (asset, size): (&ReplicaAsset, u64),
    pending: &PendingUpload,
) -> Result<Option<(Link, Option<u64>)>, Outcome> {
    let tag = tag_of(release)?;
    let uploads = uploads::under(client, project);
    let mut links = links(client, project, tag).await?;
    links.retain(|link| {
        let id = link.id.to_string();
        let taken = pending.taken.iter().any(|copy| copy.key == id);
        !taken && link.url.starts_with(&uploads) && as_uploaded(&asset.name, &file_name(&link.url))
    });
    let named = |name: &str| links.iter().find(|link| link.name == name).cloned();
    let link = asset.label.as_deref().and_then(named);
    let link = link.or_else(|| named(&asset.name));
    let left = uploads::left(client, project, (&asset.name, size), pending).await?;
    if let Some(link) = link {
        match left.as_deref() {
            None => return Ok(Some((link, None))),
            Some([upload]) => return Ok(Some((link, Some(*upload)))),
            Some(_) => delete_link(client, project, tag, link.id).await?,
        }
    }
    for upload in left.unwrap_or_default() {
        uploads::delete(client, project, upload).await?;
    }
    Ok(None)
}

/// Links an asset to its file at the source, with no bytes, and re-reads the link. A release
/// has one link to a URL: when GitLab refuses this one, the link there to the same URL under the
/// same name is an earlier create's that landed, whose answer never came, and completes the asset
/// (GL-34).
pub(crate) async fn create(
    client: &Client,
    replica: ReplicaKey,
    release: Option<CopyKey>,
    asset: ReplicaAsset,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let release = release.ok_or_else(unnamed)?;
    let url = asset.url.as_deref().ok_or_else(|| Outcome::ProtocolError {
        detail: "an asset to link names no URL".into(),
    })?;
    let project = id_of(&replica)?;
    let link = match link(client, project, &release, url, &asset).await {
        Err(refusal)
            if ["name", "url", "filepath"]
                .iter()
                .any(|of| refusal.taken(of)) =>
        {
            let links = links(client, project, tag_of(&release)?).await?;
            // One to the same file under another name is someone's, or another asset's.
            let ours = |name: &str| name == asset.name || Some(name) == asset.label.as_deref();
            let landed = links
                .into_iter()
                .find(|link| link.url == url && ours(&link.name));
            landed.ok_or_else(|| refused_field(refusal))?
        }
        link => link.map_err(refused_field)?,
    };
    created(client, replica, &release, (link, None), &asset, mask).await
}

/// Writes a link's name, its path under the release and, for one with no bytes, its URL, then
/// re-reads it. A file name GitLab takes no path of leaves the one it had.
pub(crate) async fn update(
    client: &Client,
    replica: ReplicaKey,
    copies: AssetCopies,
    asset: ReplicaAsset,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let project = id_of(&replica)?;
    let release = copies.release.ok_or_else(unnamed)?;
    let tag = tag_of(&release)?;
    let (copy, id) = identified(copies.asset, "release asset")?;
    let edit = |name| {
        let mut edit = UpdateReleaseLink::builder();
        edit.project(project).tag_name(tag).link_id(id).name(name);
        if let Some(path) = direct_path(&asset.name) {
            edit.direct_asset_path(path);
        }
        if let Some(url) = asset.url.as_deref().filter(|_| mask.has("url")) {
            edit.url(url);
        }
        built(edit.build())
    };
    let edited = write_named(client, &asset, edit).await;
    edited.map_err(refused_field)?;
    reread(client, replica, (&release, &copy), &asset, mask).await
}

/// Deletes an asset's bytes, then its link: one stopped between the two is done again whole.
/// With no release, its link went with it, and only the bytes are left. A GitLab that deletes
/// no upload gave none's id, and keeps them.
pub(crate) async fn delete(
    client: &Client,
    replica: ReplicaKey,
    copies: AssetCopies,
) -> Result<Written, Outcome> {
    let project = id_of(&replica)?;
    let (copy, id) = identified(copies.asset, "release asset")?;
    if let Some(upload) = copy.number {
        uploads::delete(client, project, upload).await?;
    }
    if let Some(release) = copies.release {
        delete_link(client, project, tag_of(&release)?, id).await?;
    }
    Ok(written(replica, Vec::new(), Vec::new()))
}

async fn delete_link(client: &Client, project: u64, tag: &str, link: u64) -> Result<(), Outcome> {
    let delete = DeleteReleaseLink::builder()
        .project(project)
        .tag_name(tag)
        .link_id(link)
        .build();
    client.call(&built(delete)?).await?;
    Ok(())
}

/// `GET /projects/:id/releases/:tag_name/assets/links`.
pub(crate) fn listing(project: u64, tag: &str) -> Listing {
    let release = releases::path(project, tag);
    Listing::new(format!("{release}/assets/links"))
}

/// Every link of a release.
async fn links(client: &Client, project: u64, tag: &str) -> Result<Vec<Link>, Outcome> {
    let links = listing(project, tag).entries(client, |link: &Link| link.id, |_| false);
    Ok(links.await?)
}

/// An asset's copy as GitLab stores it (GL-39), by its release's copy and its own.
pub(crate) async fn read(
    client: &Client,
    replica: &ReplicaKey,
    copies: AssetCopies,
) -> Result<ReplicaAsset, Outcome> {
    let release = copies.release.ok_or_else(unnamed)?;
    let (copy, _) = identified(copies.asset, "release asset")?;
    stored(client, replica, (&release, &copy)).await
}

/// Creates the link of an asset to `url`, under its release's copy.
async fn link(
    client: &Client,
    project: u64,
    release: &CopyKey,
    url: &str,
    asset: &ReplicaAsset,
) -> Result<Link, Refusal> {
    let tag = tag_of(release)?;
    let link = |name| {
        let mut link = CreateReleaseLink::builder();
        link.project(project)
            .tag_name(tag)
            .name(name)
            .url(url)
            .link_type(LinkType::Other);
        if let Some(path) = direct_path(&asset.name) {
            link.direct_asset_path(path);
        }
        built(link.build())
    };
    write_named(client, asset, link).await
}

/// Writes a link under its asset's label, or its file name when it has none. Links' names are
/// one release's alone: a label another link has gives way to the file name.
async fn write_named<'a, E>(
    client: &Client,
    asset: &'a ReplicaAsset,
    request: impl Fn(&'a str) -> Result<E, Outcome>,
) -> Result<Link, Refusal>
where
    E: Endpoint + Sync,
{
    let label = asset.label.as_deref().unwrap_or(&asset.name);
    match client.get(&request(label)?).await {
        Err(refusal) if refusal.taken("name") && label != asset.name => {
            client.get(&request(&asset.name)?).await
        }
        written => written,
    }
}

/// The outcome of a refused link, the field GitLab names under the protocol's name.
fn refused_field(refusal: Refusal) -> Outcome {
    refusal.of_named(&[("name", "name"), ("filepath", "name"), ("url", "url")])
}

/// The path of an asset under its release: `/<file name>`, when GitLab takes it, which it does
/// up to 128 characters, of ASCII letters, digits, `_`, `-` and `.`, the last a letter or a
/// digit. Its pattern takes any first character; one of another kind isn't worth encoding.
fn direct_path(name: &str) -> Option<String> {
    let taken = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_');
    let fits = (3..DIRECT_PATH_LIMIT).contains(&name.len())
        && name.chars().all(taken)
        && name.ends_with(|c: char| c.is_ascii_alphanumeric());
    fits.then(|| format!("/{name}"))
}

/// What a create answers: from a re-read of the link, or unfinished when that failed, so that
/// it is never created again (ENG-83).
async fn created(
    client: &Client,
    replica: ReplicaKey,
    release: &CopyKey,
    (link, upload): (Link, Option<u64>),
    sent: &ReplicaAsset,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let copy = CopyKey {
        key: link.id.to_string(),
        number: upload,
    };
    Ok(
        reread(client, replica.clone(), (release, &copy), sent, mask)
            .await
            .unwrap_or_else(|outcome| unfinished(replica, copy, Vec::new(), outcome)),
    )
}

/// The written result from a re-read, never the write's answer (GL-40).
async fn reread(
    client: &Client,
    replica: ReplicaKey,
    (release, copy): (&CopyKey, &CopyKey),
    sent: &ReplicaAsset,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let stored = stored(client, &replica, (release, copy)).await?;
    let degraded = mask.differing(sent, &stored);
    Ok(Written {
        copy: Some(copy.clone()),
        fingerprint: Some(mask.fingerprint(&stored)),
        ..written(replica, Vec::new(), degraded)
    })
}

async fn stored(
    client: &Client,
    replica: &ReplicaKey,
    (release, copy): (&CopyKey, &CopyKey),
) -> Result<ReplicaAsset, Outcome> {
    let project = id_of(replica)?;
    let (_, id) = identified(Some(copy.clone()), "release asset")?;
    let get = GetReleaseLink::builder()
        .project(project)
        .tag_name(tag_of(release)?)
        .link_id(id)
        .build();
    let link: Link = client.get(&built(get)?).await?;
    Ok(link.copy(&uploads::under(client, project)))
}

impl Link {
    /// The replica asset a written fingerprint and a read before write take: `uploads` is what
    /// the URL of an upload of the replica starts with.
    fn copy(self, uploads: &str) -> ReplicaAsset {
        let direct = self.direct_asset_url.filter(|direct| *direct != self.url);
        let name = file_name(direct.as_deref().unwrap_or(&self.url));
        let is_file = self.name == name || (direct.is_none() && as_uploaded(&self.name, &name));
        let linked = !self.url.starts_with(uploads);
        ReplicaAsset {
            label: (!is_file).then_some(self.name),
            url: linked.then(|| Url::parse(&self.url).map_or(self.url, |url| uri(&url))),
            name,
        }
    }
}

/// The file name a URL ends in.
pub(crate) fn file_name(url: &str) -> String {
    let segments = Url::parse(url).map(|url| path_segments(&url));
    segments
        .ok()
        .and_then(|mut segments| segments.pop())
        .unwrap_or_default()
}

/// Whether `file` is what GitLab names an upload of `name`: it writes `_` for each character
/// it takes in no file's name. Such a name fits no path either, and the link's is then the
/// file name itself, not a label.
pub(crate) fn as_uploaded(name: &str, file: &str) -> bool {
    name.chars().count() == file.chars().count()
        && name
            .chars()
            .zip(file.chars())
            .all(|(a, b)| a == b || b == '_')
}

fn unnamed() -> Outcome {
    Outcome::ProtocolError {
        detail: "an asset names no release's copy".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GL-30: a path GitLab would refuse is never sent: it takes 128 characters, its `/`
    /// included, of its pattern's.
    #[test]
    fn a_path_is_sent_for_a_file_name_that_fits() {
        for name in ["app.tar.gz", "a-1", ".profile", "SHA256SUMS"] {
            assert_eq!(direct_path(name), Some(format!("/{name}")), "{name}");
        }
        assert_eq!(
            direct_path(&"a".repeat(127)).map(|path| path.len()),
            Some(128)
        );
        for name in ["ab", "app+1.zip", "my app.zip", "notes.", "é.txt"] {
            assert_eq!(direct_path(name), None, "{name}");
        }
        assert_eq!(direct_path(&"a".repeat(128)), None);
    }

    #[test]
    fn a_link_reads_back_as_the_asset_it_was_made_from() {
        let uploads = "https://gitlab.example/-/project/17/uploads/";
        let copy = |name: &str, url: &str, direct: Option<&str>| {
            let link = Link {
                id: 3,
                name: name.into(),
                url: url.into(),
                direct_asset_url: Some(direct.unwrap_or(url).into()),
            };
            let copy = link.copy(uploads);
            (copy.name, copy.label, copy.url)
        };
        let upload = |file: &str| format!("{uploads}0123/{file}");
        let direct = "https://gitlab.example/acme/widgets/-/releases/v1/downloads/app.zip";
        let app = || "app.zip".to_string();
        assert_eq!(
            copy("app.zip", &upload("app.zip"), Some(direct)),
            (app(), None, None)
        );
        assert_eq!(
            copy("Linux build", &upload("app.zip"), Some(direct)),
            (app(), Some("Linux build".into()), None)
        );
        // No path, and a file name GitLab changed: the link holds the asset's own.
        assert_eq!(
            copy("my app.zip", &upload("my_app.zip"), None),
            ("my_app.zip".into(), None, None)
        );
        assert_eq!(
            copy("Linux build", &upload("app%2B1.zip"), None),
            ("app+1.zip".into(), Some("Linux build".into()), None)
        );
        // A link with no bytes says where it points.
        let source = "https://github.example/acme/widgets/releases/download/v1/app.zip";
        assert_eq!(
            copy("app.zip", source, Some(direct)),
            (app(), None, Some(source.into()))
        );
    }
}
