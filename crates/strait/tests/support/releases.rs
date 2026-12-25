// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Releases and attachments on the mock forges: GitHub's, listed with their assets, whose bytes it redirects
//! to a signed storage on another origin; Forgejo's, with their assets uploaded into them; and
//! GitLab's, with their links and the project's uploads. A destination takes a release only on
//! a tag its repository holds. An attachment's bytes are on GitHub's storage too, which takes
//! no token, and go into a Forgejo issue's list or among a GitLab project's uploads.

use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::Response;
use bytes::Bytes;
use serde_json::{Value, json};

use super::{Recorded, json as answer, record_in, refs, serve, status};

/// A release's page on a mock GitLab holds its web address only to be told from its URL.
const DOWNLOADS: &str = "https://gitlab.example/replicas/widgets/-/releases/downloads";

/// The files of a forge, by an asset's or an upload's id: a mock's release only names one.
#[derive(Default)]
pub struct Files(Mutex<Vec<(u64, Bytes)>>);

impl Files {
    pub fn put(&self, id: u64, bytes: impl Into<Bytes>) {
        self.0.lock().unwrap().push((id, bytes.into()));
    }

    pub fn get(&self, id: u64) -> Option<Bytes> {
        let files = self.0.lock().unwrap();
        let (_, bytes) = files.iter().find(|(held, _)| *held == id)?;
        Some(bytes.clone())
    }

    pub fn take(&self, id: u64) -> bool {
        let mut files = self.0.lock().unwrap();
        let before = files.len();
        files.retain(|(held, _)| *held != id);
        files.len() < before
    }
}

/// GitHub's signed storage, on an origin of its own: the files, and what it was asked.
#[derive(Default)]
pub struct Storage {
    pub files: Files,
    pub requests: Mutex<Vec<Recorded>>,
}

impl Storage {
    /// Serves an attachment, by the id its file name starts with, or its own segment.
    pub async fn attachment(&self, request: Request) -> Response {
        let recorded = record_in(&self.requests, request).await;
        let path = recorded.path.split('?').next().unwrap();
        let mut ids = path.split(['/', '-']).filter_map(|part| part.parse().ok());
        match ids.find_map(|id| self.files.get(id)) {
            Some(bytes) => Response::new(Body::from(bytes)),
            None => status(StatusCode::NOT_FOUND),
        }
    }
}

/// Serves a storage on its own port, and returns its base URL.
pub async fn storage() -> (String, Arc<Storage>) {
    let storage = Arc::new(Storage::default());
    let app = Router::new()
        .fallback(
            async |State(storage): State<Arc<Storage>>, request: Request| {
                let recorded = record_in(&storage.requests, request).await;
                let id = recorded.path.trim_start_matches("/signed/").parse();
                match id.ok().and_then(|id| storage.files.get(id)) {
                    Some(bytes) => Response::new(Body::from(bytes)),
                    None => status(StatusCode::NOT_FOUND),
                }
            },
        )
        .with_state(storage.clone());
    (serve(app).await, storage)
}

/// GitHub's `/repos/{o}/{r}/releases`, `rest` under it, over the `releases` it lists.
pub fn github(releases: &[Value], method: &Method, rest: &[&str], storage: &str) -> Response {
    match (method, rest) {
        (&Method::GET, []) => answer(StatusCode::OK, releases.into()),
        (&Method::GET, ["latest"]) => {
            let shown =
                |release: &&Value| release["draft"] == false && release["prerelease"] == false;
            let date = |release: &&Value| release["published_at"].as_str().map(str::to_string);
            let latest = releases.iter().filter(shown).max_by_key(date);
            latest.map_or(status(StatusCode::NOT_FOUND), |latest| {
                answer(StatusCode::OK, latest.clone())
            })
        }
        (&Method::GET, ["assets", id]) => {
            let mut response = status(StatusCode::FOUND);
            let signed = format!("{storage}signed/{id}");
            let headers = response.headers_mut();
            headers.insert("location", signed.parse().unwrap());
            response
        }
        _ => status(StatusCode::NOT_FOUND),
    }
}

/// Whether a bare repository holds a tag.
fn holds_tag(repository: &Path, tag: &Value) -> bool {
    refs(repository).contains_key(&format!("refs/tags/{}", tag.as_str().unwrap()))
}

/// The file part of a multipart request: its name and its bytes.
fn file_part(request: &Recorded) -> (String, Bytes) {
    let kind = request.headers["content-type"].to_str().unwrap();
    let boundary = kind.split_once("boundary=").expect("a multipart body").1;
    let find = |in_: &[u8], text: &str| {
        let found = in_.windows(text.len()).position(|at| at == text.as_bytes());
        found.unwrap_or_else(|| panic!("no {text:?} in the body"))
    };
    let body = &request.body[..];
    let head = find(body, "\r\n\r\n");
    let headers = std::str::from_utf8(&body[..head]).unwrap();
    let name = headers.split_once("filename=\"").unwrap().1;
    let name = name.split('"').next().unwrap().to_string();
    let content = &body[head + 4..];
    let end = find(content, &format!("\r\n--{boundary}--"));
    (name, Bytes::copy_from_slice(&content[..end]))
}

/// Whether `object` is the one a path names by `id`.
fn is(object: &Value, id: &str) -> bool {
    object["id"].as_u64() == id.parse().ok()
}

fn by_id<'a>(objects: &'a mut [Value], id: &str) -> Option<&'a mut Value> {
    objects.iter_mut().find(|object| is(object, id))
}

fn removed(objects: &mut Vec<Value>, id: &str) -> Response {
    let before = objects.len();
    objects.retain(|object| !is(object, id));
    match objects.len() < before {
        true => status(StatusCode::NO_CONTENT),
        false => status(StatusCode::NOT_FOUND),
    }
}

/// Forgejo's `/repos/{o}/{r}/releases`, `rest` under it, over the `releases` it holds: a
/// release dated by its tag, and its assets, their bytes in `files`.
pub fn forgejo(
    repository: &Path,
    releases: &mut Vec<Value>,
    files: &Files,
    request: &Recorded,
    rest: &[&str],
) -> Response {
    let edit = |object: &mut Value| {
        let option: Value = serde_json::from_slice(&request.body).unwrap();
        for (field, value) in option.as_object().unwrap() {
            if !value.is_null() {
                object[field] = value.clone();
            }
        }
    };
    match (&request.method, rest) {
        (&Method::POST, []) => {
            let mut release = json!({
                "id": 31 + releases.len(),
                "published_at": "2026-12-01T00:00:00Z",
                "assets": [],
            });
            edit(&mut release);
            if !holds_tag(repository, &release["tag_name"]) {
                return status(StatusCode::NOT_FOUND);
            }
            releases.push(release.clone());
            answer(StatusCode::CREATED, release)
        }
        (&Method::GET, ["latest"]) => {
            let shown = releases
                .iter()
                .rfind(|release| release["prerelease"] == false);
            shown.map_or(status(StatusCode::NOT_FOUND), |latest| {
                answer(StatusCode::OK, latest.clone())
            })
        }
        (&Method::DELETE, [id]) => removed(releases, id),
        (method, [id, rest @ ..]) => {
            let Some(release) = by_id(releases, id) else {
                return status(StatusCode::NOT_FOUND);
            };
            if rest.is_empty() {
                if method == Method::PATCH {
                    edit(release);
                }
                return answer(StatusCode::OK, release.clone());
            }
            let assets = release["assets"].as_array_mut().unwrap();
            match (method, rest) {
                (&Method::POST, ["assets"]) => {
                    let (name, bytes) = file_part(request);
                    let id = 41 + assets.len() as u64;
                    let asset = json!({
                        "id": id,
                        "name": name,
                        "size": bytes.len(),
                        "browser_download_url": format!("https://forgejo.example/{name}"),
                        "type": "attachment",
                    });
                    files.put(id, bytes);
                    assets.push(asset.clone());
                    answer(StatusCode::CREATED, asset)
                }
                (&Method::DELETE, ["assets", id]) => removed(assets, id),
                (method, ["assets", id]) => match by_id(assets, id) {
                    Some(asset) => {
                        if method == Method::PATCH {
                            edit(asset);
                        }
                        answer(StatusCode::OK, asset.clone())
                    }
                    None => status(StatusCode::NOT_FOUND),
                },
                _ => status(StatusCode::NOT_FOUND),
            }
        }
        _ => status(StatusCode::NOT_FOUND),
    }
}

/// Forgejo's `/repos/{o}/{r}/issues/{n}/assets`: a file taken into an issue's list, of a type
/// the instance allows. Its URL is on the `ROOT_URL` the instance was given, which isn't where
/// it answers.
pub fn forgejo_attachment(files: &Files, request: &Recorded) -> Response {
    let (name, bytes) = file_part(request);
    if !name.ends_with(".png") {
        return status(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let id = 61 + files.0.lock().unwrap().len() as u64;
    let uuid = format!("0000{id}00-6f0b-4c53-9d7e-1a2b3c4d5e6f");
    let attachment = json!({
        "id": id,
        "name": name,
        "size": bytes.len(),
        "uuid": uuid,
        "browser_download_url": format!("https://forgejo.example/attachments/{uuid}"),
        "type": "attachment",
    });
    files.put(id, bytes);
    answer(StatusCode::CREATED, attachment)
}

/// GitLab's `/projects/{id}/releases`, `rest` under it, over the project's `releases`, the
/// tag in its path one segment. A release that isn't there refuses an edit or a deletion with
/// `403`.
pub fn gitlab(
    repository: &Path,
    releases: &mut Vec<Value>,
    method: &Method,
    rest: &[&str],
    body: &Value,
) -> Response {
    let set = |object: &mut Value, fields: &[&str]| {
        for field in fields {
            if let Some(value) = body.get(field) {
                object[field] = value.clone();
            }
        }
    };
    if rest.is_empty() {
        if method == Method::GET {
            let mut listed = releases.clone();
            listed.sort_by_key(|release| release["released_at"].to_string());
            listed.reverse();
            listed.truncate(1);
            return answer(StatusCode::OK, listed.into());
        }
        assert_eq!(body.get("ref"), None, "a release makes no tag");
        let tag = &body["tag_name"];
        if releases.iter().any(|release| release["tag_name"] == *tag) {
            return status(StatusCode::CONFLICT);
        }
        if !holds_tag(repository, tag) {
            return status(StatusCode::UNPROCESSABLE_ENTITY);
        }
        let mut release = json!({ "tag_name": tag, "name": tag, "links": [] });
        set(&mut release, &["name", "description", "released_at"]);
        releases.push(release.clone());
        return answer(StatusCode::CREATED, release);
    }
    let tag = rest[0].replace("%2F", "/");
    let Some(at) = releases
        .iter()
        .position(|release| release["tag_name"] == tag)
    else {
        return match *method {
            Method::GET => status(StatusCode::NOT_FOUND),
            _ => status(StatusCode::FORBIDDEN),
        };
    };
    if let [_, "assets", "links", rest @ ..] = rest {
        let links = releases[at]["links"].as_array_mut().unwrap();
        let link = |object: &mut Value| {
            set(object, &["name", "url", "link_type"]);
            object["direct_asset_url"] = match body.get("direct_asset_path") {
                Some(path) => format!("{DOWNLOADS}{}", path.as_str().unwrap()).into(),
                None => object["url"].clone(),
            };
        };
        return match (method, rest) {
            (&Method::POST, []) => {
                if links.iter().any(|held| held["name"] == body["name"]) {
                    let message = json!({ "message": ["Name has already been taken"] });
                    return answer(StatusCode::BAD_REQUEST, message);
                }
                let mut created = json!({ "id": 801 + links.len() });
                link(&mut created);
                links.push(created.clone());
                answer(StatusCode::CREATED, created)
            }
            (&Method::DELETE, [id]) => removed(links, id),
            (method, [id]) => match by_id(links, id) {
                Some(held) => {
                    if method == Method::PUT {
                        link(held);
                    }
                    answer(StatusCode::OK, held.clone())
                }
                None => status(StatusCode::NOT_FOUND),
            },
            _ => status(StatusCode::NOT_FOUND),
        };
    }
    match *method {
        Method::DELETE => answer(StatusCode::OK, releases.remove(at)),
        Method::PUT => {
            set(&mut releases[at], &["name", "description", "released_at"]);
            answer(StatusCode::OK, releases[at].clone())
        }
        _ => answer(StatusCode::OK, releases[at].clone()),
    }
}

/// GitLab's `/projects/{id}/uploads`: a file taken, and one deleted by its id.
pub fn gitlab_uploads(project: u64, files: &Files, request: &Recorded, rest: &[&str]) -> Response {
    match (&request.method, rest) {
        (&Method::POST, []) => {
            let (name, bytes) = file_part(request);
            let id = 901 + files.0.lock().unwrap().len() as u64;
            files.put(id, bytes);
            let full_path = format!("/-/project/{project}/uploads/5ec2e7{id}/{name}");
            let uploaded = json!({ "id": id, "full_path": full_path });
            answer(StatusCode::CREATED, uploaded)
        }
        (&Method::DELETE, [id]) => match files.take(id.parse().unwrap()) {
            true => status(StatusCode::NO_CONTENT),
            false => status(StatusCode::BAD_REQUEST),
        },
        _ => status(StatusCode::NOT_FOUND),
    }
}
