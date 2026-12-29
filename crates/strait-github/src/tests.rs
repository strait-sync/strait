// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Offline tests against recorded responses, replayed through a fake engine transport.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::BodyExt;
use strait_sdk::model::{ObjectFormat, ObjectKind, Visibility};
use strait_sdk::protocol::{
    Account, Cursor, Known, Namespace, NamespaceKind, Outcome, Presentation, ProbedNamespace,
    RepositoryPath, Side, Unreadable,
};
use strait_sdk::testing::start;
use strait_sdk::transport::Held;
use strait_sdk::transport::{Bucket, Cost, HttpService, Meter, TransportError};
use strait_sdk::{Connector, ConnectorContext};
use tower::service_fn;
use tower::util::BoxCloneSyncService;
use url::Url;

use super::*;

const PAGE_1: &str = include_str!("../tests/fixtures/sweep-page-1.json");
const PAGE_2: &str = include_str!("../tests/fixtures/sweep-page-2.json");
const NOT_FOUND: &str = include_str!("../tests/fixtures/organization-not-found.json");
const ORG_REPOS: &str = include_str!("../tests/fixtures/org-repos-page.json");
const USER_SWEEP: &str = include_str!("../tests/fixtures/user-sweep.json");
const PROBE_USER: &str = include_str!("../tests/fixtures/probe-user.json");
const PROBE_ORGANIZATION: &str = include_str!("../tests/fixtures/probe-organization.json");
const PROBE_UNKNOWN: &str = include_str!("../tests/fixtures/probe-unknown.json");
const PROBE_WITH_RATE_LIMIT: &str = include_str!("../tests/fixtures/probe-with-rate-limit.json");
const SECONDARY_LIMIT: &str = include_str!("../tests/fixtures/secondary-limit.json");
const FORBIDDEN: &str = include_str!("../tests/fixtures/forbidden.json");

fn org(login: &str) -> Namespace {
    Namespace {
        kind: NamespaceKind::Organization,
        login: login.into(),
    }
}

fn user(login: &str) -> Namespace {
    Namespace {
        kind: NamespaceKind::User,
        login: login.into(),
    }
}

/// A request as the fake transport saw it, with its bucket.
type Seen = (Request<Bytes>, Option<Bucket>);

/// A cost the connector reported, with the bucket of the request it was for.
type Reported = (Option<Bucket>, Cost);

/// A request's method, URI, bucket and headers.
type Summary = (String, String, Option<Bucket>, http::HeaderMap);

/// A fake engine transport: answers scripted responses in order, each with a meter as the
/// engine sets one, and records each request with its bucket and each cost reported.
#[derive(Clone, Default)]
struct Replay {
    responses: Arc<Mutex<VecDeque<Response<Bytes>>>>,
    requests: Arc<Mutex<Vec<Seen>>>,
    reports: Arc<Mutex<Vec<Reported>>>,
}

impl Replay {
    fn new(responses: impl IntoIterator<Item = Response<Bytes>>) -> Self {
        Replay {
            responses: Arc::new(Mutex::new(responses.into_iter().collect())),
            ..Replay::default()
        }
    }

    fn service(&self) -> HttpService {
        let replay = self.clone();
        BoxCloneSyncService::new(service_fn(move |request: Request<Bytes>| {
            let replay = replay.clone();
            async move {
                let bucket = request.extensions().get::<Bucket>().copied();
                let note = request.extensions().get::<Held>().cloned();
                replay.requests.lock().unwrap().push((request, bucket));
                let mut response = replay
                    .responses
                    .lock()
                    .unwrap()
                    .pop_front()
                    .ok_or(TransportError::Unavailable)?;
                // A scripted answer is held back first as long as its `x-replay-held-ms`
                // says, as the engine's pacing holds a request back, and says so; then it
                // takes as long as its `x-replay-delay-ms` says, on the test's clock.
                if let Some(held) = response.headers_mut().remove("x-replay-held-ms") {
                    let held =
                        std::time::Duration::from_millis(held.to_str().unwrap().parse().unwrap());
                    tokio::time::sleep(held).await;
                    if let Some(note) = &note {
                        note.record(held);
                    }
                }
                if let Some(delay) = response.headers_mut().remove("x-replay-delay-ms") {
                    let millis = delay.to_str().unwrap().parse().unwrap();
                    tokio::time::sleep(std::time::Duration::from_millis(millis)).await;
                }
                // The engine's transport answers a 5xx, a timed-out query's among them, as
                // `unavailable` (PROTO-27).
                if response.status().is_server_error() {
                    return Err(TransportError::Unavailable);
                }
                let reports = replay.reports.clone();
                response.extensions_mut().insert(Meter::new(move |cost| {
                    reports.lock().unwrap().push((bucket, cost));
                }));
                Ok(response)
            }
        }))
    }

    fn reports(&self) -> Vec<Reported> {
        self.reports.lock().unwrap().clone()
    }

    fn requests(&self) -> Vec<Summary> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|(request, bucket)| {
                (
                    request.method().to_string(),
                    request.uri().to_string(),
                    *bucket,
                    request.headers().clone(),
                )
            })
            .collect()
    }
}

/// The server's time on every recorded answer, unless a test gives another (GH-41).
const DATE: &str = "Tue, 01 Dec 2026 08:00:00 GMT";

fn ok(body: &str) -> Response<Bytes> {
    dated(body, DATE)
}

/// An answer the server sent at `date`, an HTTP date.
fn dated(body: &str, date: &str) -> Response<Bytes> {
    Response::builder()
        .header(http::header::DATE, date)
        .body(Bytes::from(body.to_string()))
        .unwrap()
}

/// The collection listing's answer for repositories by `databaseId`, each with its first
/// labels' `updatedAt` and no releases (GH-15).
fn collections_of(repositories: &[(u64, &[&str])]) -> String {
    let nodes: Vec<_> = repositories
        .iter()
        .map(|(id, labels)| {
            serde_json::json!({
                "databaseId": id,
                "labels": {
                    "pageInfo": { "hasNextPage": false, "endCursor": null },
                    "nodes": labels.iter().map(|at| serde_json::json!({ "updatedAt": at })).collect::<Vec<_>>(),
                },
                "releases": {
                    "totalCount": 0,
                    "pageInfo": { "hasNextPage": false, "endCursor": null },
                    "nodes": [],
                },
            })
        })
        .collect();
    serde_json::json!({ "data": { "nodes": nodes } }).to_string()
}

/// The collection listing of the recorded sweep's widgets (4242), whose labels were last
/// edited when they were created, and gadgets (4343), which has none.
fn collections() -> Response<Bytes> {
    ok(&collections_of(&[
        (4242, &["2024-03-04T05:06:08Z"]),
        (4343, &[]),
    ]))
}

fn status(status: StatusCode) -> Response<Bytes> {
    Response::builder()
        .status(status)
        .body(Bytes::new())
        .unwrap()
}

fn connector(replay: &Replay, url: &str) -> Arc<dyn Connector> {
    connector_with(replay, url, "github-pat")
}

fn connector_with(replay: &Replay, url: &str, credential_kind: &str) -> Arc<dyn Connector> {
    start(GitHub::new, context(replay, url, credential_kind))
}

/// In process whatever serves the others: for a test that pauses the clock the connector waits
/// by.
fn connector_here(replay: &Replay, url: &str) -> GitHub {
    GitHub::new(context(replay, url, "github-pat"))
}

fn context(replay: &Replay, url: &str, credential_kind: &str) -> ConnectorContext {
    ConnectorContext {
        instance: "gh".into(),
        url: Url::parse(url).unwrap(),
        credential: "test".into(),
        credential_kind: credential_kind.into(),
        engine: Default::default(),
        transport: replay.service(),
    }
}

#[tokio::test]
async fn the_sweep_reads_every_page_into_snapshots_keyed_by_id() {
    let replay = Replay::new([ok(PAGE_1), ok(PAGE_2), collections()]);
    let github = connector(&replay, "https://github.com");

    let detection = github
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap();

    let names: Vec<_> = detection
        .repositories
        .iter()
        .map(|swept| swept.repository.name.as_str())
        .collect();
    // The repository with a visibility the model can't express isn't emitted.
    assert_eq!(names, ["widgets", "gadgets"]);

    let widgets = &detection.repositories[0];
    assert_eq!(widgets.repository.origin.instance, "gh");
    assert_eq!(widgets.repository.origin.key, "4242");
    assert_eq!(widgets.repository.owner, "acme");
    assert_eq!(widgets.repository.visibility, Visibility::Private);
    assert_eq!(widgets.repository.default_branch.as_deref(), Some("main"));
    assert_eq!(widgets.repository.topics, ["rust", "sync"]);
    assert_eq!(widgets.repository.homepage, None);
    assert_eq!(widgets.repository.object_format, ObjectFormat::Sha1);
    assert_eq!(
        widgets.repository.created_at.to_string(),
        "2024-03-04T05:06:07Z"
    );
    assert!(widgets.refs_moved, "a repository the cursor doesn't know");
    // `diskUsage` is in kilobytes: its 1,024 bytes each (GIT-26).
    assert_eq!(widgets.size, Some(2048 * 1024));

    let gadgets = &detection.repositories[1];
    assert_eq!(gadgets.repository.visibility, Visibility::Internal);
    assert!(gadgets.repository.archived && gadgets.repository.template);
    assert_eq!(gadgets.repository.fork_of.as_ref().unwrap().key, "99");
    assert_eq!(gadgets.repository.default_branch, None);
    assert_eq!(gadgets.pushed_at, None);
    assert_eq!(gadgets.size, None, "a size GitHub didn't report");

    // Two sweep pages, then one collection listing (GH-15).
    let requests = replay.requests();
    assert_eq!(requests.len(), 3);
    for (method, uri, bucket, headers) in &requests {
        assert_eq!(method, "POST");
        assert_eq!(uri, "https://api.github.com/graphql");
        assert_eq!(*bucket, Some(GRAPHQL));
        assert_eq!(headers["x-github-next-global-id"], "1");
        assert!(!headers.contains_key(http::header::AUTHORIZATION));
    }
}

#[tokio::test]
async fn the_second_page_is_asked_after_the_first_pages_cursor() {
    let replay = Replay::new([ok(PAGE_1), ok(PAGE_2), collections()]);
    let github = connector(&replay, "https://github.com");
    github
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap();

    let bodies: Vec<serde_json::Value> = replay
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|(request, _)| serde_json::from_slice(request.body()).unwrap())
        .collect();
    assert_eq!(bodies[0]["variables"]["login"], "acme");
    assert_eq!(bodies[0]["variables"]["after"], serde_json::Value::Null);
    assert_eq!(bodies[1]["variables"]["after"], "Y3Vyc29yOjE=");
}

#[tokio::test]
async fn only_a_moved_pushed_at_reports_refs_moved() {
    let replay = Replay::new([
        ok(PAGE_1),
        ok(PAGE_2),
        collections(),
        ok(PAGE_1),
        ok(PAGE_2),
        collections(),
    ]);
    let github = connector(&replay, "https://github.com");
    let first = github
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap();

    let second = github
        .detect(&org("acme"), Some(&first.cursor), &Known::default())
        .await
        .unwrap();
    assert!(second.repositories.iter().all(|swept| !swept.refs_moved));

    let moved = PAGE_1.replace("2026-12-01T10:00:00Z", "2026-12-02T08:00:00Z");
    let replay = Replay::new([ok(&moved), ok(PAGE_2), collections()]);
    let github = connector(&replay, "https://github.com");
    let third = github
        .detect(&org("acme"), Some(&second.cursor), &Known::default())
        .await
        .unwrap();
    let moved: Vec<_> = third
        .repositories
        .iter()
        .map(|swept| (swept.repository.name.as_str(), swept.refs_moved))
        .collect();
    assert_eq!(moved, [("widgets", true), ("gadgets", false)]);
}

#[tokio::test]
async fn the_cursor_holds_positions_only() {
    let replay = Replay::new([ok(PAGE_1), ok(PAGE_2), collections()]);
    let github = connector(&replay, "https://github.com");
    let detection = github
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap();
    let blob = detection.cursor.0;
    for text in ["acme", "widgets", "gadgets", "Widgets for everyone", "rust"] {
        assert!(!blob.contains(text), "the cursor holds {text:?}: {blob}");
    }
}

#[tokio::test]
async fn an_unknown_cursor_version_is_cursor_unusable() {
    let replay = Replay::new([]);
    let github = connector(&replay, "https://github.com");
    let cursor = Cursor(r#"{"version":99,"repositories":{}}"#.to_string());
    let outcome = github
        .detect(&org("acme"), Some(&cursor), &Known::default())
        .await
        .unwrap_err();
    assert_eq!(outcome, Outcome::CursorUnusable);
    assert!(replay.requests().is_empty());
}

#[tokio::test]
async fn an_unknown_organization_is_not_found() {
    let replay = Replay::new([ok(NOT_FOUND)]);
    let github = connector(&replay, "https://github.com");
    let outcome = github
        .detect(&org("nobody"), None, &Known::default())
        .await
        .unwrap_err();
    assert_eq!(outcome, Outcome::NotFound);
}

#[tokio::test]
async fn a_429_is_sent_once_and_reported_rate_limited() {
    let response = Response::builder()
        .status(StatusCode::TOO_MANY_REQUESTS)
        .header("retry-after", "30")
        .body(Bytes::new())
        .unwrap();
    let replay = Replay::new([response]);
    let github = connector(&replay, "https://github.com");
    let outcome = github
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap_err();
    assert_eq!(
        outcome,
        Outcome::RateLimited {
            retry_after: Some(30)
        }
    );
    assert_eq!(replay.requests().len(), 1, "nobody but the engine retries");
}

#[tokio::test]
async fn the_engines_unavailable_reaches_the_engine_unchanged() {
    // The replay has no answer, so its transport fails as the engine's does on a 5xx.
    let replay = Replay::new([]);
    let github = connector(&replay, "https://github.com");
    let outcome = github
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap_err();
    assert_eq!(outcome, Outcome::Unavailable);
}

#[tokio::test]
async fn octocrab_reads_a_listing_whole_across_absolute_and_relative_links() {
    let page = |link: Option<&str>| {
        let mut response = Response::builder();
        if let Some(link) = link {
            response = response.header("link", link);
        }
        response.body(Bytes::from(ORG_REPOS)).unwrap()
    };
    let replay = Replay::new([
        page(Some(
            r#"<https://api.github.com/organizations/1/repos?page=2>; rel="next""#,
        )),
        page(Some(r#"</organizations/1/repos?page=3>; rel="next""#)),
        page(None),
    ]);
    let github = connector_here(&replay, "https://github.com");

    let first = github
        .client
        .octocrab
        .orgs("acme")
        .list_repos()
        .send()
        .await
        .unwrap();
    let all = github.client.octocrab.all_pages(first).await.unwrap();

    assert_eq!(all.len(), 3);
    let uris: Vec<_> = replay
        .requests()
        .into_iter()
        .map(|(_, uri, bucket, _)| {
            assert_eq!(bucket, Some(REST));
            uri
        })
        .collect();
    assert_eq!(
        uris,
        [
            // octocrab adds an empty query to a listing with no parameters.
            "https://api.github.com/orgs/acme/repos?",
            "https://api.github.com/organizations/1/repos?page=2",
            "https://api.github.com/organizations/1/repos?page=3",
        ]
    );
}

#[tokio::test]
async fn a_304_reaches_the_connector_as_a_304() {
    let replay = Replay::new([status(StatusCode::NOT_MODIFIED)]);
    let github = connector_here(&replay, "https://github.com");
    let response = github
        .client
        .octocrab
        ._get("/repos/acme/widgets/issues/events")
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert!(body.is_empty());
}

#[test]
fn git_remotes_and_pages_encode_each_name_in_its_segment() {
    let endpoints = Endpoints::for_instance(&Url::parse("https://github.com").unwrap());
    let path = RepositoryPath {
        owner: "a&b".into(),
        name: "x#y/z é".into(),
    };
    assert_eq!(
        endpoints.git_remote(&path).as_str(),
        "https://github.com/a&b/x%23y%2Fz%20%C3%A9.git"
    );
    assert_eq!(
        endpoints.repository_page(&path).as_str(),
        "https://github.com/a&b/x%23y%2Fz%20%C3%A9"
    );
}

#[tokio::test]
async fn the_git_remote_presents_basic_auth_as_x_access_token() {
    let github = connector(&Replay::new([]), "https://github.com");
    let path = RepositoryPath {
        owner: "acme".into(),
        name: "widgets".into(),
    };
    let remote = github.git_remote(&path, Side::Source).await.unwrap();
    assert_eq!(remote.url.as_str(), "https://github.com/acme/widgets.git");
    assert_eq!(
        remote.presentation,
        Presentation::Basic {
            username: "x-access-token".into()
        }
    );
    assert!(github.git_remote(&path, Side::Destination).await.is_err());
}

#[test]
fn another_base_url_takes_the_enterprise_layout() {
    let endpoints = Endpoints::for_instance(&Url::parse("http://127.0.0.1:8080").unwrap());
    assert_eq!(endpoints.api.as_str(), "http://127.0.0.1:8080/api/v3/");
    assert_eq!(
        endpoints.graphql.as_str(),
        "http://127.0.0.1:8080/api/graphql"
    );
    assert_eq!(endpoints.web.as_str(), "http://127.0.0.1:8080/");
}

#[tokio::test]
async fn relative_requests_resolve_under_an_api_root_with_a_path() {
    let replay = Replay::new([ok(ORG_REPOS)]);
    let github = connector_here(&replay, "http://127.0.0.1:8080");
    github
        .client
        .octocrab
        .orgs("acme")
        .list_repos()
        .send()
        .await
        .unwrap();
    assert_eq!(
        replay.requests()[0].1,
        "http://127.0.0.1:8080/api/v3/orgs/acme/repos?"
    );
}

#[test]
fn the_manifest_names_its_buckets_and_its_two_credential_kinds() {
    let manifest = manifest();
    assert_eq!(manifest.id, "github");
    assert_eq!(manifest.buckets, ["rest", "graphql", "search", "git"]);
    assert_eq!(
        manifest.credential_kind("github-pat").unwrap().presentation,
        Presentation::Bearer
    );
    assert_eq!(
        manifest.credential_kind("github-app").unwrap().presentation,
        Presentation::TokenExchange {
            path: "/app/installations/{installation_id}/access_tokens".into(),
            token_field: "token".into(),
            expires_field: "expires_at".into(),
        }
    );
    assert_eq!(manifest.credential_kinds.len(), 2);
}

#[test]
fn an_undecodable_sweep_is_unreadable_and_never_quotes_the_forge() {
    let body = br#"{"data":{"namespace":{"databaseId":1,"id":"O","repositories":{"pageInfo":"forge words"}}}}"#;
    let Err(outcome) = crate::sweep::parse_page(body) else {
        panic!("an outcome");
    };
    assert!(
        matches!(
            outcome,
            Outcome::UnreadableResponse {
                unreadable: Unreadable::Body { line: 1, .. }
            }
        ),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn a_status_it_has_no_meaning_for_is_unreadable() {
    let replay = Replay::new([status(StatusCode::IM_A_TEAPOT)]);
    let outcome = connector(&replay, "https://github.com")
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap_err();
    assert_eq!(outcome, Outcome::from(Unreadable::Status { status: 418 }));
}

/// The GraphQL query a request sent.
fn query(request: &Request<Bytes>) -> String {
    let body: serde_json::Value = serde_json::from_slice(request.body()).unwrap();
    body["query"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn a_user_source_sweeps_user_login_over_the_repositories_it_owns() {
    let replay = Replay::new([ok(USER_SWEEP), ok(&collections_of(&[(5151, &[])]))]);
    let github = connector(&replay, "https://github.com");
    let detection = github
        .detect(&user("ada"), None, &Known::default())
        .await
        .unwrap();
    assert_eq!(detection.namespace_id, 583231);

    // The collaborator's repository answered here, as if GitHub ignored the affiliation,
    // is never returned: its owner isn't the namespace.
    let names: Vec<_> = detection
        .repositories
        .iter()
        .map(|swept| {
            (
                swept.repository.name.as_str(),
                swept.repository.owner.as_str(),
            )
        })
        .collect();
    assert_eq!(names, [("dotfiles", "ada")]);

    let sent = query(&replay.requests.lock().unwrap()[0].0);
    assert!(sent.contains("namespace: user(login: $login)"), "{sent}");
    assert!(!sent.contains("organization("), "{sent}");
    assert!(sent.contains("ownerAffiliations: [OWNER]"), "{sent}");
}

#[tokio::test]
async fn an_organization_source_asks_only_for_the_repositories_it_owns_too() {
    let replay = Replay::new([ok(PAGE_1), ok(PAGE_2), collections()]);
    let github = connector(&replay, "https://github.com");
    let detection = github
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap();
    assert_eq!(detection.namespace_id, 1001);
    for (request, _) in replay.requests.lock().unwrap().iter().take(2) {
        let sent = query(request);
        assert!(
            sent.contains("namespace: organization(login: $login)"),
            "{sent}"
        );
        assert!(sent.contains("ownerAffiliations: [OWNER]"), "{sent}");
    }
}

#[tokio::test]
async fn a_namespace_that_changes_between_two_pages_is_incomplete() {
    let other = PAGE_2.replace("\"databaseId\": 1001", "\"databaseId\": 1002");
    let replay = Replay::new([ok(PAGE_1), ok(&other)]);
    let outcome = connector(&replay, "https://github.com")
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap_err();
    assert!(matches!(outcome, Outcome::Incomplete { .. }), "{outcome:?}");
}

#[tokio::test]
async fn the_probe_reports_the_viewer_and_the_namespace_with_its_kind_and_ids() {
    let replay = Replay::new([ok(PROBE_USER)]);
    let github = connector(&replay, "https://github.com");
    let probe = github.probe(&user("ada")).await.unwrap();
    assert_eq!(
        probe.account,
        Account {
            id: 583231,
            login: "ada".into()
        }
    );
    assert_eq!(
        probe.namespace,
        Some(ProbedNamespace {
            kind: NamespaceKind::User,
            login: "ada".into(),
            id: 583231,
            node_id: Some("U_kgDOAAjmPw".into()),
        })
    );

    // GH-24: the reconciliation pass runs whatever the instance tolerates (ENG-11).
    assert_eq!(probe.keys_only, Some(true));

    let requests = replay.requests.lock().unwrap();
    let (request, bucket) = &requests[0];
    assert_eq!(*bucket, Some(GRAPHQL));
    assert_eq!(request.headers()["x-github-next-global-id"], "1");
    let body: serde_json::Value = serde_json::from_slice(request.body()).unwrap();
    assert_eq!(body["variables"]["login"], "ada");
    let sent = body["query"].as_str().unwrap();
    assert!(sent.contains("viewer { databaseId login }"), "{sent}");
    assert!(sent.contains("repositoryOwner(login: $login)"), "{sent}");
}

#[tokio::test]
async fn the_probe_declares_the_fields_it_reads() {
    let replay = Replay::new([ok(PROBE_ORGANIZATION)]);
    let probe = connector(&replay, "https://api.github.com/")
        .probe(&org("acme"))
        .await
        .unwrap();
    let readable: Vec<_> = probe
        .readable
        .iter()
        .map(|readable| (readable.kind, readable.fields.clone()))
        .collect();
    // Every field of the model's issue, comment, label, milestone, release and asset it reads
    // (GH-30, GH-31, GH-33, GH-34).
    let issue = [
        "number",
        "title",
        "body",
        "author",
        "state",
        "close_reason",
        "closed_by",
        "created_at",
        "updated_at",
        "closed_at",
        "locked",
        "lock_reason",
        "assignees",
        "labels",
        "milestone",
        "issue_type",
        "reactions",
    ];
    let comment = [
        "body",
        "author",
        "created_at",
        "updated_at",
        "minimized",
        "reactions",
    ];
    assert_eq!(
        readable,
        [
            (
                ObjectKind::Issue,
                issue.iter().map(|field| field.to_string()).collect()
            ),
            (
                ObjectKind::Comment,
                comment.iter().map(|field| field.to_string()).collect()
            ),
            (
                ObjectKind::Label,
                ["name", "color", "description"].map(String::from).to_vec()
            ),
            (
                ObjectKind::Milestone,
                [
                    "number",
                    "title",
                    "description",
                    "state",
                    "due",
                    "created_at",
                    "updated_at",
                    "closed_at"
                ]
                .map(String::from)
                .to_vec()
            ),
            (
                ObjectKind::Release,
                [
                    "tag",
                    "name",
                    "body",
                    "author",
                    "draft",
                    "prerelease",
                    "latest",
                    "published_at",
                    "assets"
                ]
                .map(String::from)
                .to_vec()
            ),
            (
                ObjectKind::Asset,
                [
                    "kind",
                    "name",
                    "label",
                    "content_type",
                    "size",
                    "digest",
                    "created_at"
                ]
                .map(String::from)
                .to_vec()
            ),
        ]
    );
}

#[tokio::test]
async fn the_probe_reports_an_organization_named_as_a_user_for_the_engine_to_refuse() {
    let replay = Replay::new([ok(PROBE_ORGANIZATION)]);
    let probe = connector(&replay, "https://github.com")
        .probe(&user("acme"))
        .await
        .unwrap();
    let namespace = probe.namespace.unwrap();
    assert_eq!(namespace.kind, NamespaceKind::Organization);
    assert_eq!(
        (namespace.id, namespace.node_id.as_deref()),
        (1001, Some("O_kgDOAAAD6Q"))
    );
    assert_ne!(probe.account.id, namespace.id);
}

#[tokio::test]
async fn a_login_that_resolves_to_nothing_probes_as_no_namespace() {
    let replay = Replay::new([ok(PROBE_UNKNOWN)]);
    let probe = connector(&replay, "https://github.com")
        .probe(&user("nobody"))
        .await
        .unwrap();
    assert_eq!(probe.namespace, None);
    assert_eq!(probe.account.login, "ada");
}

/// GH-A3 (part): the REST rate-limit headers are reported for the request's bucket.
#[tokio::test]
async fn the_rest_rate_limit_headers_are_reported() {
    let page = |resource: &str| {
        Response::builder()
            .header("x-ratelimit-limit", "5000")
            .header("x-ratelimit-remaining", "4321")
            .header("x-ratelimit-used", "679")
            .header("x-ratelimit-reset", "1781003600")
            .header("x-ratelimit-resource", resource)
            .body(Bytes::from(ORG_REPOS))
            .unwrap()
    };
    let replay = Replay::new([page("core"), page("search")]);
    let github = connector_here(&replay, "https://github.com");
    for _ in 0..2 {
        github
            .client
            .octocrab
            .orgs("acme")
            .list_repos()
            .send()
            .await
            .unwrap();
    }
    assert_eq!(
        replay.reports(),
        [(
            Some(REST),
            Cost {
                limit: Some(5_000),
                remaining: Some(4_321),
                reset: Some(jiff::Timestamp::from_second(1_781_003_600).unwrap()),
                ..Cost::default()
            }
        )],
        "figures for another resource than the bucket's aren't the bucket's"
    );
}

/// GH-A3 (part): a GraphQL answer's cost and remaining, from its body, are reported; every
/// query asks for them.
#[tokio::test]
async fn the_graphql_cost_in_the_body_is_reported() {
    let replay = Replay::new([ok(PROBE_WITH_RATE_LIMIT)]);
    let github = connector(&replay, "https://github.com");
    github.probe(&user("ada")).await.unwrap();
    assert_eq!(
        replay.reports(),
        [(
            Some(GRAPHQL),
            Cost {
                spent: Some(1),
                limit: Some(5_000),
                remaining: Some(4_987),
                reset: Some("2026-12-13T18:30:00Z".parse().unwrap()),
                secondary_limit: false,
            }
        )]
    );
    for query in [
        probe::QUERY,
        probe::APP_QUERY,
        sweep::ORGANIZATION_QUERY,
        sweep::USER_QUERY,
        crate::collections::COLLECTIONS_QUERY,
        crate::collections::LABEL_PAGE_QUERY,
        crate::collections::RELEASE_PAGE_QUERY,
    ] {
        assert!(
            query.contains("rateLimit { cost limit remaining resetAt }"),
            "{query}"
        );
    }
}

/// GH-A3 (part): a secondary-limit `403` is `rate_limited` and reported as a secondary-limit
/// hit; another `403` is neither.
#[tokio::test]
async fn a_secondary_limit_403_is_rate_limited_and_reported() {
    let forbidden = |body: &str| {
        Response::builder()
            .status(StatusCode::FORBIDDEN)
            .header("content-type", "application/json")
            .body(Bytes::from(body.to_string()))
            .unwrap()
    };
    let replay = Replay::new([forbidden(SECONDARY_LIMIT), forbidden(FORBIDDEN)]);
    let github = connector(&replay, "https://github.com");

    let outcome = github
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap_err();
    assert_eq!(outcome, Outcome::RateLimited { retry_after: None });
    let outcome = github
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap_err();
    assert_eq!(outcome, Outcome::NoAccess);
    assert_eq!(
        replay.reports(),
        [(
            Some(GRAPHQL),
            Cost {
                secondary_limit: true,
                ..Cost::default()
            }
        )]
    );
}

mod actors;
mod attachments;
mod collections;
mod credentials;
mod events;
mod issues;
mod keys;
mod missing;
mod pages;
mod relations;
mod releases;
mod repositories;
