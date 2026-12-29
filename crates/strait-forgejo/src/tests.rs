// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Offline tests: the connector's requests, replayed against Forgejo 17.0-shaped responses
//! through a fake engine transport.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use forgejo_api::structs::{CreateRepoOption, EditRepoOption, ObjectFormatName};
use http::{Request, Response, StatusCode};
use strait_sdk::model::{ObjectFormat, Visibility};
use strait_sdk::protocol::{
    Account, Action, Namespace, NamespaceKind, ObjectPath, Outcome, Presentation, ProbedNamespace,
    ReplicaKey, ReplicaObject, ReplicaRepository, ReplicaSettings, RepositoryPath, RevisionKind,
    Side, Unreadable, WriteItem,
};
use strait_sdk::testing::start;
use strait_sdk::transport::{Bucket, Check, HttpService, TransportError, hands_over};
use strait_sdk::{Connector, ConnectorContext};
use tower::service_fn;
use tower::util::BoxCloneSyncService;
use url::Url;

use super::*;

/// A fake engine transport: answers scripted responses in order and records each request. It
/// keeps from the connector the `5xx` answers the engine's does (PROTO-25).
#[derive(Clone, Default)]
struct Replay {
    responses: Arc<Mutex<VecDeque<Response<Bytes>>>>,
    requests: Arc<Mutex<Vec<Request<Bytes>>>>,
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
                let extensions = request.extensions().clone();
                replay.requests.lock().unwrap().push(request);
                let answered = replay.responses.lock().unwrap().pop_front();
                answered
                    .filter(|response| hands_over(&extensions, response.status()))
                    .ok_or(TransportError::Unavailable)
            }
        }))
    }

    fn request(&self, index: usize) -> Request<Bytes> {
        self.requests.lock().unwrap()[index].clone()
    }
}

fn respond(status: StatusCode, body: serde_json::Value) -> Response<Bytes> {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Bytes::from(body.to_string()))
        .unwrap()
}

/// A repository as Forgejo 17.0 returns it, trimmed to the fields that matter here.
fn repository_json(id: i64, owner: &str, name: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "name": name,
        "full_name": format!("{owner}/{name}"),
        "owner": { "id": 7, "login": owner },
        "private": true,
        "archived": false,
        "empty": true,
        "object_format_name": "sha1",
        "has_actions": false,
        "created_at": "1970-01-01T00:00:00Z",
    })
}

/// Forgejo's answer to the replica's lookup by its id: `replicas/widgets`, id 17.
fn located() -> Response<Bytes> {
    respond(StatusCode::OK, repository_json(17, "replicas", "widgets"))
}

fn forgejo(replay: &Replay) -> Arc<dyn Connector> {
    start(Forgejo::new, context(replay))
}

fn context(replay: &Replay) -> ConnectorContext {
    ConnectorContext {
        instance: "home".into(),
        url: Url::parse("https://forgejo.example/").unwrap(),
        credential: "test".into(),
        credential_kind: "token".into(),
        engine: Default::default(),
        transport: replay.service(),
    }
}

fn create(organization: &str, name: &str) -> WriteItem {
    create_in(NamespaceKind::Organization, organization, name)
}

fn create_in(kind: NamespaceKind, login: &str, name: &str) -> WriteItem {
    WriteItem {
        action: Action::Create,
        replica: None,
        copy: None,
        parent: None,
        object: ReplicaObject::Repository(ReplicaRepository {
            path: None,
            namespace: Some(Namespace {
                kind,
                login: login.into(),
            }),
            name: name.into(),
            visibility: Visibility::Private,
            archived: None,
            object_format: Some(ObjectFormat::Sha1),
            default_branch: Some("main".into()),
            features_off: None,
            description: None,
            topics: Vec::new(),
        }),
        mask: Vec::new(),
    }
}

fn settings(owner: &str, name: &str) -> WriteItem {
    WriteItem {
        action: Action::Update,
        copy: None,
        parent: None,
        replica: Some(ReplicaKey {
            key: "17".into(),
            path: RepositoryPath {
                owner: owner.into(),
                name: name.into(),
            },
        }),
        object: ReplicaObject::ReplicaSettings(ReplicaSettings {
            features_off: true,
            signpost: Some("https://github.com/acme/widgets".to_string()),
            forking_off: None,
            protected_branch: None,
            issue_tracker: None,
            lfs_off: None,
        }),
        mask: Vec::new(),
    }
}

#[tokio::test]
async fn a_replica_is_created_empty_and_private_in_the_source_object_format() {
    let replay = Replay::new([respond(
        StatusCode::CREATED,
        repository_json(17, "replicas", "widgets"),
    )]);
    let results = forgejo(&replay)
        .write(vec![create("replicas", "widgets")])
        .await;

    let written = results.into_iter().next().unwrap().unwrap();
    assert_eq!(written.key.key, "17");
    assert_eq!(written.key.path.owner, "replicas");
    assert_eq!(written.key.path.name, "widgets");

    let request = replay.request(0);
    assert_eq!(request.method(), "POST");
    assert_eq!(
        request.uri(),
        "https://forgejo.example/api/v1/orgs/replicas/repos"
    );
    assert_eq!(request.extensions().get::<Bucket>(), Some(&API));
    assert!(!request.headers().contains_key("authorization"));
    let option: CreateRepoOption = serde_json::from_slice(request.body()).unwrap();
    assert_eq!(option.name, "widgets");
    assert_eq!(option.private, Some(true));
    assert_eq!(option.auto_init, Some(false));
    assert_eq!(option.object_format_name, Some(ObjectFormatName::Sha1));
    assert_eq!(option.readme, None);
    assert_eq!(option.license, None);
    assert_eq!(option.gitignores, None);
}

#[tokio::test]
async fn names_are_encoded_in_their_path_segment() {
    let replay = Replay::new([
        respond(StatusCode::CREATED, repository_json(1, "a&b#c", "x")),
        respond(StatusCode::OK, repository_json(17, "a&b#c/é d", "w/x y")),
        respond(StatusCode::OK, repository_json(17, "a&b#c/é d", "w/x y")),
    ]);
    forgejo(&replay)
        .write(vec![
            create("a&b#c/é d", "x"),
            settings("a&b#c/é d", "w/x y"),
        ])
        .await;
    assert_eq!(
        replay.request(0).uri(),
        "https://forgejo.example/api/v1/orgs/a&b%23c%2F%C3%A9%20d/repos"
    );
    assert_eq!(
        replay.request(2).uri(),
        "https://forgejo.example/api/v1/repos/a&b%23c%2F%C3%A9%20d/w%2Fx%20y"
    );
}

#[tokio::test]
async fn a_taken_path_is_path_taken() {
    let replay = Replay::new([respond(
        StatusCode::CONFLICT,
        serde_json::json!({ "message": "The repository with the same name already exists." }),
    )]);
    let results = forgejo(&replay)
        .write(vec![create("replicas", "widgets")])
        .await;
    assert_eq!(results, [Err(Outcome::PathTaken)]);
}

/// FJ-42: a create refused because the namespace holds as many repositories as it may,
/// an organization's or a user's, is `namespace_full`; another refusal stays what its
/// status says, whatever its message.
#[tokio::test]
async fn a_create_past_the_namespaces_repository_limit_is_namespace_full() {
    let full = |status| {
        respond(
            status,
            serde_json::json!({
                "message": "user has reached maximum limit of repositories [limit: 100]",
                "url": "https://forgejo.example/api/swagger"
            }),
        )
    };
    let replay = Replay::new([
        full(StatusCode::FORBIDDEN),
        full(StatusCode::UNPROCESSABLE_ENTITY),
        respond(
            StatusCode::FORBIDDEN,
            serde_json::json!({ "message": "user should be an owner or a member of the organization" }),
        ),
    ]);
    let results = forgejo(&replay)
        .write(vec![
            create("replicas", "widgets"),
            create_in(NamespaceKind::User, "strait-bot", "widgets"),
            create("replicas", "gadgets"),
        ])
        .await;
    assert_eq!(results[0], Err(Outcome::NamespaceFull));
    assert_eq!(results[1], Err(Outcome::NamespaceFull));
    assert!(
        matches!(results[2], Err(Outcome::Refused { .. })),
        "{:?}",
        results[2]
    );
}

/// The method and the path of each request sent.
fn asked(replay: &Replay) -> Vec<String> {
    let requests = replay.requests.lock().unwrap();
    let asked = requests.iter();
    asked
        .map(|request| format!("{} {}", request.method(), request.uri().path()))
        .collect()
}

/// A `500` as Forgejo 17.0 answers it to an account that administers nothing: with no word of
/// what failed.
fn failed() -> Response<Bytes> {
    let body = serde_json::json!({
        "message": "",
        "url": "https://forgejo.example/api/swagger",
    });
    respond(StatusCode::INTERNAL_SERVER_ERROR, body)
}

/// FJ-42, FJ-A11 (part): Forgejo 17.0 answers a create past the limit a bare `500`, for an
/// organization as for a user. It is `namespace_full` where the instance answers the read after
/// it, and `unavailable` where it doesn't.
#[tokio::test]
async fn a_create_that_fails_alone_is_namespace_full() {
    let account = || respond(StatusCode::OK, user_json(3, "strait"));
    for (kind, route) in [
        (NamespaceKind::Organization, "/api/v1/orgs/replicas/repos"),
        (NamespaceKind::User, "/api/v1/user/repos"),
    ] {
        for (read, expected) in [
            (Some(account()), Outcome::NamespaceFull),
            (Some(failed()), Outcome::Unavailable),
            (None, Outcome::Unavailable),
        ] {
            let replay = Replay::new([failed()].into_iter().chain(read));
            let results = forgejo(&replay)
                .write(vec![create_in(kind, "replicas", "widgets")])
                .await;
            assert_eq!(results, [Err(expected)]);
            let create = format!("POST {route}");
            assert_eq!(asked(&replay), [&*create, "GET /api/v1/user"]);
        }
    }
}

/// FJ-37, FJ-A8 (part): a `500` to any other write is `failed_alone` where the instance answers
/// the read after it. Another `5xx` never gets one, nor does a read.
#[tokio::test]
async fn a_500_on_a_write_is_told_by_one_read_of_the_account() {
    let account = || respond(StatusCode::OK, user_json(3, "strait"));
    let edit = "PATCH /api/v1/repos/replicas/widgets";
    for (read, expected) in [
        (Some(account()), Outcome::FailedAlone),
        (
            Some(respond(StatusCode::FORBIDDEN, serde_json::json!({}))),
            Outcome::FailedAlone,
        ),
        (Some(failed()), Outcome::Unavailable),
        (None, Outcome::Unavailable),
    ] {
        let replay = Replay::new([located(), failed()].into_iter().chain(read));
        let results = forgejo(&replay)
            .write(vec![settings("replicas", "widgets")])
            .await;
        assert_eq!(results, [Err(expected)]);
        let asked = asked(&replay);
        assert_eq!(asked[1..], [edit, "GET /api/v1/user"]);
    }

    let replay = Replay::new([failed(), account()]);
    let results = forgejo(&replay)
        .write(vec![settings("replicas", "widgets")])
        .await;
    assert_eq!(results, [Err(Outcome::Unavailable)]);
    assert_eq!(asked(&replay), ["GET /api/v1/repositories/17"]);
}

#[tokio::test]
async fn replica_settings_turn_every_feature_off_and_set_the_website() {
    let replay = Replay::new([
        located(),
        respond(StatusCode::OK, repository_json(17, "replicas", "widgets")),
    ]);
    let results = forgejo(&replay)
        .write(vec![settings("replicas", "widgets")])
        .await;
    assert!(results[0].is_ok());

    let request = replay.request(1);
    assert_eq!(request.method(), "PATCH");
    assert_eq!(
        request.uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets"
    );
    let option: EditRepoOption = serde_json::from_slice(request.body()).unwrap();
    assert_eq!(option.has_actions, Some(false));
    assert_eq!(option.has_packages, Some(false));
    assert_eq!(option.has_wiki, Some(false));
    assert_eq!(option.has_pull_requests, Some(false));
    assert_eq!(
        option.website.as_deref(),
        Some("https://github.com/acme/widgets")
    );
    // Everything else is left alone.
    assert_eq!(option.private, None);
    assert_eq!(option.name, None);
    assert_eq!(option.archived, None);
}

#[tokio::test]
async fn a_201_on_a_patch_is_success() {
    let replay = Replay::new([
        located(),
        respond(
            StatusCode::CREATED,
            repository_json(17, "replicas", "widgets"),
        ),
    ]);
    let results = forgejo(&replay)
        .write(vec![settings("replicas", "widgets")])
        .await;
    assert_eq!(results[0].as_ref().unwrap().key.key, "17");
}

#[tokio::test]
async fn statuses_map_to_outcomes() {
    let cases = [
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Outcome::Validation { field: None },
        ),
        (StatusCode::UNAUTHORIZED, Outcome::NoAccess),
        (StatusCode::NOT_FOUND, Outcome::NotFound),
    ];
    for (status, expected) in cases {
        let replay = Replay::new([located(), respond(status, serde_json::json!({}))]);
        let results = forgejo(&replay)
            .write(vec![settings("replicas", "widgets")])
            .await;
        assert_eq!(results, [Err(expected)], "{status}");
    }
}

/// FJ-A8 (part): a `5xx` is `validation` only on a route whose request pins it (FJ-37). No
/// route pins one yet, so every `5xx` but a `500` to a write stays the engine's `unavailable`.
#[tokio::test]
async fn a_5xx_is_validation_only_where_it_is_pinned() {
    let widgets = RepositoryPath {
        owner: "replicas".into(),
        name: "widgets".into(),
    };
    assert!(
        every_route(&widgets)
            .iter()
            .all(|route| route.refused_body().is_empty())
    );

    let mut request = Request::new(Bytes::new());
    request
        .extensions_mut()
        .insert(RefusedBody(vec![StatusCode::INTERNAL_SERVER_ERROR].into()));
    let replay = Replay::new([respond(
        StatusCode::INTERNAL_SERVER_ERROR,
        serde_json::json!({}),
    )]);
    assert_eq!(
        crate::call(&replay.service(), request).await,
        Err(Outcome::Validation { field: None })
    );

    // Unpinned, the engine's transport answers no response at all.
    let results = forgejo(&Replay::default())
        .write(vec![settings("replicas", "widgets")])
        .await;
    assert_eq!(results, [Err(Outcome::Unavailable)]);
}

#[tokio::test]
async fn a_batch_answers_one_result_per_item_in_order() {
    let replay = Replay::new([
        respond(
            StatusCode::CREATED,
            repository_json(17, "replicas", "widgets"),
        ),
        located(),
        respond(StatusCode::FORBIDDEN, serde_json::json!({})),
    ]);
    let results = forgejo(&replay)
        .write(vec![
            create("replicas", "widgets"),
            settings("replicas", "widgets"),
        ])
        .await;
    assert!(results[0].is_ok());
    assert!(matches!(results[1], Err(Outcome::Refused { .. })));
}

#[tokio::test]
async fn the_git_remote_takes_the_token_as_basic_auth() {
    let forgejo = forgejo(&Replay::new([]));
    let path = RepositoryPath {
        owner: "replicas".into(),
        name: "wid gets".into(),
    };
    let remote = forgejo.git_remote(&path, Side::Destination).await.unwrap();
    assert_eq!(
        remote.url.as_str(),
        "https://forgejo.example/replicas/wid%20gets.git"
    );
    assert!(matches!(remote.presentation, Presentation::Basic { .. }));
    assert!(forgejo.git_remote(&path, Side::Source).await.is_err());
}

/// `strait replica delete` shows the page of the replica it is about to delete (CLI-21). No
/// page is a source's: this connector has none.
#[tokio::test]
async fn a_replicas_page_is_its_repositorys() {
    let forgejo = forgejo(&Replay::new([]));
    let page = forgejo
        .url_of(&ObjectPath::Repository {
            owner: "replicas".into(),
            name: "wid gets".into(),
        })
        .await;
    assert_eq!(
        page.unwrap().as_str(),
        "https://forgejo.example/replicas/wid%20gets"
    );
}

/// ENG-43: what a URL to a copied object is rewritten to. An account or a team has no page
/// here: a mention never links a destination account.
#[tokio::test]
async fn each_object_a_replica_holds_has_its_page() {
    let connector = forgejo(&Replay::new([]));
    let repository = || RepositoryPath {
        owner: "replicas".into(),
        name: "widgets".into(),
    };
    let blob = |path: &str, revision, first_line, last_line| ObjectPath::Blob {
        repository: repository(),
        path: path.into(),
        revision: Some(revision),
        first_line,
        last_line,
    };
    let sha = "a5c3785ed8d6a35868bc169f07e40e889087fd2e";
    let cases = [
        (
            ObjectPath::Issue {
                repository: repository(),
                number: 4,
            },
            "issues/4",
        ),
        (
            ObjectPath::Comment {
                repository: repository(),
                number: 4,
                key: "88".into(),
            },
            "issues/4#issuecomment-88",
        ),
        (
            ObjectPath::Release {
                repository: repository(),
                tag: "release/1.1 #2".into(),
            },
            "releases/tag/release/1.1%20%232",
        ),
        (
            ObjectPath::Commit {
                repository: repository(),
                sha: sha.into(),
            },
            "commit/a5c3785ed8d6a35868bc169f07e40e889087fd2e",
        ),
        (
            blob("feature/x/a b.rs", RevisionKind::Branch, Some(3), Some(5)),
            "src/branch/feature/x/a%20b.rs#L3-L5",
        ),
        (
            blob("v1/a.rs", RevisionKind::Tag, Some(3), None),
            "src/tag/v1/a.rs#L3",
        ),
        (
            blob("a5c3785/a.rs", RevisionKind::Commit, None, None),
            "src/commit/a5c3785/a.rs",
        ),
        (
            ObjectPath::Tree {
                repository: repository(),
                path: "main/src".into(),
                revision: Some(RevisionKind::Branch),
            },
            "src/branch/main/src",
        ),
    ];
    for (object, page) in cases {
        let url = connector.url_of(&object).await.unwrap();
        assert_eq!(
            url.as_str(),
            format!("https://forgejo.example/replicas/widgets/{page}")
        );
    }
    for object in [
        ObjectPath::Asset {
            repository: repository(),
            tag: "v1".into(),
            name: "a.zip".into(),
        },
        ObjectPath::Account {
            login: "octocat".into(),
        },
        ObjectPath::Team {
            organization: "octo".into(),
            team: "core".into(),
        },
    ] {
        assert!(connector.url_of(&object).await.is_err());
    }
}

#[test]
fn the_manifest_names_the_token_kind_and_both_buckets() {
    let manifest = manifest();
    assert_eq!(manifest.id, "forgejo");
    assert_eq!(manifest.buckets, ["api", "git"]);
    assert_eq!(
        manifest.credential_kind("token").unwrap().presentation,
        Presentation::Bearer
    );
}

#[tokio::test]
async fn a_response_it_cant_read_is_unreadable_never_a_protocol_error() {
    let cases = [
        (
            respond(
                StatusCode::CREATED,
                serde_json::json!({ "id": "forge words" }),
            ),
            Unreadable::Body {
                line: 1,
                column: 19,
            },
        ),
        (
            respond(
                StatusCode::CREATED,
                serde_json::json!({ "name": "widgets" }),
            ),
            Unreadable::MissingField {
                field: "id".to_string(),
            },
        ),
        (
            respond(StatusCode::IM_A_TEAPOT, serde_json::json!({})),
            Unreadable::Status { status: 418 },
        ),
    ];
    for (response, expected) in cases {
        let replay = Replay::new([response]);
        let results = forgejo(&replay)
            .write(vec![create("replicas", "widgets")])
            .await;
        assert_eq!(
            results,
            [Err(Outcome::from(expected.clone()))],
            "{expected}"
        );
        assert!(!format!("{results:?}").contains("forge words"));
    }
}

#[test]
fn with_features_left_on_only_the_website_is_written() {
    let endpoints = crate::endpoints::Endpoints::for_instance(
        &url::Url::parse("https://forgejo.example").unwrap(),
    );
    let request = crate::repositories::settings_request(
        &endpoints,
        &RepositoryPath {
            owner: "replicas".into(),
            name: "widgets".into(),
        },
        &ReplicaSettings {
            features_off: false,
            signpost: Some("https://github.com/acme/widgets".to_string()),
            forking_off: None,
            protected_branch: None,
            issue_tracker: None,
            lfs_off: Some(true),
        },
    );
    let option: EditRepoOption = serde_json::from_slice(request.body()).unwrap();
    assert_eq!(option.has_actions, None);
    assert_eq!(option.has_wiki, None);
    assert_eq!(
        option.website.as_deref(),
        Some("https://github.com/acme/widgets")
    );
    // Forgejo has no per-repository LFS switch: LFS off leaves the request as it is
    // (ENG-67, GIT-24).
    let website: EditRepoOption =
        serde_json::from_value(serde_json::json!({ "website": "https://github.com/acme/widgets" }))
            .unwrap();
    assert_eq!(
        serde_json::to_value(option).unwrap(),
        serde_json::to_value(website).unwrap()
    );
}

/// Every route the connector can build, one per variant.
fn every_route(repository: &RepositoryPath) -> Vec<crate::endpoints::Route<'_>> {
    use crate::endpoints::Route;
    vec![
        Route::CurrentUser,
        Route::RepositorySettings,
        Route::AttachmentSettings,
        Route::Version,
        Route::CreateUserRepository,
        Route::User("ada"),
        Route::Organization("replicas"),
        Route::OrganizationPermissions("strait", "replicas"),
        Route::CreateOrganizationRepository("replicas"),
        Route::OrganizationRepositories("replicas"),
        Route::UserRepositories("ada"),
        Route::UserFeed("strait"),
        Route::SearchIssues,
        Route::Repository(repository),
        Route::EditRepository(repository),
        Route::DeleteRepository(repository),
        Route::RepositoryById("17"),
        Route::ReplaceTopics(repository),
        Route::RepositoryFeed(repository),
        Route::ReplicaRef(repository),
        Route::Commit(repository, "a5c3785ed8d6a35868bc169f07e40e889087fd2e"),
        Route::Render(repository),
        Route::IssuePage(repository, 4),
        Route::Issues(repository),
        Route::CreateIssue(repository),
        Route::Issue(repository, 4),
        Route::EditIssue(repository, 4),
        Route::LockIssue(repository, 4),
        Route::UnlockIssue(repository, 4),
        Route::CreateComment(repository, 4),
        Route::Comment(repository, 1300),
        Route::EditComment(repository, 1300),
        Route::DeleteComment(repository, 1300),
        Route::ReplaceIssueLabels(repository, 4),
        Route::IssueAttachments(repository, 4),
        Route::CreateIssueAttachment(repository, 4),
        Route::DeleteIssueAttachment(repository, 4, 61),
        Route::CommentAttachments(repository, 1300),
        Route::CreateCommentAttachment(repository, 1300),
        Route::DeleteCommentAttachment(repository, 1300, 61),
        Route::Comments(repository),
        Route::Labels(repository),
        Route::Milestones(repository),
        Route::Releases(repository),
        Route::CreateLabel(repository),
        Route::Label(repository, 11),
        Route::EditLabel(repository, 11),
        Route::DeleteLabel(repository, 11),
        Route::CreateMilestone(repository),
        Route::Milestone(repository, 21),
        Route::EditMilestone(repository, 21),
        Route::DeleteMilestone(repository, 21),
        Route::CreateRelease(repository),
        Route::Release(repository, 51),
        Route::LatestRelease(repository),
        Route::EditRelease(repository, 51),
        Route::DeleteRelease(repository, 51),
        Route::Assets(repository, 51),
        Route::CreateAsset(repository, 51),
        Route::Asset(repository, 51, 61),
        Route::EditAsset(repository, 51, 61),
        Route::DeleteAsset(repository, 51, 61),
    ]
}

#[test]
fn every_route_builds_a_request_on_its_own_template_and_the_list_is_closed() {
    let endpoints = crate::endpoints::Endpoints::for_instance(
        &Url::parse("https://forgejo.example/sub/").unwrap(),
    );
    let repository = RepositoryPath {
        owner: "replicas".into(),
        name: "widgets".into(),
    };
    let routes = every_route(&repository);
    let templates = ROUTES.len() + PAGES.len();
    assert_eq!(routes.len(), templates, "one variant per template");
    for route in routes {
        let request = endpoints.request(&route, None);
        // Every write names the read that tells the cause of a `500` to it (PROTO-25), and
        // nothing else does: a text is rendered by a `POST` that writes nothing.
        let reads =
            request.method() == "GET" || matches!(route, crate::endpoints::Route::Render(_));
        let check = request.extensions().get::<Check>();
        assert_eq!(check.is_none(), reads, "{route:?}");
        if let Some(Check(read)) = check {
            assert_eq!(read.method(), "GET");
            assert_eq!(read.uri(), "https://forgejo.example/sub/api/v1/user");
            assert_eq!(read.extensions().get::<Bucket>(), Some(&API));
        }
        let path = request.uri().path().strip_prefix("/sub").unwrap();
        let Some(path) = path.strip_prefix("/api/v1") else {
            // The one page read outside the API.
            assert_eq!(path, "/replicas/widgets/issues/4");
            assert_eq!([route.template()], PAGES);
            continue;
        };
        assert_eq!(
            route_of(request.method().as_str(), path),
            Some(route.template()),
            "{route:?}"
        );
    }

    // Under `/user`, exactly `GET /user` and `POST /user/repos` (FJ-41).
    let under_user: Vec<_> = ROUTES
        .iter()
        .filter(|route| route.path == "/user" || route.path.starts_with("/user/"))
        .map(|route| format!("{} {}", route.method, route.path))
        .collect();
    assert_eq!(under_user, ["GET /user", "POST /user/repos"]);
}

#[test]
fn a_request_off_the_route_list_matches_nothing() {
    for (method, path) in [
        ("GET", "/user/settings"),
        ("PATCH", "/user/settings"),
        ("GET", "/user/keys"),
        ("POST", "/user/gpg_keys"),
        ("GET", "/user/emails"),
        ("GET", "/user/applications/oauth2"),
        ("POST", "/user/hooks"),
        ("GET", "/user/repos"),
        ("DELETE", "/user"),
        ("POST", "/admin/users/ada/repos"),
        ("DELETE", "/orgs/replicas"),
        ("GET", "/orgs//repos"),
        ("POST", "/orgs/replicas/repos/extra"),
        ("DELETE", "/repos/replicas/widgets/issues/4"),
        ("GET", "/repos/replicas/widgets/issues/4/comments"),
        ("DELETE", "/repos/replicas/widgets/issues/4/comments"),
        ("GET", "/repos/replicas/widgets/pulls"),
        ("GET", "/repos/replicas/widgets/git/refs"),
        ("GET", "/repos/replicas/widgets/git/refs/heads/main"),
        ("GET", "/user/activities/feeds"),
    ] {
        assert_eq!(route_of(method, path), None, "{method} {path}");
    }
    assert!(route_of("POST", "/user/repos").is_some());
    assert!(route_of("GET", "/users/ada").is_some());
}

#[tokio::test]
async fn a_replica_in_a_personal_namespace_is_created_through_user_repos() {
    let replay = Replay::new([respond(
        StatusCode::CREATED,
        repository_json(18, "ada", "dotfiles"),
    )]);
    let results = forgejo(&replay)
        .write(vec![create_in(NamespaceKind::User, "ada", "dotfiles")])
        .await;
    let written = results.into_iter().next().unwrap().unwrap();
    assert_eq!(written.key.path.owner, "ada");

    let request = replay.request(0);
    assert_eq!(request.method(), "POST");
    assert_eq!(request.uri(), "https://forgejo.example/api/v1/user/repos");
    let option: CreateRepoOption = serde_json::from_slice(request.body()).unwrap();
    assert_eq!(option.name, "dotfiles");
    assert_eq!(option.private, Some(true));
}

fn user_json(id: i64, login: &str) -> serde_json::Value {
    serde_json::json!({ "id": id, "login": login, "is_admin": false })
}

/// The instance's settings, which every probe reads after the namespace (FJ-10): an LFS
/// server on, and Forgejo's default attachment limits; then its version (FJ-6).
fn instance_settings() -> [Response<Bytes>; 3] {
    [
        respond(StatusCode::OK, serde_json::json!({ "lfs_disabled": false })),
        respond(
            StatusCode::OK,
            serde_json::json!({
                "enabled": true,
                "allowed_types": ".zip,.gz,image/*",
                "max_size": 2048,
                "max_files": 5,
            }),
        ),
        version_json("17.0.3+gitea-1.22.0"),
    ]
}

/// Forgejo's answer to `GET /version`.
fn version_json(version: &str) -> Response<Bytes> {
    respond(StatusCode::OK, serde_json::json!({ "version": version }))
}

/// `answers`, then the instance's settings.
fn probed(answers: impl IntoIterator<Item = Response<Bytes>>) -> Replay {
    Replay::new(answers.into_iter().chain(instance_settings()))
}

fn not_found() -> Response<Bytes> {
    respond(
        StatusCode::NOT_FOUND,
        serde_json::json!({ "message": "forge words" }),
    )
}

fn namespace(kind: NamespaceKind, login: &str) -> Namespace {
    Namespace {
        kind,
        login: login.into(),
    }
}

#[tokio::test]
async fn the_owners_own_token_is_its_personal_namespace_from_get_user_alone() {
    // `GET /user` names the configured login, in any case: the namespace is that account.
    for configured in ["ada", "Ada"] {
        let replay = probed([respond(StatusCode::OK, user_json(5, "ada"))]);
        let probe = forgejo(&replay)
            .probe(&namespace(NamespaceKind::User, configured))
            .await
            .unwrap();
        assert_eq!(probe.namespace_owner, Some(true));
        assert_eq!(
            probe.account,
            Account {
                id: 5,
                login: "ada".into()
            }
        );
        assert_eq!(
            probe.namespace,
            Some(ProbedNamespace {
                kind: NamespaceKind::User,
                login: "ada".into(),
                id: 5,
                node_id: None,
            })
        );
        let request = replay.request(0);
        assert_eq!(request.method(), "GET");
        assert_eq!(request.extensions().get::<Bucket>(), Some(&API));
        assert_eq!(request.uri(), "https://forgejo.example/api/v1/user");
        // No lookup of the namespace: the instance's settings come next.
        assert_eq!(
            replay.request(1).uri(),
            "https://forgejo.example/api/v1/settings/repository"
        );
        assert_eq!(
            replay.request(3).uri(),
            "https://forgejo.example/api/v1/version"
        );
        assert_eq!(replay.requests.lock().unwrap().len(), 4, "{configured}");
    }
}

/// A Forgejo that answers as v17.0.3 does a token without `read:organization`: it checks
/// the scope of every `/orgs/` route before looking the name up, so even a login that is no
/// organization gets a `403`, never a `404` (`routers/api/v1/api.go`).
fn forgejo_without_read_organization(account: serde_json::Value) -> (Arc<dyn Connector>, Replay) {
    let replay = Replay::default();
    let requests = replay.requests.clone();
    let service = BoxCloneSyncService::new(service_fn(move |request: Request<Bytes>| {
        let requests = requests.clone();
        let account = account.clone();
        async move {
            let path = request.uri().path().to_string();
            requests.lock().unwrap().push(request);
            let response = if path == "/api/v1/user" {
                respond(StatusCode::OK, account)
            } else if path.starts_with("/api/v1/settings/") {
                respond(StatusCode::OK, serde_json::json!({}))
            } else if path.contains("/orgs/") {
                respond(
                    StatusCode::FORBIDDEN,
                    serde_json::json!({
                        "message": "token does not have at least one of required scope(s): [read:organization]"
                    }),
                )
            } else {
                not_found()
            };
            Ok::<_, TransportError>(response)
        }
    }));
    let forgejo = start(
        Forgejo::new,
        ConnectorContext {
            instance: "home".into(),
            url: Url::parse("https://forgejo.example/").unwrap(),
            credential: "test".into(),
            credential_kind: "token".into(),
            engine: Default::default(),
            transport: service,
        },
    );
    (forgejo, replay)
}

#[tokio::test]
async fn a_personal_destination_needs_no_organization_scope() {
    let (forgejo, replay) = forgejo_without_read_organization(user_json(5, "ada"));
    let probe = forgejo
        .probe(&namespace(NamespaceKind::User, "ada"))
        .await
        .unwrap();
    assert_eq!(probe.namespace_owner, Some(true));
    assert_eq!(probe.namespace.unwrap().kind, NamespaceKind::User);
    // Private, then public: the narrowest first (FJ-9).
    assert_eq!(
        probe.visibilities,
        [Visibility::Private, Visibility::Public]
    );
    let paths: Vec<_> = replay
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| request.uri().path().to_string())
        .collect();
    assert_eq!(
        paths,
        [
            "/api/v1/user",
            "/api/v1/settings/repository",
            "/api/v1/settings/attachment",
            "/api/v1/version"
        ]
    );

    // An organization destination still asks: such a token can't probe one.
    let (forgejo, _) = forgejo_without_read_organization(user_json(5, "ada"));
    let outcome = forgejo
        .probe(&namespace(NamespaceKind::Organization, "replicas"))
        .await
        .unwrap_err();
    assert!(matches!(outcome, Outcome::Refused { .. }), "{outcome:?}");
}

#[tokio::test]
async fn a_site_administrators_token_probes_as_another_account() {
    let replay = probed([
        respond(
            StatusCode::OK,
            serde_json::json!({ "id": 1, "login": "root", "is_admin": true }),
        ),
        not_found(),
        respond(StatusCode::OK, user_json(5, "ada")),
    ]);
    let probe = forgejo(&replay)
        .probe(&namespace(NamespaceKind::User, "ada"))
        .await
        .unwrap();
    assert_eq!(probe.account.id, 1);
    assert_eq!(probe.namespace.unwrap().id, 5);
    assert_eq!(probe.namespace_owner, Some(false));
}

#[tokio::test]
async fn an_organization_probes_as_one_and_an_unknown_login_as_none() {
    let replay = probed([
        respond(StatusCode::OK, user_json(5, "ada")),
        respond(
            StatusCode::OK,
            serde_json::json!({ "id": 3, "name": "replicas", "username": "replicas" }),
        ),
        respond(StatusCode::OK, permissions_json(false)),
    ]);
    let probe = forgejo(&replay)
        .probe(&namespace(NamespaceKind::User, "replicas"))
        .await
        .unwrap();
    let found = probe.namespace.unwrap();
    assert_eq!((found.kind, found.id), (NamespaceKind::Organization, 3));
    assert_eq!(probe.namespace_owner, Some(false));

    let replay = probed([
        respond(StatusCode::OK, user_json(5, "ada")),
        not_found(),
        not_found(),
    ]);
    let probe = forgejo(&replay)
        .probe(&namespace(NamespaceKind::Organization, "gone"))
        .await
        .unwrap();
    assert_eq!(probe.namespace, None);
    assert_eq!(probe.namespace_owner, None);
}

fn permissions_json(is_owner: bool) -> serde_json::Value {
    serde_json::json!({
        "is_owner": is_owner,
        "is_admin": is_owner,
        "can_write": true,
        "can_read": true,
        "can_create_repository": true,
    })
}

#[tokio::test]
async fn the_probe_reads_the_accounts_role_in_an_organization() {
    let organization = || {
        respond(
            StatusCode::OK,
            serde_json::json!({ "id": 3, "name": "replicas", "username": "replicas" }),
        )
    };
    // An Owner of the organization owns its repositories.
    let replay = probed([
        respond(StatusCode::OK, user_json(7, "strait")),
        organization(),
        respond(StatusCode::OK, permissions_json(true)),
    ]);
    let probe = forgejo(&replay)
        .probe(&namespace(NamespaceKind::Organization, "replicas"))
        .await
        .unwrap();
    assert_eq!(probe.namespace_owner, Some(true));
    assert_eq!(
        replay.request(2).uri(),
        "https://forgejo.example/api/v1/users/strait/orgs/replicas/permissions"
    );

    // A team member with Write doesn't, and one the forge refuses the permissions of owns
    // nothing there.
    for answer in [
        respond(StatusCode::OK, permissions_json(false)),
        respond(StatusCode::FORBIDDEN, serde_json::json!({})),
    ] {
        let replay = probed([
            respond(StatusCode::OK, user_json(7, "strait")),
            organization(),
            answer,
        ]);
        let probe = forgejo(&replay)
            .probe(&namespace(NamespaceKind::Organization, "replicas"))
            .await
            .unwrap();
        assert_eq!(probe.namespace_owner, Some(false));
    }
}

#[tokio::test]
async fn a_token_the_forge_refuses_fails_the_probe() {
    let replay = Replay::new([respond(StatusCode::UNAUTHORIZED, serde_json::json!({}))]);
    let outcome = forgejo(&replay)
        .probe(&namespace(NamespaceKind::User, "ada"))
        .await
        .unwrap_err();
    assert_eq!(outcome, Outcome::NoAccess);
}

mod attachments;
mod capabilities;
mod carriers;
mod comments;
mod find;
mod issues;
mod keys;
mod labels;
mod milestones;
mod probe;
mod read;
mod releases;
mod repositories;
mod techniques;
mod visibility;
