// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Offline tests against recorded responses, replayed through a fake engine transport.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::BodyExt;
use strait_sdk::model::{ObjectFormat, Visibility};
use strait_sdk::protocol::{
    Cursor, Known, Outcome, Presentation, RepositoryPath, Side, Unreadable,
};
use strait_sdk::transport::{Bucket, HttpService, TransportError};
use strait_sdk::{Connector, ConnectorContext};
use tower::service_fn;
use tower::util::BoxCloneSyncService;
use url::Url;

use super::*;

const PAGE_1: &str = include_str!("../tests/fixtures/sweep-page-1.json");
const PAGE_2: &str = include_str!("../tests/fixtures/sweep-page-2.json");
const NOT_FOUND: &str = include_str!("../tests/fixtures/organization-not-found.json");
const ORG_REPOS: &str = include_str!("../tests/fixtures/org-repos-page.json");

/// A request as the fake transport saw it, with its bucket.
type Seen = (Request<Bytes>, Option<Bucket>);

/// A request's method, URI, bucket and headers.
type Summary = (String, String, Option<Bucket>, http::HeaderMap);

/// A fake engine transport: answers scripted responses in order, and records each request
/// with its bucket.
#[derive(Clone, Default)]
struct Replay {
    responses: Arc<Mutex<VecDeque<Response<Bytes>>>>,
    requests: Arc<Mutex<Vec<Seen>>>,
}

impl Replay {
    fn new(responses: impl IntoIterator<Item = Response<Bytes>>) -> Self {
        Replay {
            responses: Arc::new(Mutex::new(responses.into_iter().collect())),
            requests: Arc::default(),
        }
    }

    fn service(&self) -> HttpService {
        let replay = self.clone();
        BoxCloneSyncService::new(service_fn(move |request: Request<Bytes>| {
            let replay = replay.clone();
            async move {
                let bucket = request.extensions().get::<Bucket>().copied();
                replay.requests.lock().unwrap().push((request, bucket));
                replay
                    .responses
                    .lock()
                    .unwrap()
                    .pop_front()
                    .ok_or(TransportError::Unavailable)
            }
        }))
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

fn ok(body: &str) -> Response<Bytes> {
    Response::new(Bytes::from(body.to_string()))
}

fn status(status: StatusCode) -> Response<Bytes> {
    Response::builder()
        .status(status)
        .body(Bytes::new())
        .unwrap()
}

fn connector(replay: &Replay, url: &str) -> GitHub {
    GitHub::new(ConnectorContext {
        instance: "gh".into(),
        url: Url::parse(url).unwrap(),
        transport: replay.service(),
    })
}

#[tokio::test]
async fn the_sweep_reads_every_page_into_snapshots_keyed_by_id() {
    let replay = Replay::new([ok(PAGE_1), ok(PAGE_2)]);
    let github = connector(&replay, "https://github.com");

    let detection = github
        .detect("acme", None, &Known::default())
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

    let gadgets = &detection.repositories[1];
    assert_eq!(gadgets.repository.visibility, Visibility::Internal);
    assert!(gadgets.repository.archived && gadgets.repository.template);
    assert_eq!(gadgets.repository.fork_of.as_ref().unwrap().key, "99");
    assert_eq!(gadgets.repository.default_branch, None);
    assert_eq!(gadgets.pushed_at, None);

    let requests = replay.requests();
    assert_eq!(requests.len(), 2);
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
    let replay = Replay::new([ok(PAGE_1), ok(PAGE_2)]);
    let github = connector(&replay, "https://github.com");
    github
        .detect("acme", None, &Known::default())
        .await
        .unwrap();

    let bodies: Vec<serde_json::Value> = replay
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|(request, _)| serde_json::from_slice(request.body()).unwrap())
        .collect();
    assert_eq!(bodies[0]["variables"]["org"], "acme");
    assert_eq!(bodies[0]["variables"]["after"], serde_json::Value::Null);
    assert_eq!(bodies[1]["variables"]["after"], "Y3Vyc29yOjE=");
}

#[tokio::test]
async fn only_a_moved_pushed_at_reports_refs_moved() {
    let replay = Replay::new([ok(PAGE_1), ok(PAGE_2), ok(PAGE_1), ok(PAGE_2)]);
    let github = connector(&replay, "https://github.com");
    let first = github
        .detect("acme", None, &Known::default())
        .await
        .unwrap();

    let second = github
        .detect("acme", Some(&first.cursor), &Known::default())
        .await
        .unwrap();
    assert!(second.repositories.iter().all(|swept| !swept.refs_moved));

    let moved = PAGE_1.replace("2026-12-01T10:00:00Z", "2026-12-02T08:00:00Z");
    let replay = Replay::new([ok(&moved), ok(PAGE_2)]);
    let github = connector(&replay, "https://github.com");
    let third = github
        .detect("acme", Some(&second.cursor), &Known::default())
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
    let replay = Replay::new([ok(PAGE_1), ok(PAGE_2)]);
    let github = connector(&replay, "https://github.com");
    let detection = github
        .detect("acme", None, &Known::default())
        .await
        .unwrap();
    let blob = String::from_utf8(detection.cursor.0).unwrap();
    for text in ["acme", "widgets", "gadgets", "Widgets for everyone", "rust"] {
        assert!(!blob.contains(text), "the cursor holds {text:?}: {blob}");
    }
}

#[tokio::test]
async fn an_unknown_cursor_version_is_cursor_unusable() {
    let replay = Replay::new([]);
    let github = connector(&replay, "https://github.com");
    let cursor = Cursor(br#"{"version":99,"repositories":{}}"#.to_vec());
    let outcome = github
        .detect("acme", Some(&cursor), &Known::default())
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
        .detect("nobody", None, &Known::default())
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
        .detect("acme", None, &Known::default())
        .await
        .unwrap_err();
    assert_eq!(
        outcome,
        Outcome::RateLimited {
            retry_after: Some(std::time::Duration::from_secs(30))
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
        .detect("acme", None, &Known::default())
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
    let github = connector(&replay, "https://github.com");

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
    let github = connector(&replay, "https://github.com");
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
    let remote = github.git_remote(&path, Side::Source).unwrap();
    assert_eq!(remote.url.as_str(), "https://github.com/acme/widgets.git");
    assert_eq!(
        remote.presentation,
        Presentation::Basic {
            username: "x-access-token".into()
        }
    );
    assert!(github.git_remote(&path, Side::Destination).is_err());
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
    let github = connector(&replay, "http://127.0.0.1:8080");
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
fn the_manifest_names_its_buckets_and_the_pat() {
    let manifest = manifest();
    assert_eq!(manifest.id, "github");
    assert_eq!(manifest.buckets, ["rest", "graphql"]);
    assert_eq!(
        manifest.credential_kind("github-pat").unwrap().presentation,
        Presentation::Bearer
    );
}

#[test]
fn an_undecodable_sweep_is_unreadable_and_never_quotes_the_forge() {
    let body = br#"{"data":{"organization":{"repositories":{"pageInfo":"forge words"}}}}"#;
    let Err(outcome) = crate::sweep::parse_page(body) else {
        panic!("an outcome");
    };
    assert!(
        matches!(
            outcome,
            Outcome::UnreadableResponse(Unreadable::Body { line: 1, .. })
        ),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn a_status_it_has_no_meaning_for_is_unreadable() {
    let replay = Replay::new([status(StatusCode::IM_A_TEAPOT)]);
    let outcome = connector(&replay, "https://github.com")
        .detect("acme", None, &Known::default())
        .await
        .unwrap_err();
    assert_eq!(
        outcome,
        Outcome::UnreadableResponse(Unreadable::Status { status: 418 })
    );
}
