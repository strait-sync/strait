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
//! [`repositories`], [`issues`], [`comments`], [`relations`], [`labels`], [`milestones`],
//! [`releases`] and [`assets`], with the storage they are downloaded from; [`git`] serves Git's
//! smart HTTP, and [`lfs`] Git LFS objects and the LFS server; [`refusals`] holds the writes a
//! test has it refuse, [`rendering`] what it makes of a text it shows, [`downloads`] the files
//! it serves by their links, [`workflows`] what a push runs, and [`disagreements`] the facts a
//! test has it answer otherwise.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::body::Body;
use axum::http::Method;
use bytes::Bytes;
use jiff::Timestamp;
use strait_sdk::blob::BlobBody;
use strait_sdk::model::RelationKind;
use strait_sdk::protocol::{NamespaceKind, TextLimit};
use strait_sdk::transport::{Bucket, HttpService, TransportError, hands_over};
use tower::ServiceExt;
use tower::util::BoxCloneSyncService;
use url::Url;

use crate::api;

mod accounts;
mod assets;
mod attachments;
mod capabilities;
mod carriers;
mod comments;
mod disagreements;
mod downloads;
mod git;
mod issues;
mod keys;
mod labels;
mod lfs;
mod milestones;
mod refusals;
mod relations;
mod releases;
mod rendering;
mod repositories;
mod routes;
mod search;
mod workflows;

pub use disagreements::Disagreement;
pub use workflows::{Runs, WORKFLOWS};

use routes::{authenticated, token, under_repository};

/// The forge's URL when it is reached in process: nothing ever resolves it.
const IN_PROCESS: &str = "http://fake-forge.invalid/";
/// The URL of its storage then, another origin (see [`assets`]).
const IN_PROCESS_STORAGE: &str = "http://storage.fake-forge.invalid/";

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
    /// A `4xx` status, for a read, which [`Forge::refuse_writes`] leaves alone.
    Refused(u16),
    /// `404 Not Found`, as Forgejo answers for an object in a repository the token lost.
    NotFound,
    /// Never answered, nor served: stands for a client that stopped, a crash, before the
    /// forge did anything with the request.
    Hang,
    /// Served, and never answered: a client that stopped after the forge did what it asked.
    HangAfter,
    /// Served, then answered with a `5xx` status, as by a proxy that gave up waiting.
    UnavailableAfter(u16),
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
    storage: Url,
    clock: Clock,
    state: Mutex<ForgeState>,
}

struct ForgeState {
    next_id: u64,
    namespaces: BTreeMap<String, api::Namespace>,
    /// Each token, and the login of the user it is; and when those that expire do.
    tokens: BTreeMap<String, String>,
    token_expiries: BTreeMap<String, Timestamp>,
    repositories: BTreeMap<(String, String), api::Repository>,
    /// Repositories deleted, by id, with where each was: a restore brings one back with
    /// its id, its issues and its bare repository, as GitHub restores one within 90 days.
    deleted: BTreeMap<u64, api::Repository>,
    /// The old paths of repositories transferred to another namespace, and the id each answers
    /// a redirect to, until a repository takes the path.
    redirects: BTreeMap<(String, String), u64>,
    /// Each repository's issues, by repository id and number.
    issues: BTreeMap<u64, BTreeMap<u64, api::Issue>>,
    /// Each repository's merge or pull requests, by repository id and number.
    change_requests: BTreeMap<u64, BTreeMap<u64, api::ChangeRequest>>,
    /// Each repository's comments, by repository id and comment id, which orders them as
    /// they were created.
    comments: BTreeMap<u64, BTreeMap<u64, api::Comment>>,
    /// Each repository's labels and milestones, by repository id and their own.
    labels: BTreeMap<u64, BTreeMap<u64, api::Label>>,
    milestones: BTreeMap<u64, BTreeMap<u64, api::Milestone>>,
    /// Each repository's releases with their assets, by repository id and their own; the one a
    /// test made the latest; the bytes of each asset ever uploaded, by its id; and the endings
    /// of the file names whose type is refused.
    releases: BTreeMap<u64, BTreeMap<u64, api::Release>>,
    latest_releases: BTreeMap<u64, u64>,
    asset_contents: BTreeMap<u64, Bytes>,
    refused_asset_types: assets::RefusedTypes,
    /// Each attachment ever uploaded, by its id; and the endings of the file names whose type is
    /// refused.
    attachments: BTreeMap<u64, attachments::Held>,
    refused_attachment_types: assets::RefusedTypes,
    /// The bytes a test holds for an upload in process, by their handle's id.
    held_blobs: BTreeMap<String, Bytes>,
    /// The relations between issues, by kind and the ids of the issue each goes from and to.
    relations: BTreeSet<(RelationKind, u64, u64)>,
    /// The relation changes recorded on each repository, by its id, oldest first.
    relation_changes: BTreeMap<u64, Vec<api::RelationChange>>,
    /// What the listing of repositories goes on saying of the issues of those a test hid the
    /// changes of, by their ids.
    hidden_issue_changes: BTreeMap<u64, keys::IssueSignals>,
    /// Issues a listing serves per page.
    issue_page_size: usize,
    /// The number each repository's next issue takes: a deleted issue's is never reused.
    next_numbers: BTreeMap<u64, u64>,
    /// Issue faults a test scripts, by repository id: listings cut off after their first
    /// page, and issues, and comments by their ids, served without their author.
    cut_off_listings: BTreeMap<u64, usize>,
    unreadable_issues: std::collections::BTreeSet<(u64, u64)>,
    unreadable_comments: std::collections::BTreeSet<u64>,
    /// The old places of issues transferred to another repository, by repository id and number,
    /// and the id of the issue each answers a redirect to.
    issue_redirects: BTreeMap<(u64, u64), u64>,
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
    /// Whether a label or a milestone may have the name of another of its repository, which
    /// GitLab refuses.
    unique_names: bool,
    /// Every request answers `503`, API and Git alike.
    down: bool,
    /// Repositories, by owner and name, whose API answers `401`: the token lost them.
    revoked: std::collections::BTreeSet<(String, String)>,
    /// The owners of each organization, by its login and theirs.
    owners: std::collections::BTreeSet<(String, String)>,
    accounts: accounts::Accounts,
    capabilities: capabilities::Capabilities,
    rendering: rendering::Rendering,
    /// The facts a test has the forge disagree with, and the headers it announces a route's end
    /// with.
    disagreements: BTreeSet<Disagreement>,
    deprecations: Vec<disagreements::Deprecated>,
    /// The runs of each repository's workflows, by its id.
    ran: BTreeMap<u64, workflows::Ran>,
    /// The repositories a user collaborates on and doesn't own, by its login.
    collaborations: BTreeSet<(String, (String, String))>,
    /// How many repositories a namespace may hold where a test set it, by its login.
    repository_limits: BTreeMap<String, u64>,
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
            Url::parse(IN_PROCESS_STORAGE).unwrap(),
            Box::new(clock),
        )
    }

    /// A forge served on the loopback interface, its repositories under `root`, its time
    /// read from `clock`. Needs a Tokio runtime, which serves it until the runtime stops.
    pub async fn serve(
        root: impl Into<PathBuf>,
        clock: impl Fn() -> Timestamp + Send + Sync + 'static,
    ) -> Forge {
        let (listener, url) = listener().await;
        let (storage_listener, storage) = self::listener().await;
        let forge = Forge::at(root.into(), url, storage, Box::new(clock));
        let router = forge.router();
        tokio::spawn(async move { axum::serve(listener, router).await });
        let router = forge.storage();
        tokio::spawn(async move { axum::serve(storage_listener, router).await });
        forge
    }

    fn at(root: PathBuf, url: Url, storage: Url, clock: Clock) -> Forge {
        Forge {
            shared: Arc::new(Shared {
                root,
                url,
                storage,
                clock,
                state: Mutex::new(ForgeState {
                    next_id: 1,
                    namespaces: BTreeMap::new(),
                    tokens: BTreeMap::new(),
                    token_expiries: BTreeMap::new(),
                    repositories: BTreeMap::new(),
                    deleted: BTreeMap::new(),
                    redirects: BTreeMap::new(),
                    issues: BTreeMap::new(),
                    change_requests: BTreeMap::new(),
                    comments: BTreeMap::new(),
                    labels: BTreeMap::new(),
                    milestones: BTreeMap::new(),
                    releases: BTreeMap::new(),
                    latest_releases: BTreeMap::new(),
                    asset_contents: BTreeMap::new(),
                    refused_asset_types: Default::default(),
                    attachments: BTreeMap::new(),
                    refused_attachment_types: Default::default(),
                    held_blobs: BTreeMap::new(),
                    relations: BTreeSet::new(),
                    relation_changes: BTreeMap::new(),
                    hidden_issue_changes: BTreeMap::new(),
                    issue_page_size: 100,
                    next_numbers: BTreeMap::new(),
                    cut_off_listings: BTreeMap::new(),
                    unreadable_issues: Default::default(),
                    unreadable_comments: Default::default(),
                    issue_redirects: BTreeMap::new(),
                    limits: api::Limits::default(),
                    fields: api::Fields::default(),
                    push_faults: BTreeMap::new(),
                    answers: Default::default(),
                    force_private: false,
                    force_public: false,
                    refuse_visibility: false,
                    on_api_request: None,
                    refusals: Vec::new(),
                    unique_names: false,
                    down: false,
                    revoked: Default::default(),
                    owners: Default::default(),
                    accounts: Default::default(),
                    capabilities: Default::default(),
                    rendering: Default::default(),
                    disagreements: BTreeSet::new(),
                    deprecations: Vec::new(),
                    ran: BTreeMap::new(),
                    collaborations: BTreeSet::new(),
                    repository_limits: BTreeMap::new(),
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
    /// a bearer to the forge and never to its storage, sends the bytes [`Forge::hold_blob`]
    /// holds where a request's body names them, and answers a `5xx` as `unavailable`, but for
    /// one the request pins as refusing its body or a `500` it is to check, as the engine does.
    pub fn transport(&self, token: &str) -> HttpService {
        let forge = self.clone();
        let authorization = format!("Bearer {token}");
        BoxCloneSyncService::new(tower::service_fn(move |request: http::Request<Bytes>| {
            let forge = forge.clone();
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
                let (mut parts, mut body) = request.into_parts();
                let to = Url::parse(&parts.uri.to_string());
                let to_storage = to.is_ok_and(|to| to.origin() == forge.shared.storage.origin());
                let router = if to_storage {
                    forge.storage()
                } else {
                    parts.headers.insert(
                        http::header::AUTHORIZATION,
                        authorization.parse().expect("a token is a header value"),
                    );
                    forge.router()
                };
                if let Some(upload) = parts.extensions.get::<BlobBody>() {
                    let held = forge.state().held_blobs.get(&upload.blob.id).cloned();
                    let held = held.ok_or_else(|| {
                        TransportError::Invalid("the request names no blob the test holds".into())
                    })?;
                    body = [&upload.before, &held, &upload.after]
                        .map(|part| &part[..])
                        .concat()
                        .into();
                }
                let extensions = parts.extensions.clone();
                let response = router
                    .oneshot(http::Request::from_parts(parts, Body::from(body)))
                    .await
                    .unwrap_or_else(|never| match never {});
                if !hands_over(&extensions, response.status()) {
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

    /// Has the forge say when a token expires, or that it doesn't.
    pub fn set_token_expiry(&self, token: &str, expires_at: Option<Timestamp>) {
        let mut state = self.state();
        match expires_at {
            Some(at) => state.token_expiries.insert(token.to_string(), at),
            None => state.token_expiries.remove(token),
        };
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

    /// Has the forge answer a create past a repository limit a bare `500`, as Forgejo does, or
    /// say again that the namespace is full.
    pub fn fail_past_repository_limits(&self, fail: bool) {
        self.state().limits.fail_past_repositories = fail;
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

    /// Sets the longest title of an issue or a release the forge takes; a longer one is refused.
    pub fn set_title_limit(&self, limit: Option<TextLimit>) {
        self.state().limits.title = limit;
    }

    /// Keeps a title longer than that cut from now on, saying nothing of it, as Forgejo does.
    pub fn cut_titles(&self) {
        self.state().limits.titles_cut = true;
    }

    /// Sets the longest milestone title, label name and label description the forge's database
    /// takes; a longer one is answered a bare `500`, as Forgejo's on PostgreSQL.
    pub fn set_column_limit(&self, limit: Option<usize>) {
        self.state().limits.column = limit;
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
    /// comments, labels, milestones or releases, which Forgejo answers `423`.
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
        let (state, token) = (self.state(), token?);
        let login = state.tokens.get(token)?;
        Some(api::Account {
            id: state.namespaces[login].id,
            login: login.clone(),
            expires_at: state.token_expiries.get(token).copied(),
        })
    }
}

/// A free port of the loopback interface, and its base URL.
async fn listener() -> (tokio::net::TcpListener, Url) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback port is free");
    let address = listener.local_addr().unwrap();
    let url = Url::parse(&format!("http://{address}/")).unwrap();
    (listener, url)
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
