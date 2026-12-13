// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The fake forge: namespaces and repositories in memory, each repository's Git side a
//! local bare repository under one root directory, `<root>/<owner>/<name>.git`.
//!
//! A test builds the forge, reaches it in process through [`Forge::transport`] or on the
//! loopback interface through [`Forge::serve`], and inspects what it holds and the requests
//! it received. The forge reads the time from the clock it is given, which a test shares
//! with the engine, so the forge's dates and the engine's intervals are on one clock.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{Path as Segments, Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch};
use base64::Engine as _;
use bytes::Bytes;
use jiff::Timestamp;
use strait_sdk::model::{IssueState, ObjectFormat, Visibility};
use strait_sdk::protocol::NamespaceKind;
use strait_sdk::transport::{Bucket, HttpService, TransportError};
use tokio::io::AsyncWriteExt;
use tower::ServiceExt;
use tower::util::BoxCloneSyncService;
use url::Url;

use crate::api;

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
    /// `429 Too Many Requests`, with `Retry-After` in seconds.
    RateLimited { retry_after: u64 },
    /// A `5xx` status.
    Unavailable(u16),
}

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
    /// Each repository's issues, by repository id and number.
    issues: BTreeMap<u64, BTreeMap<u64, api::Issue>>,
    /// Issues a listing serves per page.
    issue_page_size: usize,
    /// The number each repository's next issue takes: a deleted issue's is never reused.
    next_numbers: BTreeMap<u64, u64>,
    /// Issue faults a test scripts, by repository id: listings cut off after their first
    /// page, issues served without their author, and creates refused.
    cut_off_listings: BTreeMap<u64, usize>,
    unreadable_issues: std::collections::BTreeSet<(u64, u64)>,
    refused_creates: BTreeMap<u64, usize>,
    limits: api::Limits,
    /// What the next pushes to a repository meet, in order.
    push_faults: BTreeMap<(String, String), std::collections::VecDeque<PushFault>>,
    /// What the next API requests meet, in order.
    answers: std::collections::VecDeque<Answer>,
    /// Every request answers `503`, API and Git alike.
    down: bool,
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
                    issues: BTreeMap::new(),
                    issue_page_size: 100,
                    next_numbers: BTreeMap::new(),
                    cut_off_listings: BTreeMap::new(),
                    unreadable_issues: Default::default(),
                    refused_creates: BTreeMap::new(),
                    limits: api::Limits::default(),
                    push_faults: BTreeMap::new(),
                    answers: Default::default(),
                    down: false,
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

    /// Adds an empty public repository of `owner`, never pushed to, with `main` as its
    /// default branch, and returns its bare repository's path, which a test may fill.
    pub fn repository(&self, owner: &str, name: &str) -> PathBuf {
        let create = api::CreateRepository {
            name: name.to_string(),
            private: false,
            object_format: ObjectFormat::Sha1,
            default_branch: Some("main".into()),
        };
        self.create(owner, &create)
            .unwrap_or_else(|status| panic!("{owner}/{name} wasn't created: {status}"));
        self.path(owner, name)
    }

    /// Renames `owner/name` to `owner/new_name`, its bare repository with it. It keeps its
    /// id.
    pub fn rename(&self, owner: &str, name: &str, new_name: &str) {
        let mut state = self.state();
        let mut repository = state
            .repositories
            .remove(&(owner.to_string(), name.to_string()))
            .unwrap_or_else(|| panic!("no repository {owner}/{name}"));
        std::fs::rename(self.path(owner, name), self.path(owner, new_name))
            .expect("the bare repository moves");
        repository.name = new_name.to_string();
        state
            .repositories
            .insert((owner.to_string(), new_name.to_string()), repository);
    }

    /// Deletes `owner/name` and its bare repository.
    pub fn delete(&self, owner: &str, name: &str) {
        self.state()
            .repositories
            .remove(&(owner.to_string(), name.to_string()))
            .unwrap_or_else(|| panic!("no repository {owner}/{name}"));
        std::fs::remove_dir_all(self.path(owner, name)).expect("the bare repository goes");
    }

    /// Records a push to `owner/name` at the clock's time, as a test that changed the bare
    /// repository's refs directly tells the forge.
    pub fn pushed(&self, owner: &str, name: &str) {
        let now = self.now();
        let mut state = self.state();
        let repository = state
            .repositories
            .get_mut(&(owner.to_string(), name.to_string()))
            .unwrap_or_else(|| panic!("no repository {owner}/{name}"));
        repository.pushed_at = Some(now);
    }

    /// Sets the largest repository the forge reports it takes, in bytes. The forge reports
    /// the limit and doesn't enforce it.
    pub fn set_repository_size_limit(&self, bytes: Option<u64>) {
        self.state().limits.repository_size = bytes;
    }

    /// Sets the longest issue title the forge takes, in characters; a longer one is refused.
    pub fn set_title_limit(&self, characters: Option<u64>) {
        self.state().limits.title = characters;
    }

    /// Opens an issue on `owner/name` by the user `author`, dated by the clock, and returns
    /// its number.
    pub fn open_issue(
        &self,
        owner: &str,
        name: &str,
        author: &str,
        title: &str,
        body: Option<&str>,
    ) -> u64 {
        let now = self.now();
        let mut state = self.state();
        let author = state
            .namespaces
            .get(author)
            .map(|namespace| api::User {
                id: namespace.id,
                login: namespace.login.clone(),
            })
            .unwrap_or_else(|| panic!("no user {author:?}"));
        let author = Some(author);
        let repository = state.repository_id(owner, name);
        let create = api::CreateIssue {
            title: title.to_string(),
            body: body.map(str::to_string),
            state: IssueState::Open,
        };
        state.create_issue(repository, author, create, now).number
    }

    /// Changes the issue `number` of `owner/name`, which moves its update date to the clock's
    /// time.
    pub fn edit_issue(
        &self,
        owner: &str,
        name: &str,
        number: u64,
        edit: impl FnOnce(&mut api::Issue),
    ) {
        let now = self.now();
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        let issue = state
            .issues
            .get_mut(&repository)
            .and_then(|issues| issues.get_mut(&number))
            .unwrap_or_else(|| panic!("no issue {owner}/{name}#{number}"));
        edit(issue);
        issue.updated_at = now;
    }

    /// Sets how many issues a listing serves per page.
    pub fn set_issue_page_size(&self, issues: usize) {
        assert!(issues > 0, "a page holds at least one issue");
        self.state().issue_page_size = issues;
    }

    /// Cuts off the next `count` listings of `owner/name`'s issues after their first page:
    /// the next page answers `404`, as a page gone mid-pagination does.
    pub fn cut_off_issue_listings(&self, owner: &str, name: &str, count: usize) {
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        *state.cut_off_listings.entry(repository).or_default() += count;
    }

    /// Serves the issue `number` of `owner/name` without its author, in listings and on its
    /// own, until set readable again: an issue a source can't read whole.
    pub fn set_issue_unreadable(&self, owner: &str, name: &str, number: u64, unreadable: bool) {
        let mut state = self.state();
        let key = (state.repository_id(owner, name), number);
        if unreadable {
            state.unreadable_issues.insert(key);
        } else {
            state.unreadable_issues.remove(&key);
        }
    }

    /// Refuses the next `count` issue creates on `owner/name` with `422`.
    pub fn refuse_issue_creates(&self, owner: &str, name: &str, count: usize) {
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        *state.refused_creates.entry(repository).or_default() += count;
    }

    /// Deletes the issue `number` of `owner/name`; its number is never given again.
    pub fn delete_issue(&self, owner: &str, name: &str, number: u64) {
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        let removed = state
            .issues
            .get_mut(&repository)
            .and_then(|issues| issues.remove(&number));
        assert!(removed.is_some(), "no issue {owner}/{name}#{number}");
        let next = state.next_numbers.entry(repository).or_default();
        *next = (*next).max(number + 1);
    }

    /// The issues of `owner/name`, by number.
    pub fn issues(&self, owner: &str, name: &str) -> Vec<api::Issue> {
        let state = self.state();
        let repository = state.repository_id(owner, name);
        state
            .issues
            .get(&repository)
            .map(|issues| issues.values().cloned().collect())
            .unwrap_or_default()
    }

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

    /// The time on the forge's clock, which dates the repositories it creates and the
    /// pushes it receives.
    fn now(&self) -> Timestamp {
        (self.shared.clock)()
    }

    /// The repository `owner/name`, as the forge holds it.
    pub fn get(&self, owner: &str, name: &str) -> Option<api::Repository> {
        self.state()
            .repositories
            .get(&(owner.to_string(), name.to_string()))
            .cloned()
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

    /// Creates a repository, its bare repository first.
    fn create(
        &self,
        owner: &str,
        create: &api::CreateRepository,
    ) -> Result<api::Repository, StatusCode> {
        if !valid_name(&create.name) {
            return Err(StatusCode::UNPROCESSABLE_ENTITY);
        }
        let key = (owner.to_string(), create.name.clone());
        let now = self.now();
        let mut state = self.state();
        if !state.namespaces.contains_key(owner) {
            return Err(StatusCode::NOT_FOUND);
        }
        if state.repositories.contains_key(&key) {
            return Err(StatusCode::CONFLICT);
        }
        let path = self.path(owner, &create.name);
        let branch = create.default_branch.as_deref().unwrap_or("main");
        let output = std::process::Command::new("git")
            .args(["init", "--quiet", "--bare"])
            .arg(format!("--object-format={}", create.object_format.as_str()))
            .arg(format!("--initial-branch={branch}"))
            .arg(&path)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        if !output.status.success() {
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
        let repository = api::Repository {
            id: state.next_id(),
            owner: owner.to_string(),
            name: create.name.clone(),
            visibility: if create.private {
                Visibility::Private
            } else {
                Visibility::Public
            },
            archived: false,
            object_format: create.object_format,
            default_branch: Some(branch.to_string()),
            description: None,
            created_at: now,
            pushed_at: None,
            features_off: false,
            website: None,
            issue_count: 0,
            issues_updated_at: None,
        };
        state.repositories.insert(key, repository.clone());
        Ok(repository)
    }

    fn router(&self) -> Router {
        Router::new()
            .route("/api/account", get(account))
            .route("/api/limits", get(limits))
            .route("/api/namespaces/{login}", get(namespace))
            .route(
                "/api/namespaces/{login}/repositories",
                get(repositories).post(create),
            )
            .route("/api/repositories/{owner}/{name}", patch(edit))
            .route(
                "/api/repositories/{owner}/{name}/issues",
                get(list_issues).post(create_issue),
            )
            .route(
                "/api/repositories/{owner}/{name}/issues/{number}",
                get(get_issue).patch(edit_issue),
            )
            .fallback(git)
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

    /// A repository as the API answers it: with its issues' count and newest update.
    fn listed(&self, repository: &api::Repository) -> api::Repository {
        let issues = self.issues.get(&repository.id);
        api::Repository {
            issue_count: issues.map_or(0, |issues| issues.len() as u64),
            issues_updated_at: issues
                .and_then(|issues| issues.values().map(|issue| issue.updated_at).max()),
            ..repository.clone()
        }
    }

    /// An issue as the API serves it: without its author when a test made it unreadable.
    fn served(&self, repository: u64, issue: &api::Issue) -> api::Issue {
        let mut served = issue.clone();
        if self.unreadable_issues.contains(&(repository, issue.number)) {
            served.author = None;
        }
        served
    }

    fn create_issue(
        &mut self,
        repository: u64,
        author: Option<api::User>,
        create: api::CreateIssue,
        now: Timestamp,
    ) -> api::Issue {
        let id = self.next_id();
        let next_number = self.next_numbers.get(&repository).copied().unwrap_or(1);
        let issues = self.issues.entry(repository).or_default();
        let after_last = issues.keys().next_back().map_or(1, |last| last + 1);
        let number = after_last.max(next_number);
        let issue = api::Issue {
            id,
            number,
            title: create.title,
            body: create.body,
            author,
            state: create.state,
            created_at: now,
            updated_at: now,
            closed_at: (create.state == IssueState::Closed).then_some(now),
        };
        issues.insert(number, issue.clone());
        self.next_numbers.insert(repository, number + 1);
        issue
    }
}

/// A name the forge takes: letters, digits, `.`, `-` and `_`, never `.` or `..` alone, and
/// not ending in `.git`.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.ends_with(".git")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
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
    match answer {
        None => next.run(request).await,
        Some(Answer::RateLimited { retry_after }) => (
            StatusCode::TOO_MANY_REQUESTS,
            [(http::header::RETRY_AFTER, retry_after.to_string())],
        )
            .into_response(),
        Some(Answer::Unavailable(status)) => StatusCode::from_u16(status)
            .unwrap_or(StatusCode::SERVICE_UNAVAILABLE)
            .into_response(),
    }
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

async fn repositories(
    State(forge): State<Forge>,
    Segments(login): Segments<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authenticated(&forge, &headers) {
        return response;
    }
    let state = forge.state();
    let Some(namespace) = state.namespace(&login) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let repositories = state
        .repositories
        .values()
        .filter(|repository| repository.owner == login)
        .map(|repository| state.listed(repository))
        .collect();
    Json(api::Repositories {
        namespace,
        repositories,
    })
    .into_response()
}

/// Creates a repository. Any account may create one in an organization; a user's
/// personal namespace takes only that user's own.
async fn create(
    State(forge): State<Forge>,
    Segments(login): Segments<String>,
    headers: HeaderMap,
    Json(create): Json<api::CreateRepository>,
) -> Response {
    let account = match authenticated(&forge, &headers) {
        Ok(account) => account,
        Err(response) => return response,
    };
    let Some(namespace) = forge.state().namespace(&login) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if namespace.kind == NamespaceKind::User && namespace.id != account.id {
        return StatusCode::FORBIDDEN.into_response();
    }
    match forge.create(&login, &create) {
        Ok(repository) => (StatusCode::CREATED, Json(repository)).into_response(),
        Err(status) => status.into_response(),
    }
}

async fn edit(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    headers: HeaderMap,
    Json(edit): Json<api::EditRepository>,
) -> Response {
    if let Err(response) = authenticated(&forge, &headers) {
        return response;
    }
    let mut state = forge.state();
    let Some(repository) = state.repositories.get_mut(&(owner, name)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(features_off) = edit.features_off {
        repository.features_off = features_off;
    }
    if let Some(website) = edit.website {
        repository.website = (website.chars().count() <= api::WEBSITE_LIMIT).then_some(website);
    }
    Json(repository.clone()).into_response()
}

#[derive(serde::Deserialize)]
struct Since {
    since: Option<Timestamp>,
    page: Option<u32>,
}

/// The repository id of `owner/name` for an authenticated request, or the response.
fn issues_of(
    forge: &Forge,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
) -> Result<(api::Account, u64), Response> {
    let account = authenticated(forge, headers)?;
    let state = forge.state();
    let repository = state
        .repositories
        .get(&(owner.to_string(), name.to_string()))
        .ok_or_else(|| StatusCode::NOT_FOUND.into_response())?;
    Ok((account, repository.id))
}

async fn list_issues(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    Query(since): Query<Since>,
    headers: HeaderMap,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let mut state = forge.state();
    let page = since.page.unwrap_or(1).max(1);
    if page > 1
        && let Some(cut_offs) = state.cut_off_listings.get_mut(&repository)
        && *cut_offs > 0
    {
        *cut_offs -= 1;
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut issues: Vec<api::Issue> = state
        .issues
        .get(&repository)
        .into_iter()
        .flat_map(|issues| issues.values())
        .filter(|issue| since.since.is_none_or(|since| issue.updated_at >= since))
        .map(|issue| state.served(repository, issue))
        .collect();
    issues.sort_by_key(|issue| (issue.updated_at, issue.number));
    let size = state.issue_page_size;
    let start = (page as usize - 1) * size;
    let next_page = (issues.len() > start + size).then_some(page + 1);
    let issues = issues.into_iter().skip(start).take(size).collect();
    Json(api::IssuePage { issues, next_page }).into_response()
}

async fn create_issue(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    headers: HeaderMap,
    Json(create): Json<api::CreateIssue>,
) -> Response {
    let (account, repository) = match issues_of(&forge, &headers, &owner, &name) {
        Ok(found) => found,
        Err(response) => return response,
    };
    let now = forge.now();
    let mut state = forge.state();
    if !fits(&state.limits, &create.title) {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    if let Some(refused) = state.refused_creates.get_mut(&repository)
        && *refused > 0
    {
        *refused -= 1;
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    let author = Some(api::User {
        id: account.id,
        login: account.login,
    });
    let issue = state.create_issue(repository, author, create, now);
    (StatusCode::CREATED, Json(issue)).into_response()
}

async fn get_issue(
    State(forge): State<Forge>,
    Segments((owner, name, number)): Segments<(String, String, u64)>,
    headers: HeaderMap,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let state = forge.state();
    match state
        .issues
        .get(&repository)
        .and_then(|issues| issues.get(&number))
    {
        Some(issue) => Json(state.served(repository, issue)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn edit_issue(
    State(forge): State<Forge>,
    Segments((owner, name, number)): Segments<(String, String, u64)>,
    headers: HeaderMap,
    Json(edit): Json<api::EditIssue>,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let now = forge.now();
    let mut state = forge.state();
    if edit
        .title
        .as_ref()
        .is_some_and(|title| !fits(&state.limits, title))
    {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    let Some(issue) = state
        .issues
        .get_mut(&repository)
        .and_then(|issues| issues.get_mut(&number))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(title) = edit.title {
        issue.title = title;
    }
    if let Some(body) = edit.body {
        issue.body = Some(body);
    }
    if let Some(state) = edit.state {
        if state != issue.state {
            issue.closed_at = (state == IssueState::Closed).then_some(now);
        }
        issue.state = state;
    }
    issue.updated_at = now;
    Json(issue.clone()).into_response()
}

/// Whether a title is within the forge's limit.
fn fits(limits: &api::Limits, title: &str) -> bool {
    limits
        .title
        .is_none_or(|limit| title.chars().count() as u64 <= limit)
}

/// Git's smart HTTP under `/git/`, through `git http-backend`. A push into a user's
/// personal namespace takes only that user's own token, and moves the repository's last
/// push to the forge's time.
async fn git(State(forge): State<Forge>, request: Request) -> Response {
    let Some(path) = request.uri().path().strip_prefix("/git/") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let path = format!("/{path}");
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
    if forge.get(&owner, &name).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let push = path.ends_with("/git-receive-pack")
        || request.uri().query() == Some("service=git-receive-pack");
    if push && namespace.kind == NamespaceKind::User && namespace.id != account.id {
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
    let response = http_backend(&forge.shared.root, &path, &query, request).await;
    if receive && response.status().is_success() {
        forge.pushed(&owner, &name);
    }
    if fault == PushFault::After {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    response
}

/// `/<owner>/<name>.git/…` → `(owner, name)`.
fn repository_of(path: &str) -> Option<(String, String)> {
    let mut segments = path.trim_start_matches('/').split('/');
    let owner = segments.next()?;
    let name = segments.next()?.strip_suffix(".git")?;
    Some((owner.to_string(), name.to_string()))
}

/// Runs `git http-backend` as a CGI program on one request.
async fn http_backend(root: &Path, path: &str, query: &str, request: Request) -> Response {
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
    let child = tokio::process::Command::new("git")
        .arg("http-backend")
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
