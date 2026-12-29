// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The engine with the example connector over the wire, as the source and as the destination
//! (PROTO-A11): what it makes of answers that never come or don't read (PROTO-A2, PROTO-A5,
//! PROTO-A10). The connector is behind the harness in this process; the rest of this crate's
//! suite runs with the binary's `connector serve` when CI asks it to
//! ([`strait_sdk::testing::SERVED_BY`]).

#[allow(dead_code)]
mod support;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use jiff::SignedDuration;
use serde_json::Value;
use strait_engine::sync_log::Entry;
use strait_engine::{Registry, Report, run_once};
use strait_fake_forge::FakeForge;
use strait_sdk::Connector;
use strait_sdk::protocol::Handshake;
use strait_sdk::wire::{Session, serve};
use support::World;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex, split};

/// What a line of the connector's becomes on its way to the engine, given the method of the
/// call it answers; none cuts the connection there.
type Tamper = dyn FnMut(Option<&str>, Value) -> Option<Value> + Send;

/// The example connector behind the harness, each of its lines going through `tamper`.
async fn tampered(mut tamper: Box<Tamper>) -> Registry {
    let (engine, near) = duplex(64 * 1024);
    let (far, connector) = duplex(64 * 1024);
    let start = |context| -> Arc<dyn Connector> { Arc::new(FakeForge::new(context)) };
    let (input, output) = split(connector);
    tokio::spawn(serve(strait_fake_forge::manifest(), start, input, output));

    let calls: Arc<Mutex<HashMap<String, String>>> = Arc::default();
    let ((from_engine, mut to_engine), (from_connector, mut to_connector)) =
        (split(near), split(far));
    let called = calls.clone();
    let asking = tokio::spawn(async move {
        let mut lines = BufReader::new(from_engine).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let message: Value = serde_json::from_str(&line).unwrap();
            if let Some(method) = message["method"].as_str() {
                let id = message["id"].to_string();
                called.lock().unwrap().insert(id, method.to_string());
            }
            let _ = to_connector.write_all((line + "\n").as_bytes()).await;
        }
    });
    tokio::spawn(async move {
        let mut lines = BufReader::new(from_connector).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let message: Value = serde_json::from_str(&line).unwrap();
            let method = match message.get("method") {
                None => calls.lock().unwrap().remove(&message["id"].to_string()),
                Some(_) => None,
            };
            let Some(message) = tamper(method.as_deref(), message) else {
                break;
            };
            let _ = to_engine.write_all(format!("{message}\n").as_bytes()).await;
        }
        asking.abort();
    });
    let (input, output) = split(engine);
    let session = Session::connect(input, output, Handshake::current()).await;
    Registry::new().with_session(session.unwrap())
}

async fn untouched() -> Registry {
    tampered(Box::new(|_, message| Some(message))).await
}

async fn run(world: &World, registry: &Registry) -> Report {
    let run = run_once(&world.config, &world.data, registry, &world.pacing);
    run.await.unwrap()
}

/// The titles of the issues of the replica, in number order.
fn copies(world: &World) -> Vec<String> {
    let copies = world.destination.issues("replicas", "widgets");
    copies.into_iter().map(|copy| copy.title).collect()
}

fn open(world: &World, title: &str) {
    let body = Some("Text\nwith \"lines\" and #1");
    world
        .source
        .open_issue("acme", "widgets", "ada", title, body);
}

#[tokio::test(flavor = "multi_thread")]
async fn both_roles_replicate_over_the_wire() {
    let world = World::new().await;
    open(&world, "First");
    open(&world, "Second");
    let registry = untouched().await;

    let report = run(&world, &registry).await;
    assert_eq!(
        (report.provisioned, report.issues_created, report.failures),
        (1, 2, 0),
        "{report:?}"
    );
    assert!(report.refs_pushed > 0, "{report:?}");
    assert_eq!(copies(&world), ["First", "Second"]);
    let body = world.destination.issues("replicas", "widgets")[1]
        .body
        .clone();
    assert!(body.unwrap().contains("Text\nwith \"lines\" and #1"));

    // Nothing changed, so nothing is written again.
    let again = run(&world, &registry).await;
    let written = (again.issues_created, again.issues_updated, again.failures);
    assert_eq!(written, (0, 0, 0), "{again:?}");
}

/// PROTO-A5: the schema has `7.0` an integer, and the types don't.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_the_types_dont_take_is_a_protocol_error_and_moves_no_cursor() {
    let world = World::new().await;
    open(&world, "First");
    run(&world, &untouched().await).await;
    open(&world, "Second");
    world.clock.advance(SignedDuration::from_mins(10));

    let floats = tampered(Box::new(|method, mut message| {
        if method == Some("list") {
            let snapshots = message["result"]["snapshots"].as_array_mut();
            for snapshot in snapshots.into_iter().flatten() {
                if let Some(number) = snapshot["data"]["number"].as_u64() {
                    snapshot["data"]["number"] = (number as f64).into();
                }
            }
        }
        Some(message)
    }))
    .await;
    let report = run(&world, &floats).await;
    assert!(report.failures > 0, "{report:?}");
    assert_eq!(copies(&world), ["First"]);

    // The next read starts where the last good one ended.
    world.clock.advance(SignedDuration::from_mins(10));
    let report = run(&world, &untouched().await).await;
    assert_eq!(
        (report.issues_created, report.failures),
        (1, 0),
        "{report:?}"
    );
    assert_eq!(copies(&world), ["First", "Second"]);
}

/// PROTO-A10: the batch whose answer never came is sent again, and writes nothing twice.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_whose_answer_was_lost_converges() {
    let world = World::new().await;
    run(&world, &untouched().await).await;
    open(&world, "First");
    open(&world, "Second");
    world.clock.advance(SignedDuration::from_mins(10));

    // The connector writes, and is gone before it says so.
    let lost = tampered(Box::new(|method, message| {
        (method != Some("write")).then_some(message)
    }))
    .await;
    let report = run(&world, &lost).await;
    assert_eq!(report.issues_created, 0, "{report:?}");
    assert!(!copies(&world).is_empty(), "the forge has what it was sent");
    assert!(
        world
            .statuses("issue")
            .iter()
            .all(|status| status != "failed"),
        "{:?}",
        world.statuses("issue")
    );

    let registry = untouched().await;
    for _ in 0..3 {
        world.clock.advance(SignedDuration::from_hours(2));
        run(&world, &registry).await;
    }
    assert_eq!(copies(&world), ["First", "Second"]);
}

/// What an outage of the destination leaves on record of an issue to create, then what the
/// replica holds once it is over.
async fn outage(registry: &Registry) -> (Report, Vec<String>, Vec<Entry>, Vec<String>) {
    let world = World::new().await;
    run(&world, registry).await;
    open(&world, "First");
    world.clock.advance(SignedDuration::from_mins(10));
    world.break_creates("/issues", "First");
    let report = run(&world, registry).await;
    let entries = world.log().into_iter().map(|logged| logged.entry);
    let (statuses, entries) = (world.statuses("issue"), entries.collect());

    world.destination.accept_writes();
    world.clock.advance(SignedDuration::from_hours(2));
    run(&world, registry).await;
    (report, statuses, entries, copies(&world))
}

/// PROTO-A2: the engine records a `503` of the destination as `unavailable`, as it does in
/// process, and no message to the connector or from it says that word.
#[tokio::test(flavor = "multi_thread")]
async fn an_outage_is_recorded_as_in_process_and_never_crosses_as_unavailable() {
    let crossed: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = crossed.clone();
    let registry = tampered(Box::new(move |_, message| {
        seen.lock().unwrap().push(message.to_string());
        Some(message)
    }))
    .await;
    let wired = outage(&registry).await;
    let here = Registry::new().with(strait_fake_forge::manifest, |context| {
        Arc::new(FakeForge::new(context))
    });
    assert_eq!(wired, outage(&here).await);
    let (report, _, _, copies) = wired;
    assert_eq!(
        (report.issues_created, report.failures),
        (0, 1),
        "{report:?}"
    );
    assert_eq!(copies, ["First"], "nothing set it aside");

    let crossed = crossed.lock().unwrap();
    assert!(
        crossed
            .iter()
            .any(|line| line.contains(r#""kind":"unanswered""#))
    );
    assert!(!crossed.iter().any(|line| line.contains("unavailable")));
}
