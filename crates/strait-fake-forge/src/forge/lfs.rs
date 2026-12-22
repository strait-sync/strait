// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Git LFS objects: what a test adds to a repository, and the LFS server `git-lfs` talks
//! to, under each repository's Git URL as on Forgejo, GitHub and GitLab: the batch API at
//! `<repository>.git/info/lfs/objects/batch` and the objects at
//! `<repository>.git/info/lfs/objects/<oid>`, with the basic transfer.
//!
//! A repository's objects are files in its bare repository, `lfs/objects/<aa>/<bb>/<oid>`,
//! the layout `git-lfs` keeps locally, so that they follow it through a rename. An
//! instance without an LFS server, or a repository whose LFS is off, answers every LFS
//! request `404`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use axum::Json;
use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use strait_sdk::protocol::NamespaceKind;

use super::{Forge, authenticated, token};

/// The media type of the batch API's requests and answers.
const MEDIA_TYPE: &str = "application/vnd.git-lfs+json";

impl Forge {
    /// Adds `content` to the LFS objects of `owner/name`, and returns the pointer file that
    /// names it, which a test commits in its place.
    pub fn lfs_object(&self, owner: &str, name: &str, content: &[u8]) -> String {
        let oid = hex(&Sha256::digest(content));
        let path = object_path(&self.path(owner, name), &oid);
        std::fs::create_dir_all(path.parent().expect("an object has a directory"))
            .expect("the forge's root is writable");
        std::fs::write(&path, content).expect("the forge's root is writable");
        pointer(&oid, content.len() as u64)
    }

    /// The oids of the LFS objects `owner/name` holds.
    pub fn lfs_objects(&self, owner: &str, name: &str) -> BTreeSet<String> {
        let root = self.path(owner, name).join("lfs/objects");
        let mut oids = BTreeSet::new();
        for first in read_dir(&root) {
            for second in read_dir(&first) {
                for object in read_dir(&second) {
                    let oid = object.file_name().and_then(|name| name.to_str());
                    if let Some(oid) = oid.filter(|oid| valid(oid)) {
                        oids.insert(oid.to_string());
                    }
                }
            }
        }
        oids
    }

    /// Runs an LFS server, or not, as Forgejo's `LFS_START_SERVER`: off, every LFS request
    /// is `404`, and the probe reports no LFS server (GIT-24, FJ-10).
    pub fn set_lfs_server(&self, on: bool) {
        self.state().limits.lfs_disabled = !on;
    }
}

/// The pointer file Git LFS commits in place of an object (the v1 specification).
pub fn pointer(oid: &str, size: u64) -> String {
    format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {size}\n")
}

/// A batch request: the objects `git-lfs` is about to download or upload.
#[derive(Debug, Deserialize)]
struct Batch {
    operation: String,
    objects: Vec<Pointer>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Pointer {
    oid: String,
    size: u64,
}

/// The batch API's answer for one object: where to transfer it, if it needs a transfer,
/// or why it can't be.
#[derive(Debug, Serialize)]
struct Answered {
    oid: String,
    size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    actions: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<serde_json::Value>,
}

/// Serves an LFS request for `owner/name`, whose Git path is `path`, under `/git/`: the
/// account's token is needed, and an upload is a push, which only the user may make to
/// their own namespace, and an archived repository takes none. A request naming its account
/// twice is `400`, as nginx answers one in front of a forge.
pub(super) async fn lfs(
    forge: &Forge,
    (owner, name): (&str, &str),
    rest: &str,
    request: axum::extract::Request,
) -> Response {
    let named = request.headers().get_all(http::header::AUTHORIZATION);
    if named.iter().count() > 1 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let account = match authenticated(forge, request.headers()) {
        Ok(account) => account,
        Err(response) => return response,
    };
    let (disabled, namespace) = {
        let state = forge.state();
        (state.limits.lfs_disabled, state.namespace(owner))
    };
    let (Some(namespace), Some(repository)) = (namespace, forge.get(owner, name)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if disabled || repository.lfs_off {
        return StatusCode::NOT_FOUND.into_response();
    }
    let may_push = !repository.archived
        && (namespace.kind == NamespaceKind::Organization || namespace.id == account.id);
    let base = format!(
        "{}git/{owner}/{name}.git/info/lfs/objects",
        forge.shared.url
    );
    let root = forge.path(owner, name);
    let method = request.method().clone();
    let headers = request.headers().clone();
    let Ok(body) = axum::body::to_bytes(request.into_body(), usize::MAX).await else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match (method, rest) {
        (Method::POST, "objects/batch") => {
            // Under a name of the forge's own, as GitLab answers one: not the header the
            // request came with.
            let account = format!("lfs:{}", token(&headers).unwrap_or_default());
            let account = base64::engine::general_purpose::STANDARD.encode(account);
            batch(&root, &base, may_push, &format!("Basic {account}"), &body)
        }
        (Method::GET, object) => match object.strip_prefix("objects/").filter(|oid| valid(oid)) {
            Some(oid) => download(&root, oid),
            None => StatusCode::NOT_FOUND.into_response(),
        },
        (Method::PUT, object) => match object.strip_prefix("objects/").filter(|oid| valid(oid)) {
            Some(_) if !may_push => StatusCode::FORBIDDEN.into_response(),
            Some(oid) => upload(&root, oid, &headers, &body),
            None => StatusCode::NOT_FOUND.into_response(),
        },
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The batch API: per object, a download where the repository holds it and a `404`
/// where it doesn't; an upload where it doesn't hold it, and nothing to do where it does.
/// A transfer comes with the header that authorizes it, `authorization`.
fn batch(root: &Path, base: &str, may_push: bool, authorization: &str, body: &[u8]) -> Response {
    let Ok(batch) = serde_json::from_slice::<Batch>(body) else {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    };
    let upload = match batch.operation.as_str() {
        "download" => false,
        "upload" if may_push => true,
        "upload" => return StatusCode::FORBIDDEN.into_response(),
        _ => return StatusCode::UNPROCESSABLE_ENTITY.into_response(),
    };
    let objects: Vec<Answered> = batch
        .objects
        .into_iter()
        .map(|object| {
            let held = valid(&object.oid) && object_path(root, &object.oid).is_file();
            let href = || {
                serde_json::json!({
                    "href": format!("{base}/{}", object.oid),
                    "header": { "Authorization": authorization },
                })
            };
            let (actions, error) = match (upload, held) {
                (false, true) => (Some(serde_json::json!({ "download": href() })), None),
                (false, false) => (
                    None,
                    Some(serde_json::json!({ "code": 404, "message": "Object does not exist" })),
                ),
                (true, true) => (None, None),
                (true, false) => (Some(serde_json::json!({ "upload": href() })), None),
            };
            Answered {
                oid: object.oid,
                size: object.size,
                actions,
                error,
            }
        })
        .collect();
    let mut response =
        Json(serde_json::json!({ "transfer": "basic", "objects": objects })).into_response();
    response.headers_mut().insert(
        http::header::CONTENT_TYPE,
        MEDIA_TYPE.parse().expect("a media type is a header value"),
    );
    response
}

fn download(root: &Path, oid: &str) -> Response {
    match std::fs::read(object_path(root, oid)) {
        Ok(content) => Response::new(Body::from(content)),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Stores an uploaded object, once its bytes are the object its oid names.
fn upload(root: &Path, oid: &str, headers: &HeaderMap, body: &[u8]) -> Response {
    let declared = headers
        .get(http::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    if hex(&Sha256::digest(body)) != oid || declared.is_some_and(|length| length != body.len()) {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    let path = object_path(root, oid);
    let written = path
        .parent()
        .map(std::fs::create_dir_all)
        .unwrap_or(Ok(()))
        .and_then(|()| {
            let partial = path.with_extension("partial");
            std::fs::write(&partial, body)?;
            std::fs::rename(&partial, &path)
        });
    match written {
        Ok(()) => StatusCode::OK.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Where a repository's object `oid` is kept.
fn object_path(repository: &Path, oid: &str) -> PathBuf {
    repository
        .join("lfs/objects")
        .join(&oid[..2])
        .join(&oid[2..4])
        .join(oid)
}

/// An oid as Git LFS writes it: 64 lowercase hexadecimal digits.
fn valid(oid: &str) -> bool {
    oid.len() == 64 && oid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn read_dir(path: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(path)
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default();
    entries.sort();
    entries
}
