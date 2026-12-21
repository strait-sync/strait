// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Git's smart HTTP, and the push faults a test scripts. Git LFS requests, under a
//! repository's Git path too, go to [`super::lfs`].

use std::path::Path;
use std::process::Stdio;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use strait_sdk::protocol::NamespaceKind;
use tokio::io::AsyncWriteExt;

use super::{Forge, PushFault, authenticated};

impl Forge {
    /// Scripts what the next pushes to `owner/name` meet, one fault per push in order;
    /// pushes past the script pass.
    pub fn fail_pushes(
        &self,
        owner: &str,
        name: &str,
        faults: impl IntoIterator<Item = PushFault>,
    ) {
        self.state()
            .push_faults
            .entry((owner.to_string(), name.to_string()))
            .or_default()
            .extend(faults);
    }

    /// The fault the next push to `owner/name` meets.
    fn next_push_fault(&self, owner: &str, name: &str) -> PushFault {
        self.state()
            .push_faults
            .get_mut(&(owner.to_string(), name.to_string()))
            .and_then(|faults| faults.pop_front())
            .unwrap_or(PushFault::Pass)
    }
}

/// Git's smart HTTP under `/git/`, through `git http-backend`. A push into a user's
/// personal namespace takes only that user's own token, an archived repository takes none,
/// nor does one the account has no push to, and one that moves a ref moves the
/// repository's last push to the forge's time.
pub(super) async fn git(State(forge): State<Forge>, request: Request) -> Response {
    let Some(path) = request.uri().path().strip_prefix("/git/") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let path = format!("/{path}");
    if let (Some((owner, name)), Some((_, rest))) =
        (repository_of(&path), path.split_once(".git/info/lfs/"))
    {
        let rest = rest.to_string();
        return super::lfs::lfs(&forge, (&owner, &name), &rest, request).await;
    }
    let account = match authenticated(&forge, request.headers()) {
        Ok(account) => account,
        Err(response) => return response,
    };
    let Some((owner, name)) = repository_of(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(namespace) = forge.state().namespace(&owner) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(repository) = forge.get(&owner, &name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let push = path.ends_with("/git-receive-pack")
        || request.uri().query() == Some("service=git-receive-pack");
    if push && namespace.kind == NamespaceKind::User && namespace.id != account.id {
        return StatusCode::FORBIDDEN.into_response();
    }
    // An archived repository takes no push, as on Forgejo and GitLab, and neither does one
    // the account has no push to.
    if push && (repository.archived || !forge.may_push(&owner, &name)) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let query = request.uri().query().unwrap_or_default().to_string();
    let receive = push && path.ends_with("/git-receive-pack");
    let fault = if receive {
        forge.next_push_fault(&owner, &name)
    } else {
        PushFault::Pass
    };
    if fault == PushFault::Before {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let push_limit = forge.state().limits.push_size;
    // Git answers `200` to a push it refused, a pack too big included: a push that moves
    // no ref isn't one.
    let before = if receive {
        refs(&forge.path(&owner, &name)).await
    } else {
        Vec::new()
    };
    let response = http_backend(&forge.shared.root, &path, &query, request, push_limit).await;
    if receive && response.status().is_success() && refs(&forge.path(&owner, &name)).await != before
    {
        forge.pushed(&owner, &name);
    }
    if fault == PushFault::After {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    response
}

/// Every ref of the bare repository at `repository`, with its value.
async fn refs(repository: &Path) -> Vec<u8> {
    tokio::process::Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(["for-each-ref", "--format=%(refname) %(objectname)"])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .output()
        .await
        .map(|output| output.stdout)
        .unwrap_or_default()
}

/// `/<owner>/<name>.git/…` → `(owner, name)`.
fn repository_of(path: &str) -> Option<(String, String)> {
    let mut segments = path.trim_start_matches('/').split('/');
    let owner = segments.next()?;
    let name = segments.next()?.strip_suffix(".git")?;
    Some((owner.to_string(), name.to_string()))
}

/// Runs `git http-backend` as a CGI program on one request. A push limit is Git's own
/// `receive.maxInputSize`, which refuses a bigger pack with `pack exceeds maximum allowed
/// size`, the words GitLab's refusal carries too.
async fn http_backend(
    root: &Path,
    path: &str,
    query: &str,
    request: Request,
    push_limit: Option<u64>,
) -> Response {
    let (parts, body) = request.into_parts();
    let Ok(body) = axum::body::to_bytes(body, usize::MAX).await else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let header = |name: &str| {
        parts
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string()
    };
    let mut command = tokio::process::Command::new("git");
    if let Some(limit) = push_limit {
        command
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "receive.maxInputSize")
            .env("GIT_CONFIG_VALUE_0", limit.to_string());
    }
    let child = command
        .arg("http-backend")
        // Git's own words in English, as a forge's server speaks them.
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_PROJECT_ROOT", root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("REMOTE_USER", "strait")
        .env("REMOTE_ADDR", "127.0.0.1")
        .env("REQUEST_METHOD", parts.method.as_str())
        .env("PATH_INFO", path)
        .env("QUERY_STRING", query)
        .env("CONTENT_TYPE", header("content-type"))
        .env("CONTENT_LENGTH", body.len().to_string())
        .env("HTTP_CONTENT_ENCODING", header("content-encoding"))
        .env("GIT_PROTOCOL", header("git-protocol"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let writer = tokio::spawn(async move {
        let _ = stdin.write_all(&body).await;
    });
    let Ok(output) = child.wait_with_output().await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let _ = writer.await;
    cgi_response(&output.stdout).unwrap_or_else(|| StatusCode::BAD_GATEWAY.into_response())
}

/// A CGI program's output as a response: its headers, a `Status` among them, then its body.
fn cgi_response(stdout: &[u8]) -> Option<Response> {
    let (end, gap) = find(stdout, b"\r\n\r\n")
        .map(|at| (at, 4))
        .or_else(|| find(stdout, b"\n\n").map(|at| (at, 2)))?;
    let head = std::str::from_utf8(&stdout[..end]).ok()?;
    let mut response = Response::new(Body::from(stdout[end + gap..].to_vec()));
    for line in head.lines() {
        let (name, value) = line.split_once(':')?;
        let value = value.trim();
        if name.eq_ignore_ascii_case("status") {
            let code = value.split(' ').next()?.parse::<u16>().ok()?;
            *response.status_mut() = StatusCode::from_u16(code).ok()?;
        } else {
            response.headers_mut().append(
                http::HeaderName::from_bytes(name.as_bytes()).ok()?,
                value.parse().ok()?,
            );
        }
    }
    Some(response)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}
