// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The fake forge: namespaces and repositories in memory, each repository's Git side a
//! local bare repository under one root directory, `<root>/<owner>/<name>.git`.
//!
//! A test builds the forge, reaches it in process through [`Forge::transport`] or on the
//! loopback interface through [`Forge::serve`], and inspects what it holds and the requests
//! it received. The forge reads the time from the clock it is given, which a test shares
//! with the engine, so the forge's dates and the engine's intervals are on one clock.
//!
//! Each object kind has its own module, with what a test does to it and its API routes:
//! [`repositories`], [`issues`], [`comments`], [`relations`], [`labels`] and [`milestones`]; [`git`]
//! serves Git's smart HTTP, and [`lfs`] Git LFS objects and the LFS server; [`refusals`]
//! holds the writes a test has it refuse.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{Path as Segments, Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use base64::Engine as _;
use bytes::Bytes;
use jiff::Timestamp;
use strait_sdk::model::RelationKind;
use strait_sdk::protocol::NamespaceKind;
use strait_sdk::transport::{Bucket, HttpService, TransportError};
use tower::ServiceExt;
use tower::util::BoxCloneSyncService;
use url::Url;

use crate::api;

mod capabilities;
mod comments;
mod git;
mod issues;
mod labels;
mod lfs;
mod milestones;
mod refusals;
mod relations;
mod repositories;

/// The forge's URL when it is reached in process: nothing ever resolves it.
const IN_PROCESS: &str = "http://fake-forge.invalid/";

/// Where the forge reads the time: a test passes one that reads the engine's clock.
type Clock = Box<dyn Fn() -> Timestamp + Send + Sync>;

/// One request the forge received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recorded {
    pub method: Method,
    /// The path and query, as sent.
    pub path: String,
    /// The token the request presented, bearer or basic.
    pub token: Option<String>,
    pub user_agent: Option<String>,
    /// When the forge received it, on its clock.
    pub at: Timestamp,
}

/// What the forge answers an API request with instead of serving it, as a test scripts it
/// to stand for a forge, or a proxy in front of it, that is limiting or failing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// Served as usual, for a script that scripts a later request.
    Serve,
    /// `429 Too Many Requests`, with `Retry-After` in seconds.
    RateLimited { retry_after: u64 },
    /// A `5xx` status.
    Unavailable(u16),
    /// `404 Not Found`, as Forgejo answers for an object in a repository the token lost.
    NotFound,
    /// Never answered, nor served: stands for a client that stopped, a crash, before the
    /// forge did anything with the request.
    Hang,
}

/// What a test runs as an API request arrives, before the forge serves it or reads its
/// clock for it: to change the forge, or move its clock, at a point of a pass.
type Hook = Arc<dyn Fn(&Method, &str) + Send + Sync>;

/// What the forge does with one push to a repository, as a test scripts it to stand for a
/// crash on either side of the push.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushFault {
    /// Takes the push and answers it.
    Pass,
    /// Answers `500` without taking the push: it never landed.
    Before,
    /// Takes the push, then answers `500`: it landed, and the pusher never learns it.
    After,
}

/// A fake forge. Clones share one forge.
#[derive(Clone)]
pub struct Forge {
    shared: Arc<Shared>,
}

struct Shared {
    root: PathBuf,
    url: Url,
    clock: Clock,
    state: Mutex<ForgeState>,
}

struct ForgeState {
    next_id: u64,
    namespaces: BTreeMap<String, api::Namespace>,
    /// Each token, and the login of the user it is.
    tokens: BTreeMap<String, String>,
    repositories: BTreeMap<(String, String), api::Repository>,
    /// Repositories deleted, by id, with where each was: a restore brings one back with
    /// its id, its issues and its bare repository, as GitHub restores one within 90 days.
    deleted: BTreeMap<u64, api::Repository>,
    /// The old paths of repositories transferred to another namespace, and the id each answers
    /// a redirect to, until a repository takes the path.
    redirects: BTreeMap<(String, String), u64>,
    /// Each repository's issues, by repository id and number.
    issues: BTreeMap<u64, BTreeMap<u64, api::Issue>>,
    /// Each repository's comments, by repository id and comment id, which orders them as
    /// they were created.
    comments: BTreeMap<u64, BTreeMap<u64, api::Comment>>,
    /// Each repository's labels and milestones, by repository id and their own.
    labels: BTreeMap<u64, BTreeMap<u64, api::Label>>,
    milestones: BTreeMap<u64, BTreeMap<u64, api::Milestone>>,
    /// The relations between issues, by kind and the ids of the issue each goes from and to.
    relations: BTreeSet<(RelationKind, u64, u64)>,
    /// The relation changes recorded on each repository, by its id, oldest first.
    relation_changes: BTreeMap<u64, Vec<api::RelationChange>>,
    /// Issues a listing serves per page.
    issue_page_size: usize,
    /// The number each repository's next issue takes: a deleted issue's is never reused.
    next_numbers: BTreeMap<u64, u64>,
    /// Issue faults a test scripts, by repository id: listings cut off after their first
    /// page, and issues served without their author.
    cut_off_listings: BTreeMap<u64, usize>,
    unreadable_issues: std::collections::BTreeSet<(u64, u64)>,
    limits: api::Limits,
    fields: api::Fields,
    /// What the next pushes to a repository meet, in order.
    push_faults: BTreeMap<(String, String), std::collections::VecDeque<PushFault>>,
    /// What the next API requests meet, in order.
    answers: std::collections::VecDeque<Answer>,
    /// Whether every repository is kept private, as an instance with Forgejo's
    /// `FORCE_PRIVATE` keeps them: a public one is created private, and a widening is
    /// answered and not applied.
    force_private: bool,
    /// Whether every repository is created public, whatever was asked.
    force_public: bool,
    /// Whether a visibility change is refused, as for an account without the role it needs.
    refuse_visibility: bool,
    on_api_request: Option<Hook>,
    /// The writes a test has the forge refuse, until it takes them again.
    refusals: Vec<refusals::Refusal>,
    /// Every request answers `503`, API and Git alike.
    down: bool,
    /// Repositories, by owner and name, whose API answers `401`: the token lost them.
    revoked: std::collections::BTreeSet<(String, String)>,
    /// The owners of each organization, by its login and theirs.
    owners: std::collections::BTreeSet<(String, String)>,
    capabilities: capabilities::Capabilities,
    requests: Vec<Recorded>,
}

impl Forge {
    /// A forge reached in process only, its repositories under `root`, its time read from
    /// `clock`.
    pub fn new(
        root: impl Into<PathBuf>,
        clock: impl Fn() -> Timestamp + Send + Sync + 'static,
    ) -> Forge {
        Forge::at(
            root.into(),
            Url::parse(IN_PROCESS).unwrap(),
            Box::new(clock),
        )
    }

    /// A forge served on the loopback interface, its repositories under `root`, its time
    /// read from `clock`. Needs a Tokio runtime, which serves it until the runtime stops.
    pub async fn serve(
        root: impl Into<PathBuf>,
        clock: impl Fn() -> Timestamp + Send + Sync + 'static,
    ) -> Forge {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port is free");
        let address = listener.local_addr().unwrap();
        let forge = Forge::at(
            root.into(),
            Url::parse(&format!("http://{address}/")).unwrap(),
            Box::new(clock),
        );
        let router = forge.router();
        tokio::spawn(async move { axum::serve(listener, router).await });
        forge
    }

    fn at(root: PathBuf, url: Url, clock: Clock) -> Forge {
        Forge {
            shared: Arc::new(Shared {
                root,
                url,
                clock,
                state: Mutex::new(ForgeState {
                    next_id: 1,
                    namespaces: BTreeMap::new(),
                    tokens: BTreeMap::new(),
                    repositories: BTreeMap::new(),
                    deleted: BTreeMap::new(),
                    redirects: BTreeMap::new(),
                    issues: BTreeMap::new(),
                    comments: BTreeMap::new(),
                    labels: BTreeMap::new(),
                    milestones: BTreeMap::new(),
                    relations: BTreeSet::new(),
                    relation_changes: BTreeMap::new(),
                    issue_page_size: 100,
                    next_numbers: BTreeMap::new(),
                    cut_off_listings: BTreeMap::new(),
                    unreadable_issues: Default::default(),
                    limits: api::Limits::default(),
                    fields: api::Fields::default(),
                    push_faults: BTreeMap::new(),
                    answers: Default::default(),
                    force_private: false,
                    force_public: false,
                    refuse_visibility: false,
                    on_api_request: None,
                    refusals: Vec::new(),
                    down: false,
                    revoked: Default::default(),
                    owners: Default::default(),
                    capabilities: Default::default(),
                    requests: Vec::new(),
                }),
            }),
        }
    }

    /// The forge's base URL, the instance URL a configuration gives it.
    pub fn url(&self) -> &Url {
        &self.shared.url
    }

    /// A stand-in for the engine's transport that reaches this forge in process: it refuses
    /// a request naming no bucket of the example connector's manifest, presents `token` as
    /// a bearer, and answers a `5xx` as `unavailable`, as the engine does.
    pub fn transport(&self, token: &str) -> HttpService {
        let router = self.router();
        let authorization = format!("Bearer {token}");
        BoxCloneSyncService::new(tower::service_fn(move |request: http::Request<Bytes>| {
            let router = router.clone();
            let authorization = authorization.clone();
            async move {
                let bucket = request
                    .extensions()
                    .get::<Bucket>()
                    .copied()
                    .ok_or(TransportError::NoBucket)?;
                if !crate::manifest()
                    .buckets
                    .iter()
                    .any(|name| name == bucket.0)
                {
                    return Err(TransportError::Invalid(format!(
                        "the bucket {:?} isn't in the manifest",
                        bucket.0
                    )));
                }
                let (mut parts, body) = request.into_parts();
                parts.headers.insert(
                    http::header::AUTHORIZATION,
                    authorization.parse().expect("a token is a header value"),
                );
                let response = router
                    .oneshot(http::Request::from_parts(parts, Body::from(body)))
                    .await
                    .unwrap_or_else(|never| match never {});
                if response.status().is_server_error() {
                    return Err(TransportError::Unavailable);
                }
                let (parts, body) = response.into_parts();
                let body = axum::body::to_bytes(body, usize::MAX)
                    .await
                    .map_err(|_| TransportError::Unavailable)?;
                Ok(http::Response::from_parts(parts, body))
            }
        }))
    }

    /// Adds an organization, and returns its id.
    pub fn organization(&self, login: &str) -> u64 {
        self.namespace(login, NamespaceKind::Organization)
    }

    /// Adds a user, whose token is `token`, and returns its id.
    pub fn user(&self, login: &str, token: &str) -> u64 {
        let id = self.namespace(login, NamespaceKind::User);
        self.state()
            .tokens
            .insert(token.to_string(), login.to_string());
        id
    }

    /// Makes the user `login` an owner of the organization `organization`, or takes it back:
    /// a member then, with the access its repositories give it.
    pub fn set_owner(&self, organization: &str, login: &str, owner: bool) {
        let key = (organization.to_string(), login.to_string());
        let mut state = self.state();
        if owner {
            state.owners.insert(key);
        } else {
            state.owners.remove(&key);
        }
    }

    /// Gives the user `login` another token: both are the same account.
    pub fn token(&self, login: &str, token: &str) {
        let mut state = self.state();
        assert!(
            state.namespaces.get(login).map(|namespace| namespace.kind)
                == Some(NamespaceKind::User),
            "no user {login:?}"
        );
        state.tokens.insert(token.to_string(), login.to_string());
    }

    /// Scripts what the next API requests meet, one answer per request in order; requests
    /// past the script are served.
    pub fn answer_api(&self, answers: impl IntoIterator<Item = Answer>) {
        self.state().answers.extend(answers);
    }

    /// Runs `hook` with each API request's method and path as it arrives, before the forge
    /// serves it or reads its clock for it, in place of any hook set before.
    pub fn on_api_request(&self, hook: impl Fn(&Method, &str) + Send + Sync + 'static) {
        self.state().on_api_request = Some(Arc::new(hook));
    }

    /// Takes the forge down, every request answering `503`, or brings it back up.
    pub fn set_down(&self, down: bool) {
        self.state().down = down;
    }

    fn namespace(&self, login: &str, kind: NamespaceKind) -> u64 {
        let mut state = self.state();
        let id = state.next_id();
        let namespace = api::Namespace {
            kind,
            id,
            login: login.to_string(),
        };
        let previous = state.namespaces.insert(login.to_string(), namespace);
        assert!(previous.is_none(), "the forge already has {login:?}");
        id
    }

    /// The id of the namespace `login`.
    pub fn id(&self, login: &str) -> u64 {
        self.state().namespaces[login].id
    }

    /// Sets the largest repository the forge reports it takes, in bytes. The forge reports
    /// the limit and doesn't enforce it.
    pub fn set_repository_size_limit(&self, bytes: Option<u64>) {
        self.state().limits.repository_size = bytes;
    }

    /// Sets the largest push the forge takes, in bytes; a bigger one is refused for its size
    /// (GIT-27).
    pub fn set_push_size_limit(&self, bytes: Option<u64>) {
        self.state().limits.push_size = bytes;
    }

    /// Sets the most repositories a namespace holds; a create past it is refused (FJ-42).
    pub fn set_namespace_repository_limit(&self, repositories: Option<u64>) {
        self.state().limits.repositories = repositories;
    }

    /// Makes the forge's probe leave its push limit out, or report it again (GIT-27).
    pub fn hide_push_size_limit(&self, hidden: bool) {
        self.state().limits.push_size_hidden = hidden;
    }

    /// Makes the forge create SHA-1 repositories only, or both formats again (GIT-25).
    pub fn set_sha1_only(&self, sha1_only: bool) {
        self.state().limits.sha1_only = sha1_only;
    }

    /// Sets the size the forge reports for `owner/name`, in bytes, as GitHub's `size`
    /// (GIT-26).
    pub fn set_size(&self, owner: &str, name: &str, bytes: Option<u64>) {
        self.state()
            .repositories
            .get_mut(&(owner.to_string(), name.to_string()))
            .unwrap_or_else(|| panic!("no repository {owner}/{name}"))
            .size = bytes;
    }

    /// Sets the longest issue title the forge takes, in characters; a longer one is refused.
    pub fn set_title_limit(&self, characters: Option<u64>) {
        self.state().limits.title = characters;
    }

    /// Stops serving the issue field `field`, by its name in the canonical model: the
    /// connector no longer declares it readable, as a source that can't read it.
    pub fn withhold_issue_field(&self, field: &str) {
        self.state().fields.issue.retain(|served| served != field);
    }

    /// Takes the token's access to `owner/name` away, or gives it back: its API answers
    /// `401` meanwhile. Unlike Forgejo, the fake forge tells lost access from a missing
    /// object, so its connector reports `no_access` without checking anything.
    pub fn set_access(&self, owner: &str, name: &str, access: bool) {
        let key = (owner.to_string(), name.to_string());
        let mut state = self.state();
        if access {
            state.revoked.remove(&key);
        } else {
            state.revoked.insert(key);
        }
    }

    /// Whether an API path is under a repository whose access was taken away.
    fn revoked(&self, path: &str) -> bool {
        let Some((owner, name, _)) = under_repository(path) else {
            return false;
        };
        self.state()
            .revoked
            .contains(&(owner.to_string(), name.to_string()))
    }

    /// Whether a request writes inside an archived repository, to one of its issues,
    /// comments, labels or milestones, which Forgejo answers `423`.
    fn writes_archived(&self, method: &Method, path: &str) -> bool {
        let Some((owner, name, true)) = under_repository(path) else {
            return false;
        };
        method != Method::GET
            && self
                .get(owner, name)
                .is_some_and(|repository| repository.archived)
    }

    /// The time on the forge's clock, which dates the repositories it creates and the
    /// pushes it receives.
    fn now(&self) -> Timestamp {
        (self.shared.clock)()
    }

    /// Where the bare repository of `owner/name` is, or would be.
    pub fn path(&self, owner: &str, name: &str) -> PathBuf {
        self.shared.root.join(owner).join(format!("{name}.git"))
    }

    /// Every request the forge received, in order.
    pub fn requests(&self) -> Vec<Recorded> {
        self.state().requests.clone()
    }

    fn state(&self) -> MutexGuard<'_, ForgeState> {
        self.shared.state.lock().unwrap()
    }

    /// The account a token is.
    fn account(&self, token: Option<&str>) -> Option<api::Account> {
        let state = self.state();
        let login = state.tokens.get(token?)?;
        Some(api::Account {
            id: state.namespaces[login].id,
            login: login.clone(),
        })
    }

    fn router(&self) -> Router {
        Router::new()
            .route("/api/account", get(account))
            .route("/api/limits", get(limits))
            .route("/api/fields", get(fields))
            .route("/api/namespaces/{login}", get(namespace))
            .route("/api/namespaces/{login}/role", get(role))
            .route(
                "/api/namespaces/{login}/repositories",
                get(repositories::repositories).post(repositories::create),
            )
            .route("/api/repository-ids/{id}", get(repositories::by_id))
            .route(
                "/api/repositories/{owner}/{name}",
                get(repositories::get_repository)
                    .patch(repositories::edit)
                    .delete(repositories::delete_repository),
            )
            .route(
                "/api/repositories/{owner}/{name}/permissions",
                get(capabilities::permissions),
            )
            .route(
                "/api/repositories/{owner}/{name}/issues",
                get(issues::list_issues).post(issues::create_issue),
            )
            .route(
                "/api/repositories/{owner}/{name}/issues/{number}",
                get(issues::get_issue).patch(issues::edit_issue),
            )
            .route(
                "/api/repositories/{owner}/{name}/issues/{number}/lock",
                put(issues::lock_issue).delete(issues::unlock_issue),
            )
            .route(
                "/api/repositories/{owner}/{name}/issues/{number}/comments",
                get(comments::list_comments).post(comments::create_comment),
            )
            .route(
                "/api/repositories/{owner}/{name}/comments/{id}",
                get(comments::get_comment).patch(comments::edit_comment),
            )
            .route(
                "/api/repositories/{owner}/{name}/relations",
                get(relations::list_relations),
            )
            .route(
                "/api/repositories/{owner}/{name}/relation-changes",
                get(relations::list_changes),
            )
            .route(
                "/api/repositories/{owner}/{name}/labels",
                get(labels::list_labels).post(labels::create_label),
            )
            .route(
                "/api/repositories/{owner}/{name}/labels/{id}",
                get(labels::get_label).patch(labels::edit_label),
            )
            .route(
                "/api/repositories/{owner}/{name}/milestones",
                get(milestones::list_milestones).post(milestones::create_milestone),
            )
            .route(
                "/api/repositories/{owner}/{name}/milestones/{id}",
                get(milestones::get_milestone).patch(milestones::edit_milestone),
            )
            .fallback(git::git)
            .layer(middleware::from_fn_with_state(self.clone(), record))
            .with_state(self.clone())
    }
}

impl ForgeState {
    fn next_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn namespace(&self, login: &str) -> Option<api::Namespace> {
        self.namespaces.get(login).cloned()
    }

    fn repository_id(&self, owner: &str, name: &str) -> u64 {
        self.repositories
            .get(&(owner.to_string(), name.to_string()))
            .unwrap_or_else(|| panic!("no repository {owner}/{name}"))
            .id
    }
}

/// The token a request presents: a bearer, or the password of basic auth.
fn token(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(http::header::AUTHORIZATION)?.to_str().ok()?;
    if let Some(token) = value.strip_prefix("Bearer ") {
        return Some(token.to_string());
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(value.strip_prefix("Basic ")?)
        .ok()?;
    let decoded = String::from_utf8(decoded).ok()?;
    Some(decoded.split_once(':')?.1.to_string())
}

async fn record(State(forge): State<Forge>, request: Request, next: Next) -> Response {
    if request.uri().path().starts_with("/api/") {
        // Out of the state's lock: the hook may change the forge.
        let hook = forge.state().on_api_request.clone();
        if let Some(hook) = hook {
            hook(request.method(), request.uri().path());
        }
    }
    let recorded = Recorded {
        method: request.method().clone(),
        path: request
            .uri()
            .path_and_query()
            .map(|path| path.to_string())
            .unwrap_or_default(),
        token: token(request.headers()),
        user_agent: request
            .headers()
            .get(http::header::USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string),
        at: forge.now(),
    };
    let at = recorded.at;
    let api = recorded.path.starts_with("/api/");
    let answer = {
        let mut state = forge.state();
        state.requests.push(recorded);
        if state.down {
            Some(Answer::Unavailable(503))
        } else if api {
            state.answers.pop_front()
        } else {
            None
        }
    };
    let revoked = api && forge.revoked(request.uri().path());
    let locked = api && forge.writes_archived(request.method(), request.uri().path());
    let refused = api
        .then(|| forge.refused(request.method(), request.uri().path()))
        .flatten();
    let mut response = match answer {
        None | Some(Answer::Serve) if revoked => unauthorized(),
        None | Some(Answer::Serve) if locked => StatusCode::LOCKED.into_response(),
        None | Some(Answer::Serve) if refused.is_some() => {
            refused.expect("a refusal, as the guard checked")
        }
        None | Some(Answer::Serve) => match forge.screened(request).await {
            Ok(request) => next.run(request).await,
            Err(refusal) => refusal,
        },
        Some(Answer::Hang) => std::future::pending().await,
        Some(Answer::RateLimited { retry_after }) => (
            StatusCode::TOO_MANY_REQUESTS,
            [(http::header::RETRY_AFTER, retry_after.to_string())],
        )
            .into_response(),
        Some(Answer::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Some(Answer::Unavailable(status)) => StatusCode::from_u16(status)
            .unwrap_or(StatusCode::SERVICE_UNAVAILABLE)
            .into_response(),
    };
    // Every answer carries the forge's time when the request arrived, by its clock, which
    // a cursor keeps in place of the local one (GH-41).
    response.headers_mut().insert(
        http::header::DATE,
        strait_sdk::date::http_date(at)
            .parse()
            .expect("an HTTP date is a header value"),
    );
    response
}

/// The repository an API path is under, `/api/repositories/{owner}/{name}…`, and whether
/// the path goes further, inside it.
fn under_repository(path: &str) -> Option<(&str, &str, bool)> {
    let mut segments = path.trim_start_matches('/').split('/');
    let (Some("api"), Some("repositories"), Some(owner), Some(name)) = (
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
    ) else {
        return None;
    };
    Some((owner, name, segments.next().is_some()))
}

/// The account the request's token is, or `401`.
fn authenticated(forge: &Forge, headers: &HeaderMap) -> Result<api::Account, Response> {
    forge
        .account(token(headers).as_deref())
        .ok_or_else(unauthorized)
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(http::header::WWW_AUTHENTICATE, "Basic realm=\"fake forge\"")],
    )
        .into_response()
}

async fn account(State(forge): State<Forge>, headers: HeaderMap) -> Response {
    match authenticated(&forge, &headers) {
        Ok(account) => Json(account).into_response(),
        Err(response) => response,
    }
}

async fn fields(State(forge): State<Forge>, headers: HeaderMap) -> Response {
    if let Err(response) = authenticated(&forge, &headers) {
        return response;
    }
    Json(forge.state().fields.clone()).into_response()
}

async fn limits(State(forge): State<Forge>, headers: HeaderMap) -> Response {
    if let Err(response) = authenticated(&forge, &headers) {
        return response;
    }
    Json(forge.state().limits.clone()).into_response()
}

async fn namespace(
    State(forge): State<Forge>,
    Segments(login): Segments<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authenticated(&forge, &headers) {
        return response;
    }
    match forge.state().namespace(&login) {
        Some(namespace) => Json(namespace).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn role(
    State(forge): State<Forge>,
    Segments(login): Segments<String>,
    headers: HeaderMap,
) -> Response {
    let account = match authenticated(&forge, &headers) {
        Ok(account) => account,
        Err(response) => return response,
    };
    let state = forge.state();
    let Some(namespace) = state.namespace(&login) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    Json(state.role(&namespace, &account.login)).into_response()
}
