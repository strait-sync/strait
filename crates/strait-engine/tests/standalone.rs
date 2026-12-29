// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A connector started on its own (KIT-14): its requests go through what its caller puts
//! around its transport, and reach the forge as a run's would.

#[allow(dead_code)]
mod support;

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::Request;
use strait_engine::Error;
use strait_engine::standalone::Starter;
use strait_sdk::protocol::{Namespace, NamespaceKind, RepositoryPath, Side};
use strait_sdk::transport::{Bucket, HttpService};
use support::{DESTINATION_TOKEN, World};
use tower::ServiceExt;
use tower::util::BoxCloneSyncService;

/// The paths of the requests that go through `transport`.
fn noted(transport: HttpService, paths: &Arc<Mutex<Vec<String>>>) -> HttpService {
    let paths = paths.clone();
    BoxCloneSyncService::new(transport.map_request(move |request: Request<Bytes>| {
        paths.lock().unwrap().push(request.uri().path().to_string());
        request
    }))
}

fn git(at: &Path, args: &[&str]) {
    let mut git = Command::new("git");
    for role in ["AUTHOR", "COMMITTER"] {
        git.env(format!("GIT_{role}_NAME"), "Kit");
        git.env(format!("GIT_{role}_EMAIL"), "kit@example.invalid");
    }
    let output = git.arg("-C").arg(at).args(args).output().unwrap();
    assert!(output.status.success(), "git {args:?}");
}

#[tokio::test]
async fn a_connector_started_alone_asks_through_what_is_around_its_transport() {
    let world = World::new().await;
    let registry = (world.connectors)();
    let starter = Starter::new(&world.config, &registry, &world.pacing);
    let paths = Arc::default();
    let started = starter
        .start("bot", |transport| noted(transport, &paths))
        .unwrap();
    let replicas = Namespace {
        kind: NamespaceKind::Organization,
        login: "replicas".into(),
    };
    let probe = started.connector().probe(&replicas).await.unwrap();
    assert_eq!(probe.account.login, "strait-bot");
    let asked: Vec<String> = world
        .destination
        .requests()
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert!(!asked.is_empty());
    assert_eq!(*paths.lock().unwrap(), asked);
}

#[tokio::test]
async fn its_credential_reaches_the_forge_with_and_without_the_connector() {
    let world = World::new().await;
    world.destination.repository("replicas", "kit");
    let registry = (world.connectors)();
    let starter = Starter::new(&world.config, &registry, &world.pacing);
    let started = starter.start("bot", |transport| transport).unwrap();

    let ask = |transport: HttpService| {
        let url = world.destination.url().join("/api/limits").unwrap();
        let request = Request::get(url.as_str()).extension(Bucket("api"));
        transport.oneshot(request.body(Bytes::new()).unwrap())
    };
    ask(started.transport()).await.unwrap();
    ask(started.anonymous()).await.unwrap();
    let tokens = world.destination.requests().into_iter();
    let tokens: Vec<_> = tokens.map(|request| request.token).collect();
    assert_eq!(tokens, [Some(DESTINATION_TOKEN.to_string()), None]);

    let work = tempfile::tempdir().unwrap();
    git(
        work.path(),
        &["init", "--quiet", "--initial-branch", "main"],
    );
    let commit = ["commit", "--quiet", "--allow-empty", "--message", "Kit"];
    git(work.path(), &commit);
    let to = RepositoryPath {
        owner: "replicas".into(),
        name: "kit".into(),
    };
    let refs = ["main:refs/heads/main"];
    let pushed = started.push(&to, Side::Destination, work.path(), &refs);
    pushed.await.unwrap();
    let held = world.destination.path("replicas", "kit");
    git(
        &held,
        &["rev-parse", "--verify", "--quiet", "refs/heads/main"],
    );
}

#[tokio::test]
async fn a_credential_the_configuration_hasnt_starts_nothing() {
    let world = World::new().await;
    let registry = (world.connectors)();
    let starter = Starter::new(&world.config, &registry, &world.pacing);
    let refused = starter.start("nobody", |transport| transport).err();
    assert!(matches!(refused, Some(Error::Usage(_))));
}
