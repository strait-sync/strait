// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Offline forges for the end-to-end tests: a GitHub answering GraphQL in its recorded
//! shapes and its issues in REST, a mocked Forgejo API, and both serving local bare
//! repositories over smart HTTP through `git http-backend`.

mod actors;
pub mod gitlab;
pub mod releases;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use base64::Engine as _;
use bytes::Bytes;
use releases::{Files, Storage};
use tokio::io::AsyncWriteExt;

pub const GITHUB_TOKEN: &str = "ghp-SENTINEL-github-token-7f3a";
/// How every token of a GitHub App's installation starts.
pub const INSTALLATION_TOKEN: &str = "ghs-SENTINEL-installation-token";
pub const FORGEJO_TOKEN: &str = "fj-SENTINEL-forgejo-token-91c2";

/// One request a mock forge received.
#[derive(Debug, Clone)]
pub struct Recorded {
    pub method: Method,
    pub path: String,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl Recorded {
    /// The token the request's `Authorization` carries, bearer or basic.
    pub fn token(&self) -> Option<String> {
        let value = self.headers.get("authorization")?.to_str().ok()?;
        if let Some(token) = value.strip_prefix("Bearer ") {
            return Some(token.to_string());
        }
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(value.strip_prefix("Basic ")?)
            .ok()?;
        let decoded = String::from_utf8(decoded).ok()?;
        Some(decoded.split_once(':')?.1.to_string())
    }
}

/// An account or a namespace on a mock forge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    /// `User` or `Organization`, as GitHub's `__typename` says.
    pub kind: &'static str,
    pub id: u64,
    /// GitHub's node id.
    pub node_id: String,
}

impl Owner {
    pub fn user(id: u64, node_id: &str) -> Owner {
        Owner {
            kind: "User",
            id,
            node_id: node_id.into(),
        }
    }

    pub fn organization(id: u64, node_id: &str) -> Owner {
        Owner {
            kind: "Organization",
            id,
            node_id: node_id.into(),
        }
    }
}

/// What a mock forge shares with its test.
pub struct Mock {
    /// Where its bare repositories live: `<root>/<owner>/<name>.git`.
    pub root: PathBuf,
    /// The test's event log, which the API and the destination's hooks append to in turn.
    pub events: PathBuf,
    pub requests: Mutex<Vec<Recorded>>,
    /// Each token the forge takes, and the login of the account it is.
    pub tokens: Mutex<BTreeMap<String, String>>,
    /// GitHub: the account each installation of a GitHub App is on, by the installation's id.
    pub installations: Mutex<BTreeMap<u64, String>>,
    /// GitHub: headers it adds to every answer of its API, as it does for the token asked with.
    pub token_headers: Mutex<Vec<(&'static str, String)>>,
    /// Every namespace, users and organizations, by login.
    pub owners: Mutex<BTreeMap<String, Owner>>,
    /// GitHub: the repositories each login's `repositories` lists by default, those it owns
    /// and those it collaborates on, as GraphQL nodes.
    pub repositories: Mutex<BTreeMap<String, Vec<serde_json::Value>>>,
    /// GitHub: logins the probe resolves and the sweep no longer does, as when a namespace
    /// goes between the two.
    pub gone_by_the_sweep: Mutex<std::collections::BTreeSet<String>>,
    /// Forgejo answers the next repository create with a proxy's HTML page, creating
    /// nothing.
    pub html_once: std::sync::atomic::AtomicBool,
    /// Forgejo serves the next repository create, and a proxy that gave up answers it `504`.
    pub lost_once: std::sync::atomic::AtomicBool,
    /// Each repository's issues, by `owner/name`, as the forge's REST API serves them:
    /// GitHub's with its pull requests among them, which the sweep's count leaves out.
    pub issues: Mutex<BTreeMap<String, Vec<serde_json::Value>>>,
    /// Forgejo: each comment, with its repository's `owner/name` and its issue's number.
    pub comments: Mutex<Vec<(String, String, serde_json::Value)>>,
    /// GitHub: the place of each issue transferred, as `owner/name/issues/number`, by its old
    /// one.
    pub transferred: Mutex<BTreeMap<String, String>>,
    /// GitHub: the server's time, as its `Date` header gives it on every answer, which a
    /// cursor keeps in place of the local clock (GH-41).
    pub date: Mutex<String>,
    /// Each repository's labels and milestones, by `owner/name`, as the forge's REST API
    /// serves them.
    pub labels: Mutex<BTreeMap<String, Vec<serde_json::Value>>>,
    pub milestones: Mutex<BTreeMap<String, Vec<serde_json::Value>>>,
    /// Each repository's releases, by `owner/name`, as the forge's REST API serves them.
    pub releases: Mutex<BTreeMap<String, Vec<serde_json::Value>>>,
    /// Forgejo: the bytes of each release asset and attachment uploaded, by its id.
    pub files: Files,
    /// GitHub: the storage its assets' bytes are on, and its URL.
    pub storage: (String, Arc<Storage>),
    /// Forgejo: each repository created, as `owner/name`, its id 17 for the first and one
    /// more for each after it.
    pub created: Mutex<Vec<String>>,
}

impl Mock {
    pub fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }

    pub fn clear(&self) {
        self.requests.lock().unwrap().clear();
    }

    fn event(&self, line: &str) {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.events)
            .unwrap();
        writeln!(file, "{line}").unwrap();
    }

    /// The account the request's token is, if the forge takes the token.
    fn account(&self, recorded: &Recorded) -> Option<(String, Owner)> {
        let login = self.tokens.lock().unwrap().get(&recorded.token()?)?.clone();
        let owner = self.owners.lock().unwrap().get(&login)?.clone();
        Some((login, owner))
    }

    fn owner(&self, login: &str) -> Option<Owner> {
        self.owners.lock().unwrap().get(login).cloned()
    }

    async fn new(root: PathBuf, events: PathBuf) -> Mock {
        Mock {
            root,
            events,
            requests: Mutex::default(),
            tokens: Mutex::default(),
            installations: Mutex::default(),
            token_headers: Mutex::default(),
            owners: Mutex::default(),
            repositories: Mutex::default(),
            gone_by_the_sweep: Mutex::default(),
            html_once: Default::default(),
            lost_once: Default::default(),
            issues: Mutex::default(),
            comments: Mutex::default(),
            transferred: Mutex::default(),
            date: Mutex::new("Wed, 02 Dec 2026 13:00:00 GMT".into()),
            labels: Mutex::default(),
            milestones: Mutex::default(),
            releases: Mutex::default(),
            files: Files::default(),
            storage: releases::storage().await,
            created: Mutex::default(),
        }
    }

    /// Forgejo: whether it holds the repository created as `full_name`.
    pub fn holds(&self, full_name: &str) -> bool {
        self.created_id(full_name).is_some()
    }

    /// Forgejo: the id of the repository created as `full_name`.
    fn created_id(&self, full_name: &str) -> Option<usize> {
        let created = self.created.lock().unwrap();
        created
            .iter()
            .position(|created| created == full_name)
            .map(|index| 17 + index)
    }
}

/// Forgejo's answer for the repository with `id`, at `owner/name`.
fn forgejo_repository(id: usize, owner: &str, name: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "name": name,
        "full_name": format!("{owner}/{name}"),
        "owner": { "id": 3, "login": owner },
        "private": true,
        "internal": false,
        "archived": false,
        "object_format_name": "sha1",
        "default_branch": "main",
        "description": "",
        "topics": [],
        "has_issues": true,
        "has_pull_requests": true,
        "has_wiki": true,
        "has_projects": true,
        "has_releases": true,
        "has_packages": true,
        "has_actions": true,
    })
}

/// Serves `app` on a local port and returns its base URL.
async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

async fn record(mock: &Mock, request: Request) -> Recorded {
    record_in(&mock.requests, request).await
}

async fn record_in(requests: &Mutex<Vec<Recorded>>, request: Request) -> Recorded {
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let recorded = Recorded {
        method: parts.method,
        path: parts
            .uri
            .path_and_query()
            .map(|p| p.to_string())
            .unwrap_or_default(),
        headers: parts.headers,
        body,
    };
    requests.lock().unwrap().push(recorded.clone());
    recorded
}

fn status(code: StatusCode) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = code;
    if code == StatusCode::UNAUTHORIZED {
        response
            .headers_mut()
            .insert("www-authenticate", "Basic realm=\"mock\"".parse().unwrap());
    }
    response
}

fn json(code: StatusCode, value: serde_json::Value) -> Response {
    let mut response = Response::new(Body::from(value.to_string()));
    *response.status_mut() = code;
    response
        .headers_mut()
        .insert("content-type", "application/json".parse().unwrap());
    response
}

/// A GitHub: `POST /api/graphql` answers the probe and the sweep, `/api/v3/repos/…/issues`
/// a repository's issues, and every other path is Git.
pub async fn github(root: PathBuf, events: PathBuf) -> (String, Arc<Mock>) {
    let mock = Arc::new(Mock::new(root, events).await);
    let app = Router::new()
        .fallback(github_handler)
        .with_state(mock.clone());
    (serve(app).await, mock)
}

async fn github_handler(State(mock): State<Arc<Mock>>, request: Request) -> Response {
    let date = mock.date.lock().unwrap().clone();
    let of_the_token = mock.token_headers.lock().unwrap().clone();
    let mut response = github_answer(mock, request).await;
    response
        .headers_mut()
        .insert(axum::http::header::DATE, date.parse().unwrap());
    for (name, value) in of_the_token {
        response.headers_mut().insert(name, value.parse().unwrap());
    }
    response
}

async fn github_answer(mock: Arc<Mock>, request: Request) -> Response {
    // GitHub's storage takes no token, and isn't its API.
    let path = request.uri().path();
    if ["/private-user-images/", "/user-attachments/"]
        .iter()
        .any(|root| path.starts_with(root))
    {
        return mock.storage.1.attachment(request).await;
    }
    let recorded = record(&mock, request).await;
    if let Some(minted) = installation_token(&mock, &recorded) {
        return minted;
    }
    let Some((viewer, account)) = mock.account(&recorded) else {
        return status(StatusCode::UNAUTHORIZED);
    };
    if recorded.path == "/api/graphql" && recorded.method == Method::POST {
        let body: serde_json::Value = serde_json::from_slice(&recorded.body).unwrap();
        let query = body["query"].as_str().unwrap();
        if query.starts_with("query Collections") {
            return json(
                StatusCode::OK,
                github_collections(&mock, &body["variables"]["ids"]),
            );
        }
        if query.starts_with("query Relations") {
            return json(
                StatusCode::OK,
                github_relations(&mock, &body["variables"]["ids"]),
            );
        }
        if query.starts_with("query Actors") {
            return json(
                StatusCode::OK,
                actors::answer(&mock, &body["variables"]["ids"]),
            );
        }
        if query.starts_with("query IssueKeys") {
            return json(StatusCode::OK, github_keys(&mock, &body["variables"]));
        }
        let login = body["variables"]["login"].as_str().unwrap();
        let answer = if query.starts_with("query Probe") {
            github_probe(&mock, &viewer, &account, login)
        } else {
            github_sweep(&mock, query, login)
        };
        return json(StatusCode::OK, answer);
    }
    if let Some(rest) = recorded.path.strip_prefix("/api/v3/") {
        let answered = recorded.headers.get("accept");
        let full = answered.is_some_and(|kind| kind == "application/vnd.github.full+json");
        let old = rest.strip_prefix("repos/").unwrap_or_default();
        if let Some(place) = mock.transferred.lock().unwrap().get(old) {
            let host = recorded.headers["host"].to_str().unwrap();
            let mut response = status(StatusCode::MOVED_PERMANENTLY);
            let location = format!("http://{host}/api/v3/repos/{place}");
            response
                .headers_mut()
                .insert("location", location.parse().unwrap());
            return response;
        }
        if rest == "installation/repositories?per_page=1" {
            return json(
                StatusCode::OK,
                github_installation(&mock, &viewer, &account),
            );
        }
        return github_rest(&mock, &recorded.method, rest, full);
    }
    git_http_backend(&mock.root, &recorded).await
}

/// An installation's token for an App's JWT, good for the account the installation is on:
/// none for a request that isn't for one.
fn installation_token(mock: &Mock, recorded: &Recorded) -> Option<Response> {
    let installation = recorded
        .path
        .strip_prefix("/api/v3/app/installations/")?
        .strip_suffix("/access_tokens")?;
    let on = installation.parse().ok();
    let on = on.and_then(|id: u64| mock.installations.lock().unwrap().get(&id).cloned());
    let is_a_jwt = recorded
        .token()
        .is_some_and(|token| token.split('.').count() == 3);
    let Some(login) = on.filter(|_| is_a_jwt && recorded.method == Method::POST) else {
        return Some(status(StatusCode::NOT_FOUND));
    };
    let mut tokens = mock.tokens.lock().unwrap();
    let token = format!("{INSTALLATION_TOKEN}-{}", tokens.len());
    tokens.insert(token.clone(), login);
    let expires_at = jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1);
    Some(json(
        StatusCode::CREATED,
        serde_json::json!({ "token": token, "expires_at": format!("{expires_at:.0}") }),
    ))
}

/// A repository's issues, every state, updated at or after `since`, oldest update first,
/// on one page; a repository; one issue by its number, with `closed_by`, and with the
/// `body_html` a test leaves in it where `full` asks for it; its comments, which a test leaves
/// in its `listed_comments`, and one of them by its id; an owner; and the rate limit, which
/// `cursor_now` asks for the server's time.
fn github_rest(mock: &Mock, method: &Method, rest: &str, full: bool) -> Response {
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let segments: Vec<&str> = path.split('/').collect();
    let issues = mock.issues.lock().unwrap();
    match (method, segments.as_slice()) {
        (&Method::GET, ["rate_limit"]) => json(
            StatusCode::OK,
            serde_json::json!({ "resources": {}, "rate": {} }),
        ),
        // What tells a repository deleted from one the credential lost.
        (&Method::GET, ["users", login]) if mock.owners.lock().unwrap().contains_key(*login) => {
            json(StatusCode::OK, serde_json::json!({ "login": login }))
        }
        (&Method::GET, ["repos", owner, name, "issues"]) => {
            let since = query
                .split('&')
                .find_map(|pair| pair.strip_prefix("since="))
                .map(|since| since.replace("%3A", ":"));
            let mut listed: Vec<_> = issues
                .get(&format!("{owner}/{name}"))
                .into_iter()
                .flatten()
                .filter(|issue| {
                    since
                        .as_deref()
                        .is_none_or(|since| issue["updated_at"].as_str().unwrap() >= since)
                })
                .cloned()
                .collect();
            listed.sort_by_key(|issue| issue["updated_at"].as_str().unwrap().to_string());
            for issue in &mut listed {
                issue["node_id"] = node_id(issue).into();
                issue.as_object_mut().unwrap().remove("body_html");
            }
            json(StatusCode::OK, serde_json::Value::Array(listed))
        }
        (&Method::GET, ["repos", owner, name]) => {
            let repositories = mock.repositories.lock().unwrap();
            let mut nodes = repositories.values().flatten();
            let node = nodes.find(|node| node["owner"]["login"] == *owner && node["name"] == *name);
            node.map_or(status(StatusCode::NOT_FOUND), |node| {
                let repository = serde_json::json!({
                    "id": node["databaseId"],
                    "name": name,
                    "owner": { "login": owner },
                    "has_issues": node["hasIssuesEnabled"],
                });
                json(StatusCode::OK, repository)
            })
        }
        // The relation probe: a repository whose issues had no event.
        (&Method::GET, ["repos", _, _, "issues", "events"]) => {
            json(StatusCode::OK, serde_json::json!([]))
        }
        (&Method::GET, ["repos", owner, name, kind @ ("labels" | "milestones")]) => {
            let collection = if *kind == "labels" {
                &mock.labels
            } else {
                &mock.milestones
            };
            let listed = collection
                .lock()
                .unwrap()
                .get(&format!("{owner}/{name}"))
                .cloned()
                .unwrap_or_default();
            json(StatusCode::OK, serde_json::Value::Array(listed))
        }
        (method, ["repos", owner, name, "releases", rest @ ..]) => {
            let releases = mock.releases.lock().unwrap();
            let listed = releases.get(&format!("{owner}/{name}"));
            let listed = listed.map_or(&[][..], Vec::as_slice);
            releases::github(listed, method, rest, &mock.storage.0)
        }
        (&Method::GET, ["repos", owner, name, "issues", "comments", id]) => issues
            .get(&format!("{owner}/{name}"))
            .into_iter()
            .flatten()
            .filter_map(|issue| issue["listed_comments"].as_array())
            .flatten()
            .find(|comment| identified(comment, id))
            .map_or(status(StatusCode::NOT_FOUND), |comment| {
                json(StatusCode::OK, comment.clone())
            }),
        (&Method::GET, ["repos", owner, name, "issues", number]) => issues
            .get(&format!("{owner}/{name}"))
            .into_iter()
            .flatten()
            .find(|issue| numbered(issue, number))
            .map_or(status(StatusCode::NOT_FOUND), |issue| {
                let mut issue = issue.clone();
                issue["closed_by"] = serde_json::Value::Null;
                issue["node_id"] = node_id(&issue).into();
                if !full {
                    issue.as_object_mut().unwrap().remove("body_html");
                }
                json(StatusCode::OK, issue)
            }),
        (&Method::GET, ["repos", owner, name, "issues", number, "comments"]) => issues
            .get(&format!("{owner}/{name}"))
            .into_iter()
            .flatten()
            .find(|issue| numbered(issue, number))
            .map_or(status(StatusCode::NOT_FOUND), |issue| {
                json(StatusCode::OK, issue["listed_comments"].clone())
            }),
        _ => status(StatusCode::NOT_FOUND),
    }
}

/// `repository(owner:, name:)` with the ids of its issues, on one page.
fn github_keys(mock: &Mock, variables: &serde_json::Value) -> serde_json::Value {
    let (owner, name) = (&variables["owner"], &variables["name"]);
    let repositories = mock.repositories.lock().unwrap();
    let mut nodes = repositories.values().flatten();
    let node = nodes.find(|node| node["owner"]["login"] == *owner && node["name"] == *name);
    let full_name = format!("{}/{}", owner.as_str().unwrap(), name.as_str().unwrap());
    let issues = mock.issues.lock().unwrap();
    let listed: Vec<_> = issues
        .get(&full_name)
        .into_iter()
        .flatten()
        .filter(|issue| issue.get("pull_request").is_none())
        .map(|issue| serde_json::json!({ "fullDatabaseId": issue["id"].to_string() }))
        .collect();
    serde_json::json!({ "data": { "repository": {
        "databaseId": node.unwrap()["databaseId"],
        "issues": {
            "pageInfo": { "hasNextPage": false, "endCursor": null },
            "nodes": listed,
        },
    } } })
}

/// An issue's node id: its id's own.
fn node_id(issue: &serde_json::Value) -> String {
    format!("I_{}", issue["id"])
}

/// `nodes(ids:)` over issues: each one's relations, which a test leaves in its
/// `listed_relations` by GitHub's field names, `parent` and `duplicateOf` naming an issue and
/// `blockedBy` and `relatesTo` several, each by its id.
fn github_relations(mock: &Mock, ids: &serde_json::Value) -> serde_json::Value {
    let issues = mock.issues.lock().unwrap();
    let repositories = mock.repositories.lock().unwrap();
    let find = |wanted: &dyn Fn(&serde_json::Value) -> bool| {
        issues.iter().find_map(|(full_name, issues)| {
            let issue = issues.iter().find(|issue| wanted(issue))?;
            Some((full_name.clone(), issue.clone()))
        })
    };
    let end = |id: &serde_json::Value| {
        let (full_name, issue) = find(&|issue| issue["id"] == *id)?;
        let (owner, name) = full_name.split_once('/').unwrap();
        let repository = repositories
            .values()
            .flatten()
            .find(|node| node["owner"]["login"] == owner && node["name"] == name)?;
        Some(serde_json::json!({
            "fullDatabaseId": id.to_string(),
            "number": issue["number"],
            "repository": {
                "databaseId": repository["databaseId"],
                "name": name,
                "owner": { "login": owner },
            },
        }))
    };
    let nodes: Vec<_> = ids
        .as_array()
        .unwrap()
        .iter()
        .map(|id| {
            let (_, issue) = find(&|issue| node_id(issue) == *id)?;
            let related = &issue["listed_relations"];
            let several = |field: &str| {
                let ends: Vec<_> = related[field].as_array().into_iter().flatten().collect();
                serde_json::json!({
                    "pageInfo": { "hasNextPage": false, "endCursor": null },
                    "nodes": ends.into_iter().map(end).collect::<Vec<_>>(),
                })
            };
            Some(serde_json::json!({
                "fullDatabaseId": issue["id"].to_string(),
                "parent": end(&related["parent"]),
                "duplicateOf": end(&related["duplicateOf"]),
                "blockedBy": several("blockedBy"),
                "relatesTo": several("relatesTo"),
            }))
        })
        .collect();
    serde_json::json!({ "data": { "nodes": nodes } })
}

/// `viewer` and `repositoryOwner(login:)`, which answers `null` for an unknown login.
fn github_probe(mock: &Mock, viewer: &str, account: &Owner, login: &str) -> serde_json::Value {
    let owner = mock.owner(login).map(|owner| {
        serde_json::json!({
            "__typename": owner.kind,
            "login": login,
            "databaseId": owner.id,
            "id": owner.node_id,
        })
    });
    serde_json::json!({
        "data": {
            "viewer": { "databaseId": account.id, "login": viewer },
            "repositoryOwner": owner,
        }
    })
}

/// The repositories an installation on `login`'s account reaches: those the account owns.
fn github_installation(mock: &Mock, login: &str, account: &Owner) -> serde_json::Value {
    let repositories = mock.repositories.lock().unwrap();
    let owned: Vec<_> = repositories
        .values()
        .flatten()
        .filter(|node| node["owner"]["login"] == login)
        .map(|node| {
            serde_json::json!({
                "id": node["databaseId"],
                "name": node["name"],
                "owner": { "login": login, "id": account.id },
            })
        })
        .collect();
    serde_json::json!({ "total_count": owned.len(), "repositories": owned })
}

/// `organization(login:)` or `user(login:)`, aliased `namespace`. Like GitHub, a namespace's
/// `repositories` lists those it collaborates on too, unless asked for
/// `ownerAffiliations: [OWNER]`.
fn github_sweep(mock: &Mock, query: &str, login: &str) -> serde_json::Value {
    let kind = if query.contains("namespace: user(login: $login)") {
        "User"
    } else if query.contains("namespace: organization(login: $login)") {
        "Organization"
    } else {
        panic!("a sweep over neither a user nor an organization: {query}");
    };
    let gone = mock.gone_by_the_sweep.lock().unwrap().contains(login);
    let Some(owner) = mock
        .owner(login)
        .filter(|owner| owner.kind == kind && !gone)
    else {
        return serde_json::json!({
            "data": { "namespace": null },
            "errors": [{
                "type": "NOT_FOUND",
                "path": ["namespace"],
                "message": format!("Could not resolve to a {kind} with the login of '{login}'."),
            }],
        });
    };
    let owned_only = query.contains("ownerAffiliations: [OWNER]");
    let issues = mock.issues.lock().unwrap();
    let nodes: Vec<_> = mock
        .repositories
        .lock()
        .unwrap()
        .get(login)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|node| !owned_only || node["owner"]["login"] == login)
        .map(|mut node| {
            // GitHub's issue count and newest update leave pull requests out.
            let full_name = format!(
                "{}/{}",
                node["owner"]["login"].as_str().unwrap(),
                node["name"].as_str().unwrap()
            );
            if let Some(issues) = issues.get(&full_name) {
                let issues: Vec<_> = issues
                    .iter()
                    .filter(|issue| issue.get("pull_request").is_none())
                    .collect();
                let newest = issues
                    .iter()
                    .map(|issue| issue["updated_at"].as_str().unwrap())
                    .max();
                node["issues"] = serde_json::json!({
                    "totalCount": issues.len(),
                    "nodes": newest.map(|newest| vec![serde_json::json!({ "updatedAt": newest })]).unwrap_or_default(),
                });
            }
            // Labels stamped by their newest creation, milestones by their newest update.
            for (field, collection, stamp, key) in [
                ("labels", &mock.labels, "created_at", "createdAt"),
                ("milestones", &mock.milestones, "updated_at", "updatedAt"),
            ] {
                if let Some(items) = collection.lock().unwrap().get(&full_name) {
                    let newest = items.iter().map(|item| item[stamp].as_str().unwrap()).max();
                    node[field] = serde_json::json!({
                        "totalCount": items.len(),
                        "nodes": newest.map(|newest| vec![serde_json::json!({ key: newest })]).unwrap_or_default(),
                    });
                }
            }
            node
        })
        .collect();
    serde_json::json!({
        "data": {
            "namespace": {
                "databaseId": owner.id,
                "id": owner.node_id,
                "repositories": {
                    "pageInfo": { "hasNextPage": false, "endCursor": "Y3Vyc29yOjE=" },
                    "nodes": nodes,
                },
            },
        },
    })
}

/// The collection listing: for each repository node id, its first 100 labels' `updatedAt`
/// in creation order, and its releases'.
fn github_collections(mock: &Mock, ids: &serde_json::Value) -> serde_json::Value {
    let repositories = mock.repositories.lock().unwrap();
    let labels = mock.labels.lock().unwrap();
    let releases = mock.releases.lock().unwrap();
    let nodes: Vec<_> = ids
        .as_array()
        .unwrap()
        .iter()
        .map(|id| {
            let node = repositories
                .values()
                .flatten()
                .find(|node| node["id"] == *id)?;
            let full_name = format!(
                "{}/{}",
                node["owner"]["login"].as_str().unwrap(),
                node["name"].as_str().unwrap()
            );
            let mut listed = labels.get(&full_name).cloned().unwrap_or_default();
            listed.sort_by_key(|label| label["created_at"].as_str().unwrap().to_string());
            let edited: Vec<_> = listed
                .iter()
                .take(100)
                .map(|label| serde_json::json!({ "updatedAt": label["updated_at"] }))
                .collect();
            let releases = releases.get(&full_name).cloned().unwrap_or_default();
            let released: Vec<_> = releases
                .iter()
                .map(|release| serde_json::json!({ "updatedAt": release["updated_at"] }))
                .collect();
            Some(serde_json::json!({
                "databaseId": node["databaseId"],
                "labels": {
                    "pageInfo": { "hasNextPage": listed.len() > 100, "endCursor": null },
                    "nodes": edited,
                },
                "releases": {
                    "totalCount": released.len(),
                    "pageInfo": { "hasNextPage": false, "endCursor": null },
                    "nodes": released,
                },
            }))
        })
        .collect();
    serde_json::json!({ "data": { "nodes": nodes } })
}

/// A Forgejo: the account, namespace, repository create and edit endpoints, issue create,
/// read and edit, and Git for every other path. A created repository gets an `update` hook that logs each ref it
/// accepts and refuses `refs/heads/blocked`.
pub async fn forgejo(root: PathBuf, events: PathBuf) -> (String, Arc<Mock>) {
    let mock = Arc::new(Mock::new(root, events).await);
    let app = Router::new()
        .fallback(forgejo_handler)
        .with_state(mock.clone());
    (serve(app).await, mock)
}

async fn forgejo_handler(State(mock): State<Arc<Mock>>, request: Request) -> Response {
    let recorded = record(&mock, request).await;
    let Some((account, owner)) = mock.account(&recorded) else {
        return status(StatusCode::UNAUTHORIZED);
    };
    let path = recorded.path.split('?').next().unwrap_or_default();
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (&recorded.method, segments.as_slice()) {
        (&Method::GET, ["api", "v1", "user"]) => json(
            StatusCode::OK,
            serde_json::json!({ "id": owner.id, "login": account, "is_admin": account == "root" }),
        ),
        // An instance with its LFS server on and Forgejo's default attachment limits.
        (&Method::GET, ["api", "v1", "settings", "repository"]) => json(
            StatusCode::OK,
            serde_json::json!({ "lfs_disabled": false, "mirrors_disabled": false }),
        ),
        (&Method::GET, ["api", "v1", "settings", "attachment"]) => json(
            StatusCode::OK,
            serde_json::json!({
                "enabled": true,
                "allowed_types": ".zip,.gz,image/*",
                "max_size": 2048,
                "max_files": 5
            }),
        ),
        (&Method::GET, ["api", "v1", "orgs", org]) => match mock.owner(org) {
            Some(found) if found.kind == "Organization" => json(
                StatusCode::OK,
                serde_json::json!({ "id": found.id, "name": org, "username": org }),
            ),
            _ => status(StatusCode::NOT_FOUND),
        },
        // Strait's account is an Owner of every organization here.
        (&Method::GET, ["api", "v1", "users", _, "orgs", org, "permissions"]) => {
            match mock.owner(org) {
                Some(found) if found.kind == "Organization" => json(
                    StatusCode::OK,
                    serde_json::json!({ "is_owner": true, "can_create_repository": true }),
                ),
                _ => status(StatusCode::NOT_FOUND),
            }
        }
        // An organization is a user here too, as on Forgejo.
        (&Method::GET, ["api", "v1", "users", login]) => match mock.owner(login) {
            Some(found) => json(
                StatusCode::OK,
                serde_json::json!({ "id": found.id, "login": login }),
            ),
            None => status(StatusCode::NOT_FOUND),
        },
        (&Method::POST, ["api", "v1", "orgs", _, "repos"])
            if mock
                .html_once
                .swap(false, std::sync::atomic::Ordering::SeqCst) =>
        {
            let mut response = Response::new(Body::from(
                "<html><body>forge words: a proxy page</body></html>",
            ));
            response
                .headers_mut()
                .insert("content-type", "text/html".parse().unwrap());
            response
        }
        (&Method::POST, ["api", "v1", "orgs", org, "repos"]) => {
            let created = forgejo_create(&mock, org, &recorded.body);
            match mock
                .lost_once
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                true => status(StatusCode::GATEWAY_TIMEOUT),
                false => created,
            }
        }
        // Each made a moment ago, on one page.
        (&Method::GET, ["api", "v1", "orgs", org, "repos"]) => {
            let created = mock.created.lock().unwrap();
            let listed = created.iter().enumerate().filter_map(|(index, full_name)| {
                let (owner, name) = full_name.split_once('/')?;
                let mut repository = forgejo_repository(17 + index, owner, name);
                repository["created_at"] = jiff::Timestamp::now().to_string().into();
                (owner == *org).then_some(repository)
            });
            json(StatusCode::OK, listed.collect())
        }
        // Who created it: Strait's account, as everything here.
        (
            &Method::GET,
            [
                "api",
                "v1",
                "repos",
                repo_owner,
                name,
                "activities",
                "feeds",
            ],
        ) => match mock.created_id(&format!("{repo_owner}/{name}")) {
            Some(id) => json(
                StatusCode::OK,
                serde_json::json!([{
                    "id": id,
                    "op_type": "create_repo",
                    "act_user_id": owner.id,
                    "created": jiff::Timestamp::now().to_string(),
                }]),
            ),
            None => status(StatusCode::NOT_FOUND),
        },
        (&Method::POST, ["api", "v1", "user", "repos"]) => {
            forgejo_create(&mock, &account, &recorded.body)
        }
        (&Method::GET, ["api", "v1", "repositories", id]) => {
            let created = mock.created.lock().unwrap();
            let full_name = id
                .parse::<usize>()
                .ok()
                .and_then(|id| created.get(id.checked_sub(17)?));
            match full_name.and_then(|full_name| full_name.split_once('/')) {
                Some((owner, name)) => json(
                    StatusCode::OK,
                    forgejo_repository(id.parse().unwrap(), owner, name),
                ),
                None => status(StatusCode::NOT_FOUND),
            }
        }
        (&Method::GET, ["api", "v1", "repos", owner, name]) => {
            match mock.created_id(&format!("{owner}/{name}")) {
                Some(id) => json(StatusCode::OK, forgejo_repository(id, owner, name)),
                None => status(StatusCode::NOT_FOUND),
            }
        }
        (&Method::PATCH, ["api", "v1", "repos", owner, name]) => {
            let Some(id) = mock.created_id(&format!("{owner}/{name}")) else {
                return status(StatusCode::NOT_FOUND);
            };
            mock.event(&format!("api edit {owner}/{name}"));
            // Forgejo answers some PATCHes with 201: any 2xx is success.
            json(StatusCode::CREATED, forgejo_repository(id, owner, name))
        }
        (&Method::DELETE, ["api", "v1", "repos", owner, name]) => {
            // Its place stays, so that no other repository takes its id.
            let full_name = format!("{owner}/{name}");
            let mut created = mock.created.lock().unwrap();
            for created in created.iter_mut().filter(|created| **created == full_name) {
                created.clear();
            }
            status(StatusCode::NO_CONTENT)
        }
        (&Method::PUT, ["api", "v1", "repos", owner, name, "topics"]) => {
            mock.event(&format!("api topics {owner}/{name}"));
            status(StatusCode::NO_CONTENT)
        }
        (&Method::GET, ["api", "v1", "repos", owner, name, "issues"]) => {
            forgejo_issues(&mock, &format!("{owner}/{name}"), &recorded.path)
        }
        (&Method::POST, ["api", "v1", "repos", owner, name, "issues"]) => {
            forgejo_create_issue(&mock, &format!("{owner}/{name}"), &recorded.body)
        }
        (&Method::GET, ["api", "v1", "repos", owner, name, "issues", number]) => mock
            .issues
            .lock()
            .unwrap()
            .get(&format!("{owner}/{name}"))
            .into_iter()
            .flatten()
            .find(|issue| numbered(issue, number))
            .map_or(status(StatusCode::NOT_FOUND), |issue| {
                json(StatusCode::OK, issue.clone())
            }),
        (_, ["api", "v1", "repos", owner, name, "issues", "comments", id]) => {
            forgejo_comment(&mock, &recorded, &format!("{owner}/{name}"), id)
        }
        (
            &Method::POST,
            [
                "api",
                "v1",
                "repos",
                owner,
                name,
                "issues",
                number,
                "comments",
            ],
        ) => forgejo_create_comment(&mock, &format!("{owner}/{name}"), number, &recorded.body),
        (
            &Method::POST,
            ["api", "v1", "repos", _, _, "issues", _, "assets"]
            | [
                "api",
                "v1",
                "repos",
                _,
                _,
                "issues",
                "comments",
                _,
                "assets",
            ],
        ) => releases::forgejo_attachment(&mock.files, &recorded),
        (
            &Method::DELETE,
            ["api", "v1", "repos", _, _, "issues", _, "assets", id]
            | [
                "api",
                "v1",
                "repos",
                _,
                _,
                "issues",
                "comments",
                _,
                "assets",
                id,
            ],
        ) => match mock.files.take(id.parse().unwrap()) {
            true => status(StatusCode::NO_CONTENT),
            false => status(StatusCode::NOT_FOUND),
        },
        (&Method::PATCH, ["api", "v1", "repos", owner, name, "issues", number]) => {
            forgejo_edit_issue(&mock, &format!("{owner}/{name}"), number, &recorded.body)
        }
        (
            method @ (&Method::PUT | &Method::DELETE),
            ["api", "v1", "repos", owner, name, "issues", number, "lock"],
        ) => forgejo_lock_issue(
            &mock,
            &format!("{owner}/{name}"),
            number,
            (method == Method::PUT).then_some(&recorded.body[..]),
        ),
        (
            &Method::PUT,
            [
                "api",
                "v1",
                "repos",
                owner,
                name,
                "issues",
                number,
                "labels",
            ],
        ) => forgejo_replace_labels(&mock, &format!("{owner}/{name}"), number, &recorded.body),
        (
            method,
            [
                "api",
                "v1",
                "repos",
                owner,
                name,
                kind @ ("labels" | "milestones"),
                rest @ ..,
            ],
        ) => forgejo_collection(
            &mock,
            method,
            &format!("{owner}/{name}"),
            kind,
            rest.first().copied(),
            &recorded.body,
        ),
        (_, ["api", "v1", "repos", owner, name, "releases", rest @ ..]) => {
            let repository = mock.root.join(owner).join(format!("{name}.git"));
            let mut releases = mock.releases.lock().unwrap();
            let releases = releases.entry(format!("{owner}/{name}")).or_default();
            releases::forgejo(&repository, releases, &mock.files, &recorded, rest)
        }
        (_, ["api", ..]) => status(StatusCode::NOT_FOUND),
        _ => git_http_backend(&mock.root, &recorded).await,
    }
}

/// Creates a repository of `owner`, with the hooks of [`forgejo`].
fn forgejo_create(mock: &Mock, owner: &str, body: &[u8]) -> Response {
    let option: serde_json::Value = serde_json::from_slice(body).unwrap();
    let name = option["name"].as_str().unwrap().to_string();
    let repository = mock.root.join(owner).join(format!("{name}.git"));
    if repository.exists() {
        return json(
            StatusCode::CONFLICT,
            serde_json::json!({ "message": "taken" }),
        );
    }
    mock.event(&format!("api create {owner}/{name}"));
    let id = {
        let mut created = mock.created.lock().unwrap();
        created.push(format!("{owner}/{name}"));
        16 + created.len()
    };
    let format = option["object_format_name"].as_str().unwrap_or("sha1");
    sh(
        &mock.root,
        &format!(
            "git init -q --bare --object-format={format} {owner}/{name}.git
             cat > {owner}/{name}.git/hooks/pre-receive <<'HOOK'
#!/bin/sh
# Like Forgejo's branch protection: one hook sees the whole push, and one protected
# ref refuses all of it.
echo push >> {pushes}
while read old new ref; do
  [ \"$ref\" = refs/heads/blocked ] && refused=1
done
[ -z \"$refused\" ]
HOOK
             cat > {owner}/{name}.git/hooks/update <<'HOOK'
#!/bin/sh
echo \"ref $1 $3\" >> {events}
HOOK
             chmod +x {owner}/{name}.git/hooks/pre-receive {owner}/{name}.git/hooks/update",
            events = mock.events.display(),
            pushes = mock.events.with_extension("pushes").display(),
        ),
    );
    json(
        StatusCode::CREATED,
        serde_json::json!({
            "id": id,
            "name": name,
            "full_name": format!("{owner}/{name}"),
            "owner": { "id": 3, "login": owner },
            "private": option["private"],
            "empty": true,
            "object_format_name": format,
            // Forgejo's create response can't be trusted for dates.
            "created_at": "1970-01-01T00:00:00Z",
        }),
    )
}

const NOW: &str = "2026-12-13T10:00:00Z";

/// Creates an issue, the next number in its repository.
fn forgejo_create_issue(mock: &Mock, repository: &str, body: &[u8]) -> Response {
    let option: serde_json::Value = serde_json::from_slice(body).unwrap();
    let mut issues = mock.issues.lock().unwrap();
    // An issue's id is the instance's, and its number its repository's.
    let held: usize = issues.values().map(Vec::len).sum();
    let issues = issues.entry(repository.to_string()).or_default();
    let number = issues.len() as u64 + 1;
    let closed = option["closed"].as_bool().unwrap_or(false);
    let mut issue = serde_json::json!({
        "id": 501 + held,
        "number": number,
        "title": option["title"],
        "body": option["body"],
        "state": if closed { "closed" } else { "open" },
        "is_locked": false,
        "created_at": NOW,
        "updated_at": NOW,
    });
    set_labels(&mut issue, &option["labels"]);
    set_milestone(&mut issue, &option["milestone"]);
    issues.push(issue.clone());
    let mut answered = issue;
    // Forgejo's create response can't be trusted for dates.
    answered["created_at"] = "1970-01-01T00:00:00Z".into();
    json(StatusCode::CREATED, answered)
}

/// A repository's issues, every state, that carry one of the labels or milestones the query
/// names, a milestone by its title or its id, on one page.
fn forgejo_issues(mock: &Mock, repository: &str, path: &str) -> Response {
    let query = path.split_once('?').map_or("", |(_, query)| query);
    let query: BTreeMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    assert_eq!(query["state"], "all", "{path}");
    let named = |collection: &Mutex<BTreeMap<String, Vec<serde_json::Value>>>, field, by: &str| {
        let names: Vec<&str> = query.get(by).map(|names| names.split(',').collect())?;
        let items = collection.lock().unwrap();
        let held = items.get(repository).into_iter().flatten();
        let held = held.filter(|item: &&serde_json::Value| {
            let id = item["id"].to_string();
            names.contains(&item[field].as_str().unwrap())
                || (by == "milestones" && names.contains(&id.as_str()))
        });
        Some(held.map(|item| item["id"].clone()).collect::<Vec<_>>())
    };
    let labels = named(&mock.labels, "name", "labels");
    let milestones = named(&mock.milestones, "title", "milestones");
    let issues = mock.issues.lock().unwrap();
    let mut listed: Vec<_> = issues
        .get(repository)
        .into_iter()
        .flatten()
        .filter(|issue| {
            let carried = issue["labels"].as_array().into_iter().flatten();
            let mut carried = carried.map(|label| &label["id"]);
            labels
                .as_ref()
                .is_none_or(|asked| carried.any(|id| asked.contains(id)))
                && milestones
                    .as_ref()
                    .is_none_or(|asked| asked.contains(&issue["milestone"]["id"]))
        })
        .cloned()
        .collect();
    if query["page"] != "1" {
        listed.clear();
    }
    json(StatusCode::OK, serde_json::Value::Array(listed))
}

/// Creates a comment on an issue, under the instance's next id.
fn forgejo_create_comment(mock: &Mock, repository: &str, issue: &str, body: &[u8]) -> Response {
    let option: serde_json::Value = serde_json::from_slice(body).unwrap();
    let mut comments = mock.comments.lock().unwrap();
    let last = comments.last().map(|(_, _, last)| &last["id"]);
    let comment = serde_json::json!({
        "id": last.map_or(1_301, |last| last.as_u64().unwrap() + 1),
        "body": option["body"],
        "created_at": NOW,
        "updated_at": NOW,
    });
    comments.push((repository.into(), issue.into(), comment.clone()));
    json(StatusCode::CREATED, comment)
}

/// Reads, edits or deletes a repository's comment by its id.
fn forgejo_comment(mock: &Mock, request: &Recorded, repository: &str, id: &str) -> Response {
    let mut comments = mock.comments.lock().unwrap();
    let held = comments
        .iter()
        .position(|(of, _, comment)| of == repository && comment["id"].as_u64() == id.parse().ok());
    match (&request.method, held) {
        (&Method::GET, Some(held)) => json(StatusCode::OK, comments[held].2.clone()),
        (&Method::PATCH, Some(held)) => {
            let option: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            comments[held].2["body"] = option["body"].clone();
            json(StatusCode::OK, comments[held].2.clone())
        }
        (&Method::DELETE, Some(held)) => {
            comments.remove(held);
            status(StatusCode::NO_CONTENT)
        }
        _ => status(StatusCode::NOT_FOUND),
    }
}

/// Sets the fields an edit option sets: forgejo-api writes `null` for the others.
fn forgejo_edit_issue(mock: &Mock, repository: &str, number: &str, body: &[u8]) -> Response {
    let option: serde_json::Value = serde_json::from_slice(body).unwrap();
    let mut issues = mock.issues.lock().unwrap();
    let Some(issue) = issues
        .get_mut(repository)
        .into_iter()
        .flatten()
        .find(|issue| numbered(issue, number))
    else {
        return status(StatusCode::NOT_FOUND);
    };
    for field in ["title", "body", "state"] {
        if !option[field].is_null() {
            issue[field] = option[field].clone();
        }
    }
    set_milestone(issue, &option["milestone"]);
    json(StatusCode::CREATED, issue.clone())
}

/// An issue's labels, as Forgejo serves them, from the ids an option gives.
fn set_labels(issue: &mut serde_json::Value, ids: &serde_json::Value) {
    let labels: Vec<_> = ids
        .as_array()
        .into_iter()
        .flatten()
        .map(|id| serde_json::json!({ "id": id, "name": format!("label {id}"), "color": "ededed" }))
        .collect();
    issue["labels"] = labels.into();
}

/// An issue's milestone, as Forgejo serves it, from the id an option gives: `0` clears it,
/// and `null` leaves it.
fn set_milestone(issue: &mut serde_json::Value, id: &serde_json::Value) {
    match id.as_u64() {
        Some(0) => issue["milestone"] = serde_json::Value::Null,
        Some(id) => issue["milestone"] = serde_json::json!({ "id": id, "state": "open" }),
        None => {}
    }
}

/// Replaces an issue's labels with those the option names, by id.
fn forgejo_replace_labels(mock: &Mock, repository: &str, number: &str, body: &[u8]) -> Response {
    let option: serde_json::Value = serde_json::from_slice(body).unwrap();
    let mut issues = mock.issues.lock().unwrap();
    let Some(issue) = issues
        .get_mut(repository)
        .into_iter()
        .flatten()
        .find(|issue| numbered(issue, number))
    else {
        return status(StatusCode::NOT_FOUND);
    };
    set_labels(issue, &option["labels"]);
    json(StatusCode::OK, issue["labels"].clone())
}

/// A repository's labels or milestones: created with the next id, read and edited by it. A
/// milestone closed takes the forge's time, and one with a 9999 due date is served with
/// none, as Forgejo does.
fn forgejo_collection(
    mock: &Mock,
    method: &Method,
    repository: &str,
    kind: &str,
    id: Option<&str>,
    body: &[u8],
) -> Response {
    let collection = if kind == "labels" {
        &mock.labels
    } else {
        &mock.milestones
    };
    let mut collection = collection.lock().unwrap();
    let items = collection.entry(repository.to_string()).or_default();
    let served = |item: &serde_json::Value| {
        let mut item = item.clone();
        if item["due_on"]
            .as_str()
            .is_some_and(|due| due.starts_with("9999"))
        {
            item["due_on"] = serde_json::Value::Null;
        }
        item
    };
    let held = |id: &str| items.iter().position(|item| identified(item, id));
    match (method, id) {
        (&Method::DELETE, Some(id)) => {
            let Some(held) = held(id) else {
                return status(StatusCode::NOT_FOUND);
            };
            let id = items.remove(held)["id"].clone();
            // Every issue loses it.
            for issue in mock.issues.lock().unwrap().values_mut().flatten() {
                if kind == "milestones" && issue["milestone"]["id"] == id {
                    issue["milestone"] = serde_json::Value::Null;
                } else if let Some(labels) = issue["labels"].as_array_mut() {
                    labels.retain(|label| kind == "milestones" || label["id"] != id);
                }
            }
            status(StatusCode::NO_CONTENT)
        }
        (&Method::POST, None) => {
            let option: serde_json::Value = serde_json::from_slice(body).unwrap();
            let mut item = option.clone();
            item["id"] = (if kind == "labels" { 11 } else { 21 } + items.len() as u64).into();
            if kind == "milestones" {
                let state = option["state"].as_str().unwrap_or("open").to_string();
                item["closed_at"] = (state == "closed").then_some(NOW).into();
                item["state"] = state.into();
            }
            items.push(item.clone());
            json(StatusCode::CREATED, served(&item))
        }
        (_, Some(id)) => {
            let Some(item) = items
                .iter_mut()
                .find(|item| item["id"].as_u64().is_some_and(|key| key.to_string() == id))
            else {
                return status(StatusCode::NOT_FOUND);
            };
            if method == Method::PATCH {
                let option: serde_json::Value = serde_json::from_slice(body).unwrap();
                for (field, value) in option.as_object().unwrap() {
                    if value.is_null() {
                        continue;
                    }
                    if field == "state" && *value != item["state"] {
                        item["closed_at"] = (value == "closed").then_some(NOW).into();
                    }
                    item[field] = value.clone();
                }
            }
            json(StatusCode::OK, served(item))
        }
        _ => status(StatusCode::NOT_FOUND),
    }
}

/// Locks an issue with the reason its option gives, refusing one with none as Forgejo does
/// whatever its API description says, or unlocks it: `204`.
fn forgejo_lock_issue(
    mock: &Mock,
    repository: &str,
    number: &str,
    lock: Option<&[u8]>,
) -> Response {
    let reason = match lock {
        Some(body) => {
            let option: serde_json::Value = serde_json::from_slice(body).unwrap();
            match option["reason"].as_str() {
                Some(reason) if !reason.is_empty() => Some(reason.to_string()),
                _ => return status(StatusCode::UNPROCESSABLE_ENTITY),
            }
        }
        None => None,
    };
    let mut issues = mock.issues.lock().unwrap();
    let Some(issue) = issues
        .get_mut(repository)
        .into_iter()
        .flatten()
        .find(|issue| numbered(issue, number))
    else {
        return status(StatusCode::NOT_FOUND);
    };
    issue["is_locked"] = reason.is_some().into();
    // Forgejo shows the reason only in a timeline comment, never on the issue.
    mock.event(&format!(
        "api lock {repository}#{number} {}",
        reason.as_deref().unwrap_or("-")
    ));
    status(StatusCode::NO_CONTENT)
}

/// Whether `object` is the one whose id is `id`, as a path segment gives it.
fn identified(object: &serde_json::Value, id: &str) -> bool {
    id.parse::<u64>().is_ok_and(|id| object["id"] == id)
}

/// Whether `issue` is the one numbered `number`, as a path segment gives it.
fn numbered(issue: &serde_json::Value, number: &str) -> bool {
    number
        .parse::<u64>()
        .is_ok_and(|number| issue["number"] == number)
}

/// Runs `git http-backend` as a CGI program on one request.
async fn git_http_backend(root: &Path, request: &Recorded) -> Response {
    let (path, query) = request
        .path
        .split_once('?')
        .unwrap_or((request.path.as_str(), ""));
    let header = |name: &str| {
        request
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string()
    };
    let mut command = tokio::process::Command::new("git");
    command
        .arg("http-backend")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_PROJECT_ROOT", root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("REMOTE_USER", "mock")
        .env("REMOTE_ADDR", "127.0.0.1")
        .env("REQUEST_METHOD", request.method.as_str())
        .env("PATH_INFO", path)
        .env("QUERY_STRING", query)
        .env("CONTENT_TYPE", header("content-type"))
        .env("CONTENT_LENGTH", request.body.len().to_string())
        .env("HTTP_CONTENT_ENCODING", header("content-encoding"))
        .env("GIT_PROTOCOL", header("git-protocol"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("git http-backend runs");
    let mut stdin = child.stdin.take().unwrap();
    let body = request.body.clone();
    let writer = tokio::spawn(async move {
        let _ = stdin.write_all(&body).await;
    });
    let output = child.wait_with_output().await.unwrap();
    writer.await.unwrap();

    let stdout = output.stdout;
    let split = stdout
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|at| (at, 4))
        .or_else(|| {
            stdout
                .windows(2)
                .position(|w| w == b"\n\n")
                .map(|at| (at, 2))
        })
        .expect("a CGI response has headers");
    let head = String::from_utf8_lossy(&stdout[..split.0]).to_string();
    let mut response = Response::new(Body::from(stdout[split.0 + split.1..].to_vec()));
    for line in head.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("status") {
            let code = value.split(' ').next().unwrap().parse::<u16>().unwrap();
            *response.status_mut() = StatusCode::from_u16(code).unwrap();
        } else {
            response.headers_mut().append(
                name.parse::<axum::http::HeaderName>().unwrap(),
                value.parse().unwrap(),
            );
        }
    }
    response
}

/// Runs a shell script in `dir` with a clean Git configuration, and returns its stdout.
pub fn sh(dir: &Path, script: &str) -> String {
    let output = std::process::Command::new("sh")
        .arg("-ec")
        .arg(script)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Ada")
        .env("GIT_AUTHOR_EMAIL", "ada@example.com")
        .env("GIT_COMMITTER_NAME", "Ada")
        .env("GIT_COMMITTER_EMAIL", "ada@example.com")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{script}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// `ref → id` for a repository's refs, all of them.
pub fn refs(repository: &Path) -> std::collections::BTreeMap<String, String> {
    sh(
        repository,
        "git for-each-ref --format='%(refname) %(objectname)'",
    )
    .lines()
    .map(|line| {
        let (name, id) = line.split_once(' ').unwrap();
        (name.to_string(), id.to_string())
    })
    .collect()
}
