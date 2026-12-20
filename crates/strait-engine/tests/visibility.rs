// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A replica's visibility, from a fake-forge source to a fake-forge destination: the
//! source's, lowered to the destination's ceiling; created private and widened last, or at
//! its final visibility with signposting first; a narrowing written first, an archived
//! replica unarchived, narrowed and archived again; a failed narrowing halting the
//! repository; and an instance forcing private repositories downgrading the widening
//! capability once (ticket #14: ENG-60, ENG-61, GIT-30, FJ-18, ST-12; ENG-A16, CLI-A7,
//! FJ-A3, GIT-A10 and ST-A3 in part).

#[allow(dead_code)]
mod support;

use std::sync::{Arc, Mutex};

use jiff::SignedDuration;
use strait_engine::sync_log::Kind;
use strait_fake_forge::Forge;
use strait_sdk::model::Visibility;
use support::World;

/// The replica's row in the sync state: its authority state, since when, why it is
/// stopped, the sync-log entry that halted it, and the visibility Strait gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    state: String,
    since: String,
    reason: Option<String>,
    halted_by: Option<i64>,
    visibility: String,
}

fn row(world: &World) -> Row {
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row(
            "SELECT state, since, reason, halted_by, visibility FROM authority
             WHERE repository = ?1",
            [world.origin("widgets").key],
            |row| {
                Ok(Row {
                    state: row.get(0)?,
                    since: row.get(1)?,
                    reason: row.get(2)?,
                    halted_by: row.get(3)?,
                    visibility: row.get(4)?,
                })
            },
        )
        .unwrap()
}

/// The capability rows the sync state holds: scope, capability, value, source and reason.
fn capabilities(world: &World) -> Vec<(String, String, String, String, String)> {
    let connection = rusqlite::Connection::open(world.dir.join("data/state.sqlite")).unwrap();
    let mut statement = connection
        .prepare("SELECT scope, capability, value, source, reason FROM capabilities")
        .unwrap();
    statement
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn replica_visibility(world: &World) -> Visibility {
    world
        .destination
        .get("replicas", "widgets")
        .unwrap()
        .visibility
}

/// The replica as the destination held it when each API request reached it, with the
/// request: its method and path, whether it was archived and its visibility.
type Seen = Arc<Mutex<Vec<(String, String, bool, Option<Visibility>)>>>;

fn watch(forge: &Forge) -> Seen {
    let seen: Seen = Arc::default();
    let (watched, into) = (forge.clone(), seen.clone());
    forge.on_api_request(move |method, path| {
        let replica = watched.get("replicas", "widgets");
        into.lock().unwrap().push((
            method.to_string(),
            path.to_string(),
            replica.as_ref().is_some_and(|replica| replica.archived),
            replica.map(|replica| replica.visibility),
        ));
    });
    seen
}

/// The edits of the replica the destination received, as the replica stood before each.
fn edits(seen: &Seen) -> Vec<(bool, Option<Visibility>)> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|(method, path, ..)| {
            method == "PATCH" && path == "/api/repositories/replicas/widgets"
        })
        .map(|(_, _, archived, visibility)| (*archived, *visibility))
        .collect()
}

/// The source makes acme's widgets private.
fn narrow_source(world: &World) {
    world
        .source
        .update_repository("acme", "widgets", |widgets| {
            widgets.visibility = Visibility::Private;
        });
}

/// GIT-28 step 7 (CLI-A7 part): under a `public` ceiling, a public source's replica is
/// created private, and widened only once everything else landed.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_is_created_private_and_widened_to_its_ceiling_last() {
    let world = World::with("ceiling = \"public\"").await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "One", Some("text"));
    let seen = watch(&world.destination);
    let report = world.run_once().await;
    assert_eq!(report.failures, 0);
    assert_eq!(report.widened, 1);
    assert_eq!(replica_visibility(&world), Visibility::Public);
    let row = row(&world);
    assert_eq!(
        (row.state.as_str(), row.visibility.as_str()),
        ("replicating", "public")
    );

    // Every request found the replica private, or not created yet: the widening was the
    // last one.
    let seen = seen.lock().unwrap().clone();
    assert!(
        seen.iter()
            .all(|(.., visibility)| *visibility != Some(Visibility::Public)),
        "{seen:#?}"
    );
    let (method, path, ..) = seen.last().unwrap();
    assert_eq!(
        (method.as_str(), path.as_str()),
        ("PATCH", "/api/repositories/replicas/widgets")
    );

    // Under the default ceiling, the same source's replica stays private, capped.
    let world = World::new().await;
    let report = world.run_once().await;
    assert_eq!((report.widened, report.capped), (0, 1));
    assert_eq!(replica_visibility(&world), Visibility::Private);
}

/// GIT-30, GIT-A10 and CLI-A7 (part): with `create_private` off, as on Codeberg, a public
/// replica is created public, and signposting is set before any of the source's refs is
/// pushed; nothing is widened.
#[tokio::test(flavor = "multi_thread")]
async fn without_create_private_a_replica_is_created_at_its_final_visibility_signposted_first() {
    let world = World::with(
        "ceiling = \"public\"\n[syncs.main.destinations.home.protections]\ncreate_private = false",
    )
    .await;
    let seen = watch(&world.destination);
    let report = world.run_once().await;
    assert_eq!((report.failures, report.widened), (0, 0));
    assert_eq!(replica_visibility(&world), Visibility::Public);

    // Created public: the settings found it so.
    assert_eq!(edits(&seen), [(false, Some(Visibility::Public))]);
    // The marker is pushed first, as ever (GIT-20), and carries none of the source's
    // content; the settings, the website among them, land before the refs.
    let requests: Vec<_> = world
        .destination
        .requests()
        .into_iter()
        .map(|request| (request.method.to_string(), request.path))
        .filter(|(method, path)| {
            method != "GET"
                && (path.contains("git-receive-pack")
                    || path == "/api/repositories/replicas/widgets"
                    || path.starts_with("/api/namespaces/replicas/repositories"))
        })
        .collect();
    let order: Vec<&str> = requests
        .iter()
        .map(|(method, path)| match (method.as_str(), path.as_str()) {
            ("POST", path) if path.starts_with("/api/namespaces") => "create",
            ("PATCH", _) => "settings",
            ("POST", path) if path.contains("git-receive-pack") => "push",
            _ => "other",
        })
        .collect();
    assert_eq!(order, ["create", "push", "settings", "push"]);
    let website = world
        .destination
        .get("replicas", "widgets")
        .unwrap()
        .website;
    assert!(website.is_some_and(|website| website.ends_with("/acme/widgets")));
}

/// ENG-A16 (part): the source goes private; the archived public replica is unarchived,
/// narrowed and archived again, before anything else is written to the destination.
#[tokio::test(flavor = "multi_thread")]
async fn an_archived_replica_is_unarchived_narrowed_and_archived_again_first() {
    let world = World::with("ceiling = \"public\"").await;
    world.run_once().await;
    assert_eq!(replica_visibility(&world), Visibility::Public);

    world
        .destination
        .update_repository("replicas", "widgets", |replica| replica.archived = true);
    narrow_source(&world);
    world
        .source
        .open_issue("acme", "widgets", "ada", "After", Some("text"));
    world.clock.advance(SignedDuration::from_mins(5));
    let seen = watch(&world.destination);
    let report = world.run_once().await;
    assert_eq!(report.narrowed, 1);
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert!(replica.archived);
    assert_eq!(replica.visibility, Visibility::Private);
    assert_eq!(row(&world).visibility, "private");

    // Read, unarchived, narrowed, archived again, as the replica stood before each edit.
    assert_eq!(
        edits(&seen)[..3],
        [
            (true, Some(Visibility::Public)),
            (false, Some(Visibility::Public)),
            (false, Some(Visibility::Private)),
        ]
    );
    // Nothing reached the destination's API before the narrowing but its own reads.
    let seen = seen.lock().unwrap().clone();
    let first_edit = seen
        .iter()
        .position(|(method, ..)| method == "PATCH")
        .unwrap();
    assert!(
        seen[..first_edit]
            .iter()
            .all(|(method, ..)| method == "GET"),
        "{seen:#?}"
    );
}

/// ENG-A16 (part), ST-12: a narrowing the destination refuses halts the repository, with
/// the sync-log entry that caused it; nothing more is written to it, and its `since` stays.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_narrowing_halts_the_repository() {
    let world = World::with("ceiling = \"public\"").await;
    world.run_once().await;

    world.destination.refuse_visibility_changes(true);
    narrow_source(&world);
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(report.halted, 1);
    let halted = row(&world);
    assert_eq!(halted.state, "halted");
    let entry = world
        .log()
        .into_iter()
        .find(|logged| logged.entry.kind == Kind::Halted)
        .unwrap();
    assert_eq!(halted.halted_by, Some(entry.id));
    assert_eq!(entry.entry.origin, Some(world.origin("widgets")));
    assert_eq!(entry.entry.field.as_deref(), Some("visibility"));
    // The replica is looser than its source: only a person resolves it.
    assert_eq!(replica_visibility(&world), Visibility::Public);

    // Halted stays halted, from the same time, and nothing is written to it.
    world
        .source
        .open_issue("acme", "widgets", "ada", "After", Some("text"));
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.halted, report.issues_created), (0, 0));
    assert_eq!(row(&world), halted);
    assert_eq!(
        world
            .log()
            .iter()
            .filter(|logged| logged.entry.kind == Kind::Halted)
            .count(),
        1
    );
}

/// FJ-A3 (part): an instance forcing private repositories keeps a widened replica private;
/// the widening capability is downgraded for the instance once, and never asked again.
#[tokio::test(flavor = "multi_thread")]
async fn a_widening_the_destination_drops_downgrades_the_capability_once() {
    let world = World::with("ceiling = \"public\"").await;
    world.destination.force_private(true);
    let report = world.run_once().await;
    assert_eq!((report.failures, report.widened, report.capped), (0, 0, 1));
    assert_eq!(replica_visibility(&world), Visibility::Private);
    let row_after = row(&world);
    assert_eq!(
        (row_after.state.as_str(), row_after.visibility.as_str()),
        ("replicating", "private")
    );
    let downgraded = vec![(
        "beta".to_string(),
        "repository.visibility".to_string(),
        "downgraded".to_string(),
        "outcome".to_string(),
        "dropped".to_string(),
    )];
    assert_eq!(capabilities(&world), downgraded);
    let entries = |world: &World| {
        world
            .log()
            .into_iter()
            .filter(|logged| logged.entry.kind == Kind::Capability)
            .map(|logged| (logged.entry.scope, logged.entry.field))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        entries(&world),
        [(Some("beta".into()), Some("repository.visibility".into()))]
    );

    // The next cycle asks for no widening, and records nothing again.
    world.clock.advance(SignedDuration::from_mins(5));
    let seen = watch(&world.destination);
    world.run_once().await;
    assert!(edits(&seen).is_empty(), "{:?}", edits(&seen));
    assert_eq!(capabilities(&world), downgraded);
    assert_eq!(entries(&world).len(), 1);
}

/// FJ-A3 (part): a public create the instance made private is the same downgrade.
#[tokio::test(flavor = "multi_thread")]
async fn a_public_create_the_destination_keeps_private_downgrades_the_capability() {
    let world = World::with(
        "ceiling = \"public\"\n[syncs.main.destinations.home.protections]\ncreate_private = false",
    )
    .await;
    world.destination.force_private(true);
    let report = world.run_once().await;
    assert_eq!((report.failures, report.capped), (0, 1));
    assert_eq!(replica_visibility(&world), Visibility::Private);
    assert_eq!(row(&world).visibility, "private");
    assert_eq!(capabilities(&world).len(), 1);
}

/// ENG-61, ENG-7: a narrowing the destination failed to take, here a `503`, is written
/// again next cycle, and until it lands nothing else of its repository reaches the replica,
/// which is looser than its source meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_reaches_a_replica_whose_narrowing_waits() {
    let world = World::with("ceiling = \"public\"").await;
    world.run_once().await;

    narrow_source(&world);
    world
        .source
        .open_issue("acme", "widgets", "ada", "Private now", Some("secret"));
    let before = world.commit_on_source("private-now");
    let failing = world.destination.clone();
    world.destination.on_api_request(move |method, path| {
        if method == "PATCH" && path == "/api/repositories/replicas/widgets" {
            failing.answer_api([strait_fake_forge::Answer::Unavailable(503)]);
        }
    });
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.narrowed, report.halted), (0, 0));
    assert!(report.failures > 0);
    assert_eq!(replica_visibility(&world), Visibility::Public);
    assert_eq!(
        report.issues_created, 0,
        "no issue reaches the public replica"
    );
    let main = support::refs(&world.replica())["refs/heads/main"].clone();
    assert_ne!(main, before, "no commit reaches the public replica");
    assert_eq!(row(&world).state, "replicating");

    world.destination.on_api_request(|_, _| {});
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.narrowed, report.issues_created), (1, 1));
    assert_eq!(replica_visibility(&world), Visibility::Private);
    assert_eq!(support::refs(&world.replica())["refs/heads/main"], before);
}
