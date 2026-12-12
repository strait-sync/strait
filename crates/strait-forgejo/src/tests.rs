// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Offline tests: the connector's requests, replayed against Forgejo 17.0-shaped responses
//! through a fake engine transport.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use forgejo_api::structs::{CreateRepoOption, EditRepoOption, ObjectFormatName};
use http::{Request, Response, StatusCode};
use strait_sdk::model::ObjectFormat;
use strait_sdk::protocol::{
    Action, Outcome, Presentation, ReplicaKey, ReplicaObject, ReplicaRepository, ReplicaSettings,
    RepositoryPath, Side, Unreadable, WriteItem,
};
use strait_sdk::transport::{Bucket, HttpService, TransportError};
use strait_sdk::{Connector, ConnectorContext};
use tower::service_fn;
use tower::util::BoxCloneSyncService;
use url::Url;

use super::*;

/// A fake engine transport: answers scripted responses in order and records each request.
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
                replay.requests.lock().unwrap().push(request);
                replay
                    .responses
                    .lock()
                    .unwrap()
                    .pop_front()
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
        "empty": true,
        "object_format_name": "sha1",
        "has_actions": false,
        "created_at": "1970-01-01T00:00:00Z",
    })
}

fn forgejo(replay: &Replay) -> Forgejo {
    Forgejo::new(ConnectorContext {
        instance: "home".into(),
        url: Url::parse("https://forgejo.example/").unwrap(),
        transport: replay.service(),
    })
}

fn create(organization: &str, name: &str) -> WriteItem {
    WriteItem {
        action: Action::Create,
        replica: None,
        object: ReplicaObject::Repository(ReplicaRepository {
            organization: organization.into(),
            name: name.into(),
            private: true,
            object_format: ObjectFormat::Sha1,
            default_branch: Some("main".into()),
        }),
    }
}

fn settings(owner: &str, name: &str) -> WriteItem {
    WriteItem {
        action: Action::Update,
        replica: Some(ReplicaKey {
            key: "17".into(),
            path: RepositoryPath {
                owner: owner.into(),
                name: name.into(),
            },
        }),
        object: ReplicaObject::ReplicaSettings(ReplicaSettings {
            features_off: true,
            signpost: Some(Url::parse("https://github.com/acme/widgets").unwrap()),
        }),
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
        respond(StatusCode::OK, repository_json(1, "a&b#c", "x")),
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
        replay.request(1).uri(),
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

#[tokio::test]
async fn replica_settings_turn_every_feature_off_and_set_the_website() {
    let replay = Replay::new([respond(
        StatusCode::OK,
        repository_json(17, "replicas", "widgets"),
    )]);
    let results = forgejo(&replay)
        .write(vec![settings("replicas", "widgets")])
        .await;
    assert!(results[0].is_ok());

    let request = replay.request(0);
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
    let replay = Replay::new([respond(
        StatusCode::CREATED,
        repository_json(17, "replicas", "widgets"),
    )]);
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
        let replay = Replay::new([respond(status, serde_json::json!({}))]);
        let results = forgejo(&replay)
            .write(vec![settings("replicas", "widgets")])
            .await;
        assert_eq!(results, [Err(expected)], "{status}");
    }
}

#[tokio::test]
async fn a_batch_answers_one_result_per_item_in_order() {
    let replay = Replay::new([
        respond(
            StatusCode::CREATED,
            repository_json(17, "replicas", "widgets"),
        ),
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
    let remote = forgejo.git_remote(&path, Side::Destination).unwrap();
    assert_eq!(
        remote.url.as_str(),
        "https://forgejo.example/replicas/wid%20gets.git"
    );
    assert!(matches!(remote.presentation, Presentation::Basic { .. }));
    assert!(forgejo.git_remote(&path, Side::Source).is_err());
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
            Unreadable::MissingField { field: "id" },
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
            [Err(Outcome::UnreadableResponse(expected.clone()))],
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
    let request = crate::write::settings_request(
        &endpoints,
        &RepositoryPath {
            owner: "replicas".into(),
            name: "widgets".into(),
        },
        &ReplicaSettings {
            features_off: false,
            signpost: Some(url::Url::parse("https://github.com/acme/widgets").unwrap()),
        },
    );
    let option: EditRepoOption = serde_json::from_slice(request.body()).unwrap();
    assert_eq!(option.has_actions, None);
    assert_eq!(option.has_wiki, None);
    assert_eq!(
        option.website.as_deref(),
        Some("https://github.com/acme/widgets")
    );
}
