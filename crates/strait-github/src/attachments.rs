// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Attachments: the files GitHub keeps for the bodies that embed them (GH-28, GH-37).
//!
//! An attachment's origin is its `user-attachments` uuid, or its path for a file and for the
//! forms older than that. GitHub answers `404` to an installation token for the URL a body
//! holds. The body's HTML carries another, signed and short-lived, which takes no token: it is
//! read for each download, just before it (ADR 0008). A file GitHub signs no URL for is asked
//! for where the body links it, with no token either, which a public repository's answers.

use serde::Deserialize;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{BlobRequest, BlobSource, EmbeddedIn, Outcome, RepositoryPath};
use strait_sdk::request::{path_segments, uri, url_with_segments};
use url::Url;

use crate::client::{Client, REST};
use crate::endpoints::Endpoints;
use crate::pages::{digits, segments_under};
use crate::rest;

/// The media type of an object with its body's HTML.
const FULL: &str = "application/vnd.github.full+json";

/// The key of the attachment `url` leads to, if it does to one (GH-28).
pub(crate) fn key(url: &Url, endpoints: &Endpoints) -> Option<String> {
    let number = |segment: &String| digits(segment).is_some();
    let path = || Some(url.path().to_string());
    if let Some(root) = &endpoints.images
        && let Some(segments) = segments_under(url, root)
    {
        return match segments.as_slice() {
            [account, _file] if number(account) => path(),
            _ => None,
        };
    }
    let segments = segments_under(url, &endpoints.web)?;
    match segments.as_slice() {
        [root, form, uuid] if root == "user-attachments" && form == "assets" => {
            is_uuid(uuid).then(|| uuid.to_ascii_lowercase())
        }
        [root, form, id, _name] if root == "user-attachments" && form == "files" => {
            number(id).then(path)?
        }
        [_owner, _repository, form, id, _name] if form == "files" => number(id).then(path)?,
        [_owner, _repository, form, account, uuid] if form == "assets" => {
            (number(account) && is_uuid(uuid)).then(path)?
        }
        _ => None,
    }
}

/// Whether `text` is a uuid as GitHub writes one, hyphens included.
fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(at, byte)| match at {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// The download of an attachment's bytes, whose URL the object that embeds it is read for
/// (GH-37).
pub(crate) async fn download(
    client: &Client,
    endpoints: &Endpoints,
    arguments: &BlobSource,
) -> Result<BlobRequest, Outcome> {
    let Some(embedded_in) = &arguments.embedded_in else {
        return Err(Outcome::refused(
            "an attachment's download without the object that embeds it",
        ));
    };
    let key = &arguments.origin.key;
    let linked = linked(key, endpoints)
        .ok_or_else(|| Outcome::refused("an attachment that isn't one of GitHub's"))?;
    let html = body_html(client, endpoints, &arguments.path, embedded_in).await?;
    let signed = signed(&html, key, &endpoints.signed);
    let url = signed.unwrap_or(linked);
    Ok(BlobRequest {
        name: Some(file_name(&url, key)),
        url: uri(&url),
        headers: Vec::new(),
        bucket: REST.0.to_string(),
        anonymous: Some(true),
    })
}

/// The URL a body links the attachment `key` by. A key is only taken for what [`key`] makes of
/// a URL on one of GitHub's own hosts.
fn linked(key: &str, endpoints: &Endpoints) -> Option<Url> {
    if is_uuid(key) {
        let segments = ["user-attachments", "assets", key];
        return Some(url_with_segments(&endpoints.web, segments));
    }
    let mut roots = [Some(&endpoints.web), endpoints.images.as_ref()]
        .into_iter()
        .flatten();
    roots.find_map(|root| {
        let mut url = root.clone();
        url.set_path(key);
        (self::key(&url, endpoints).as_deref() == Some(key)).then_some(url)
    })
}

#[derive(Deserialize)]
struct Embedding {
    id: u64,
    body_html: Option<String>,
}

/// The HTML of the body of an issue or a comment. Another issue at that number is
/// `not_found`.
async fn body_html(
    client: &Client,
    endpoints: &Endpoints,
    path: &RepositoryPath,
    of: &EmbeddedIn,
) -> Result<String, Outcome> {
    let number = of.number.to_string();
    let object: &[&str] = match of.origin.kind {
        ObjectKind::Comment => &["comments", &of.origin.key],
        _ => &[&number],
    };
    let url = url_with_segments(
        &endpoints.api,
        ["repos", path.owner.as_str(), &path.name, "issues"]
            .into_iter()
            .chain(object.iter().copied()),
    );
    let answer = rest::get_as(client, url.as_str(), FULL).await?;
    let found: Embedding = rest::decode(&answer.body)?;
    if found.id.to_string() != of.origin.key {
        return Err(Outcome::NotFound);
    }
    Ok(found.body_html.unwrap_or_default())
}

/// The URL on GitHub's storage, under `root`, that `html` holds for the attachment `key`: its
/// path has the attachment's uuid, or is the one an older image has. Nothing else a body's
/// author can write in it is taken for one.
fn signed(html: &str, key: &str, root: &Url) -> Option<Url> {
    let last = key.rsplit('/').next().unwrap_or(key);
    let uuid = is_uuid(last).then_some(last);
    let mut urls = html.match_indices(root.as_str()).filter_map(|(at, _)| {
        let rest = &html[at..];
        let ends = |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>');
        let written = &rest[..rest.find(ends).unwrap_or(rest.len())];
        Url::parse(&written.replace("&amp;", "&")).ok()
    });
    let under = root.path().trim_end_matches('/');
    urls.find(|url| match uuid {
        Some(uuid) => url.path().contains(uuid),
        None => url.path().strip_prefix(under) == Some(key),
    })
}

/// The name of the file `url` leads to. One on the storage starts with ids, which its uuid
/// follows.
fn file_name(url: &Url, key: &str) -> String {
    let name = path_segments(url).pop().unwrap_or_default();
    match name.find(key) {
        Some(at) => name[at..].to_string(),
        None => name,
    }
}
