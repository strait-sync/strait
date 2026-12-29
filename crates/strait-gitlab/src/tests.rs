// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Offline tests: the connector's requests, replayed against responses in GitLab 19.6's
//! shape through a fake engine transport.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use serde_json::{Value, json};
use strait_sdk::model::{ObjectFormat, Visibility};
use strait_sdk::protocol::{
    NamespaceKind, ObjectPath, ReplicaKey, ReplicaRepository, ReplicaSettings, Unreadable,
};
use strait_sdk::testing::start;
use strait_sdk::transport::{Check, Cost, HttpService, Meter, TransportError, hands_over};
use tower::service_fn;
use tower::util::BoxCloneSyncService;
use url::Url;

use super::*;

mod api;
mod assets;
mod attachments;
mod carriers;
mod comments;
mod compose;
mod find;
mod issues;
mod keys;
mod labels;
mod milestones;
mod probe;
mod protections;
mod releases;
mod repositories;
mod spec;
mod techniques;

/// A fake engine transport: answers scripted responses in order, and records each request
/// and each cost reported. It keeps from the connector the `5xx` answers the engine's does
/// (PROTO-25).
#[derive(Clone, Default)]
struct Replay {
    responses: Arc<Mutex<VecDeque<Response<Bytes>>>>,
    requests: Arc<Mutex<Vec<Request<Bytes>>>>,
    costs: Arc<Mutex<Vec<Cost>>>,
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
                let extensions = request.extensions().clone();
                replay.requests.lock().unwrap().push(request);
                let answered = replay.responses.lock().unwrap().pop_front();
                let mut response = answered
                    .filter(|response| hands_over(&extensions, response.status()))
                    .ok_or(TransportError::Unavailable)?;
                let costs = replay.costs.clone();
                let meter = Meter::new(move |cost| costs.lock().unwrap().push(cost));
                response.extensions_mut().insert(meter);
                Ok(response)
            }
        }))
    }

    /// Each request sent, as `METHOD /path?query`, GitLab's API prefix left out, and the
    /// bare `?` the `gitlab` crate ends a path without a query in.
    fn sent(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| {
                let path = request.uri().path_and_query().unwrap().as_str();
                let path = path.strip_prefix("/api/v4").unwrap_or(path);
                let path = path.strip_suffix('?').unwrap_or(path);
                format!("{} {path}", request.method())
            })
            .collect()
    }

    fn request(&self, index: usize) -> Request<Bytes> {
        self.requests.lock().unwrap()[index].clone()
    }

    /// The JSON body of the `index`th request.
    fn body(&self, index: usize) -> Value {
        let request = self.request(index);
        assert_eq!(request.headers()["content-type"], "application/json");
        serde_json::from_slice(request.body()).unwrap()
    }

    /// The form body of the `index`th request, as the `gitlab` crate sends one.
    fn form(&self, index: usize) -> Vec<(String, String)> {
        let request = self.request(index);
        assert_eq!(
            request.headers()["content-type"],
            "application/x-www-form-urlencoded"
        );
        url::form_urlencoded::parse(request.body())
            .into_owned()
            .collect()
    }
}

fn respond(status: u16, body: Value) -> Response<Bytes> {
    Response::builder()
        .status(StatusCode::from_u16(status).unwrap())
        .header("content-type", "application/json")
        .body(Bytes::from(body.to_string()))
        .unwrap()
}

/// GitLab's empty answer to a deletion.
fn no_content() -> Response<Bytes> {
    Response::builder()
        .status(StatusCode::NO_CONTENT)
        .body(Bytes::new())
        .unwrap()
}

fn not_found() -> Response<Bytes> {
    respond(404, json!({ "message": "404 Not found" }))
}

/// A project as GitLab 19.6 returns it, trimmed to the fields that matter here.
fn project_json(id: u64, group: &str, path: &str) -> Value {
    json!({
        "id": id,
        "name": path,
        "path": path,
        "path_with_namespace": format!("{group}/{path}"),
        "namespace": { "id": 9, "kind": "group", "full_path": group },
        "visibility": "private",
        "archived": false,
        "empty_repo": true,
        "default_branch": "main",
        "description": null,
        "topics": [],
        "repository_object_format": "sha1",
        "issues_access_level": "enabled",
        "marked_for_deletion_on": null,
    })
}

/// The replica as GitLab answers it, with `changes` to its fields.
fn widgets_json(changes: Value) -> Value {
    let mut project = project_json(17, "acme/replicas", "widgets");
    for (field, value) in changes.as_object().unwrap() {
        project[field] = value.clone();
    }
    project
}

/// GitLab's answer about the replica, `acme/replicas/widgets`, id 17.
fn project(changes: Value) -> Response<Bytes> {
    respond(200, widgets_json(changes))
}

fn group() -> Response<Bytes> {
    respond(
        200,
        json!({ "id": 9, "full_path": "acme/replicas", "lfs_enabled": true }),
    )
}

fn gitlab(replay: &Replay) -> Arc<dyn Connector> {
    gitlab_at("https://gitlab.example/", replay)
}

fn gitlab_at(url: &str, replay: &Replay) -> Arc<dyn Connector> {
    start(GitLab::new, context(url, replay))
}

/// In process whatever serves the others: for a test that pauses the clock the connector waits
/// by.
fn gitlab_here(replay: &Replay) -> GitLab {
    GitLab::new(context("https://gitlab.example/", replay))
}

fn context(url: &str, replay: &Replay) -> ConnectorContext {
    ConnectorContext {
        instance: "lab".into(),
        url: Url::parse(url).unwrap(),
        credential: "test".into(),
        credential_kind: "token".into(),
        engine: Default::default(),
        transport: replay.service(),
    }
}

fn widgets() -> ReplicaKey {
    ReplicaKey {
        key: "17".into(),
        path: RepositoryPath {
            owner: "acme/replicas".into(),
            name: "widgets".into(),
        },
    }
}

/// The replica's fields, all but its name at their defaults.
fn fields(name: &str) -> ReplicaRepository {
    ReplicaRepository {
        path: None,
        namespace: None,
        name: name.into(),
        visibility: Visibility::Private,
        archived: None,
        object_format: None,
        default_branch: None,
        features_off: None,
        description: None,
        topics: Vec::new(),
    }
}

/// An update of the replica's fields `mask` names.
fn update(repository: ReplicaRepository, mask: &[&str]) -> WriteItem {
    WriteItem {
        action: Action::Update,
        replica: Some(widgets()),
        copy: None,
        parent: None,
        object: ReplicaObject::Repository(repository),
        mask: mask.iter().map(|field| field.to_string()).collect(),
    }
}

async fn write_one(replay: &Replay, item: WriteItem) -> Result<Written, Outcome> {
    let mut results = gitlab(replay).write(vec![item]).await;
    assert_eq!(results.len(), 1);
    results.remove(0)
}
