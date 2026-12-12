// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Offline forges for the end-to-end tests: a GitHub answering recorded GraphQL responses,
//! a mocked Forgejo API, and both serving local bare repositories over smart HTTP through
//! `git http-backend`.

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
use tokio::io::AsyncWriteExt;

pub const GITHUB_TOKEN: &str = "ghp-SENTINEL-github-token-7f3a";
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

/// What a mock forge shares with its test.
pub struct Mock {
    /// Where its bare repositories live: `<root>/<owner>/<name>.git`.
    pub root: PathBuf,
    /// The test's event log, which the API and the destination's hooks append to in turn.
    pub events: PathBuf,
    pub requests: Mutex<Vec<Recorded>>,
    /// The GraphQL sweep GitHub answers.
    pub sweep: Mutex<serde_json::Value>,
    /// Forgejo answers the next repository create with a proxy's HTML page, creating
    /// nothing.
    pub html_once: std::sync::atomic::AtomicBool,
    token: &'static str,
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

    fn authorized(&self, recorded: &Recorded) -> bool {
        recorded.token().as_deref() == Some(self.token)
    }
}

/// Serves `app` on a local port and returns its base URL.
async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

async fn record(mock: &Mock, request: Request) -> Recorded {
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
    mock.requests.lock().unwrap().push(recorded.clone());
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

/// A GitHub: `POST /api/graphql` answers the sweep, every other path is Git.
pub async fn github(
    root: PathBuf,
    events: PathBuf,
    sweep: serde_json::Value,
) -> (String, Arc<Mock>) {
    let mock = Arc::new(Mock {
        root,
        events,
        requests: Mutex::default(),
        sweep: Mutex::new(sweep),
        html_once: Default::default(),
        token: GITHUB_TOKEN,
    });
    let app = Router::new()
        .fallback(github_handler)
        .with_state(mock.clone());
    (serve(app).await, mock)
}

async fn github_handler(State(mock): State<Arc<Mock>>, request: Request) -> Response {
    let recorded = record(&mock, request).await;
    if !mock.authorized(&recorded) {
        return status(StatusCode::UNAUTHORIZED);
    }
    if recorded.path == "/api/graphql" && recorded.method == Method::POST {
        return json(StatusCode::OK, mock.sweep.lock().unwrap().clone());
    }
    git_http_backend(&mock.root, &recorded).await
}

/// A Forgejo: the repository create and edit endpoints, and Git for every other path. A
/// created repository gets an `update` hook that logs each ref it accepts and refuses
/// `refs/heads/blocked`.
pub async fn forgejo(root: PathBuf, events: PathBuf) -> (String, Arc<Mock>) {
    let mock = Arc::new(Mock {
        root,
        events,
        requests: Mutex::default(),
        sweep: Mutex::new(serde_json::Value::Null),
        html_once: Default::default(),
        token: FORGEJO_TOKEN,
    });
    let app = Router::new()
        .fallback(forgejo_handler)
        .with_state(mock.clone());
    (serve(app).await, mock)
}

async fn forgejo_handler(State(mock): State<Arc<Mock>>, request: Request) -> Response {
    let recorded = record(&mock, request).await;
    if !mock.authorized(&recorded) {
        return status(StatusCode::UNAUTHORIZED);
    }
    let path = recorded.path.split('?').next().unwrap_or_default();
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (&recorded.method, segments.as_slice()) {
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
            let option: serde_json::Value = serde_json::from_slice(&recorded.body).unwrap();
            let name = option["name"].as_str().unwrap().to_string();
            let repository = mock.root.join(org).join(format!("{name}.git"));
            if repository.exists() {
                return json(
                    StatusCode::CONFLICT,
                    serde_json::json!({ "message": "taken" }),
                );
            }
            mock.event(&format!("api create {org}/{name}"));
            let format = option["object_format_name"].as_str().unwrap_or("sha1");
            sh(
                &mock.root,
                &format!(
                    "git init -q --bare --object-format={format} {org}/{name}.git
                     cat > {org}/{name}.git/hooks/pre-receive <<'HOOK'
#!/bin/sh
# Like Forgejo's branch protection: one hook sees the whole push, and one protected
# ref refuses all of it.
echo push >> {pushes}
while read old new ref; do
  [ \"$ref\" = refs/heads/blocked ] && refused=1
done
[ -z \"$refused\" ]
HOOK
                     cat > {org}/{name}.git/hooks/update <<'HOOK'
#!/bin/sh
echo \"ref $1 $3\" >> {events}
HOOK
                     chmod +x {org}/{name}.git/hooks/pre-receive {org}/{name}.git/hooks/update",
                    events = mock.events.display(),
                    pushes = mock.events.with_extension("pushes").display(),
                ),
            );
            json(
                StatusCode::CREATED,
                serde_json::json!({
                    "id": 17,
                    "name": name,
                    "full_name": format!("{org}/{name}"),
                    "owner": { "id": 3, "login": org },
                    "private": option["private"],
                    "empty": true,
                    "object_format_name": format,
                    // Forgejo's create response can't be trusted for dates.
                    "created_at": "1970-01-01T00:00:00Z",
                }),
            )
        }
        (&Method::PATCH, ["api", "v1", "repos", owner, name]) => {
            mock.event(&format!("api edit {owner}/{name}"));
            // Forgejo answers some PATCHes with 201: any 2xx is success.
            json(
                StatusCode::CREATED,
                serde_json::json!({
                    "id": 17,
                    "name": name,
                    "full_name": format!("{owner}/{name}"),
                    "owner": { "id": 3, "login": owner },
                }),
            )
        }
        (_, ["api", ..]) => status(StatusCode::NOT_FOUND),
        _ => git_http_backend(&mock.root, &recorded).await,
    }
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
