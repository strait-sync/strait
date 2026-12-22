// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Provisioning and cursors from a fake-forge source to a fake-forge destination: writes in
//! the order of GIT-28, the replica `replicating` only once its issues are written, cursors
//! at the source's own time, and a cycle replayed after a crash at any point (ticket #21:
//! ENG-18, ENG-19, GIT-28, GH-27, GH-41; GIT-A10, GH-A10, ENG-A5 and ST-A4 in part).

#[allow(dead_code)]
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use http::Method;
use jiff::SignedDuration;
use strait_fake_forge::{Answer, Forge};
use support::{T0, World};

fn titles(world: &World) -> Vec<String> {
    world
        .destination
        .issues("replicas", "widgets")
        .into_iter()
        .map(|issue| issue.title)
        .collect()
}

/// The replica's authority state, as the sync state records it.
fn authority(world: &World) -> Option<String> {
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row("SELECT state FROM authority", [], |row| row.get(0))
        .ok()
}

/// The destination's writes, each named by its GIT-28 step, consecutive repeats once.
fn steps(forge: &Forge) -> Vec<String> {
    let mut steps: Vec<String> = Vec::new();
    for request in forge.requests() {
        let path = request.path.split('?').next().unwrap().to_string();
        let step = match (request.method.as_str(), path.as_str()) {
            ("POST", "/api/namespaces/replicas/repositories") => "create the repository",
            ("PATCH", "/api/repositories/replicas/widgets") => "settings and signposting",
            ("POST", "/git/replicas/widgets.git/git-receive-pack") => "push",
            ("POST", "/api/repositories/replicas/widgets/issues") => "create an issue",
            ("PUT", lock) if lock.ends_with("/lock") => "lock an issue",
            _ => continue,
        };
        if steps.last().map(String::as_str) != Some(step) {
            steps.push(step.to_string());
        }
    }
    steps
}

/// GIT-A10 (part): the replica is created, marked, set up and signposted, its refs pushed,
/// then its issues written in source-number order; it is `replicating` only once they are.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_is_provisioned_in_order_and_replicating_once_its_issues_are_written() {
    let world = World::new().await;
    for title in ["One", "Two"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, Some("text"));
    }
    // The first create fails: provisioning stops short of its issues.
    fail_once(&world, |method, path| {
        method == Method::POST && path == "/api/repositories/replicas/widgets/issues"
    });
    let report = world.run_once().await;
    assert_eq!(report.issues_created, 0);
    assert_eq!(authority(&world).as_deref(), Some("provisioning"));

    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.issues_created, report.failures), (2, 0));
    assert_eq!(titles(&world), ["One", "Two"]);
    assert_eq!(authority(&world).as_deref(), Some("replicating"));
    assert_eq!(
        steps(&world.destination),
        [
            "create the repository",
            // refs/strait/replica, before anything else lands (GIT-20).
            "push",
            "settings and signposting",
            "push",
            "create an issue",
            // The second pass resumes provisioning: its settings again, then the issues.
            "settings and signposting",
            "create an issue",
            "lock an issue",
            "create an issue",
            "lock an issue",
        ]
    );
}

/// Makes the destination answer `503` to the first API request `matches` picks, once.
fn fail_once(world: &World, matches: impl Fn(&Method, &str) -> bool + Send + Sync + 'static) {
    let destination = world.destination.clone();
    let failed = AtomicBool::new(false);
    world.destination.on_api_request(move |method, path| {
        if matches(method, path) && !failed.swap(true, Ordering::SeqCst) {
            destination.answer_api([Answer::Unavailable(503)]);
        }
    });
}

/// The issue creates the destination served.
fn creates(world: &World) -> usize {
    world
        .destination
        .requests()
        .into_iter()
        .filter(|request| {
            request.method == Method::POST
                && request.path == "/api/repositories/replicas/widgets/issues"
        })
        .count()
}

/// GIT-28: when a step before the issues fails, such as the replica's settings and
/// signposting, no issue is written before it lands.
#[tokio::test(flavor = "multi_thread")]
async fn issues_wait_for_the_replicas_settings_and_signposting() {
    let world = World::new().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "One", Some("text"));
    world.clock.advance(SignedDuration::from_mins(1));
    fail_once(&world, |method, path| {
        method == Method::PATCH && path == "/api/repositories/replicas/widgets"
    });
    let report = world.run_once().await;
    assert_eq!(report.issues_created, 0);
    assert_eq!(creates(&world), 0);
    assert_eq!(authority(&world).as_deref(), Some("provisioning"));

    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.issues_created, report.failures), (1, 0));
    assert_eq!(authority(&world).as_deref(), Some("replicating"));
}

/// ENG-83 (part): a created issue whose lock call fails is recorded, never created again;
/// the next pass locks it.
#[tokio::test(flavor = "multi_thread")]
async fn a_created_issue_whose_lock_call_fails_is_locked_next_pass_never_created_again() {
    let world = World::new().await;
    for title in ["One", "Two"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, Some("text"));
    }
    world.clock.advance(SignedDuration::from_mins(1));
    fail_once(&world, |method, path| {
        method == Method::PUT && path == "/api/repositories/replicas/widgets/issues/1/lock"
    });
    let report = world.run_once().await;
    assert_eq!(report.failures, 1, "{report:?}");
    assert_eq!(titles(&world), ["One", "Two"]);
    assert!(!world.destination.issues("replicas", "widgets")[0].locked);
    assert_eq!(authority(&world).as_deref(), Some("provisioning"));

    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(titles(&world), ["One", "Two"]);
    assert_eq!(creates(&world), 2);
    assert!(
        world
            .destination
            .issues("replicas", "widgets")
            .iter()
            .all(|copy| copy.locked)
    );
    assert_eq!(authority(&world).as_deref(), Some("replicating"));

    // Then nothing is written.
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.issues_created, report.issues_updated), (0, 0));
}

/// ENG-83 (part): a created issue whose re-read fails is recorded, never created again; the
/// next pass writes it again as an update, which re-reads it.
#[tokio::test(flavor = "multi_thread")]
async fn a_created_issue_whose_re_read_fails_is_never_created_again() {
    let world = World::new().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "One", Some("text"));
    world.clock.advance(SignedDuration::from_mins(1));
    fail_once(&world, |method, path| {
        method == Method::GET && path == "/api/repositories/replicas/widgets/issues/1"
    });
    let report = world.run_once().await;
    assert_eq!(report.failures, 1, "{report:?}");
    assert_eq!(titles(&world), ["One"]);

    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(titles(&world), ["One"]);
    assert_eq!(creates(&world), 1);
    assert_eq!(authority(&world).as_deref(), Some("replicating"));

    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.issues_created, report.issues_updated), (0, 0));
}

/// GIT-A10 (part), GH-A10: an issue edited while its replica is provisioned, in the second
/// the pass started, reaches its copy on the next pass.
#[tokio::test(flavor = "multi_thread")]
async fn a_source_change_made_mid_provisioning_reaches_the_replica_afterwards() {
    let world = World::new().await;
    for title in ["One", "Two"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, Some("text"));
    }
    let source = world.source.clone();
    let edited = AtomicBool::new(false);
    world.destination.on_api_request(move |method, path| {
        if method == Method::POST
            && path == "/api/repositories/replicas/widgets/issues"
            && !edited.swap(true, Ordering::SeqCst)
        {
            source.edit_issue("acme", "widgets", 2, |issue| {
                issue.title = "Two, edited mid-provisioning".into();
            });
        }
    });
    world.run_once().await;
    assert_eq!(titles(&world), ["One", "Two"]);

    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.issues_updated, report.failures), (1, 0));
    assert_eq!(titles(&world), ["One", "Two, edited mid-provisioning"]);
}

/// GH-27: a repository's first read is preceded by `cursor_now`, and the window it gives is
/// the one the next read starts from, even when the listing was answered later.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_read_keeps_the_cursor_taken_before_it() {
    let world = World::new().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "One", Some("text"));
    let clock = world.clock.clone();
    let moved = AtomicBool::new(false);
    world.source.on_api_request(move |method, path| {
        if method == Method::GET
            && path == "/api/repositories/acme/widgets/issues"
            && !moved.swap(true, Ordering::SeqCst)
        {
            clock.advance(SignedDuration::from_mins(1));
        }
    });
    world.run_once().await;
    world.clock.advance(SignedDuration::from_mins(5));
    world.run_once().await;

    let listings: Vec<String> = world
        .source
        .requests()
        .into_iter()
        .map(|request| request.path)
        .filter(|path| path.starts_with("/api/repositories/acme/widgets/issues?"))
        .collect();
    assert_eq!(listings.len(), 2, "{listings:?}");
    assert!(!listings[0].contains("since="), "{}", listings[0]);
    let taken = T0.to_string().replace(':', "%3A");
    assert!(
        listings[1].contains(&format!("since={taken}")),
        "the window starts when `cursor_now` was answered, {taken}: {}",
        listings[1]
    );
}

/// The source holds three issues, updated a minute before the pass, so that a cursor kept
/// too early would skip them.
async fn three_issues() -> World {
    let world = World::new().await;
    for title in ["One", "Two", "Three"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, Some("text"));
    }
    world.clock.advance(SignedDuration::from_mins(1));
    world
}

/// Runs a pass whose `forge` never answers its `index`th API request (from 0), standing for
/// a crash then: the pass stops there. Returns whether it reached that request.
async fn crash_at(world: &World, forge: &Forge, index: usize) -> bool {
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = seen.clone();
    forge.on_api_request(move |_, _| {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    forge
        .answer_api(std::iter::repeat_n(Answer::Serve, index).chain(std::iter::once(Answer::Hang)));
    let reached = async {
        while seen.load(Ordering::SeqCst) <= index {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        _ = world.run_once() => false,
        () = reached => true,
    }
}

/// ENG-A5, ST-A4 (part): a pass that stops at any source or destination request, replayed,
/// leaves every issue copied once, nothing written twice: the cursors never passed an
/// issue whose fingerprint wasn't recorded. A crash inside one item's own calls, after the
/// destination took its create, is pending rows' (#43, ENG-83).
#[tokio::test(flavor = "multi_thread")]
async fn a_pass_replayed_after_a_crash_at_any_point_writes_nothing_twice() {
    // The requests of a pass that doesn't crash, to know where one can.
    let clean = three_issues().await;
    clean.run_once().await;
    let destination_requests = clean.destination.requests();
    let within_an_item = |index: usize| {
        if index == 0 {
            return false;
        }
        let request = &destination_requests[index];
        let previous = &destination_requests[index - 1];
        let continues = request.method == Method::PUT
            || (request.method == Method::GET && previous.method != Method::GET);
        continues && request.path.contains("/issues/")
    };
    let api = |requests: Vec<strait_fake_forge::Recorded>| {
        requests
            .into_iter()
            .filter(|request| request.path.starts_with("/api/"))
            .count()
    };
    let source_points = api(clean.source.requests());
    let destination_api: Vec<usize> = destination_requests
        .iter()
        .enumerate()
        .filter(|(_, request)| request.path.starts_with("/api/"))
        .map(|(index, _)| index)
        .collect();

    let mut crashes = Vec::new();
    for index in 0..source_points {
        crashes.push(("source", index));
    }
    for (index, &at) in destination_api.iter().enumerate() {
        if !within_an_item(at) {
            crashes.push(("destination", index));
        }
    }
    assert!(crashes.len() > 10, "{crashes:?}");

    for (side, index) in crashes {
        let world = three_issues().await;
        let forge = if side == "source" {
            &world.source
        } else {
            &world.destination
        };
        assert!(
            crash_at(&world, forge, index).await,
            "the pass reached {side} request {index}"
        );
        forge.on_api_request(|_, _| {});

        world.clock.advance(SignedDuration::from_mins(5));
        let report = world.run_once().await;
        assert_eq!(
            report.failures, 0,
            "after a crash at {side} request {index}"
        );
        assert_eq!(
            titles(&world),
            ["One", "Two", "Three"],
            "after a crash at {side} request {index}"
        );
        let creates = world
            .destination
            .requests()
            .into_iter()
            .filter(|request| {
                request.method == Method::POST && request.path.ends_with("/widgets/issues")
            })
            .count();
        // The hung request was never served; every other create once.
        assert!(
            creates <= 4,
            "{creates} creates after a crash at {side} request {index}"
        );

        // And a pass after that writes nothing.
        world.clock.advance(SignedDuration::from_mins(5));
        let report = world.run_once().await;
        assert_eq!(
            (report.issues_created, report.issues_updated),
            (0, 0),
            "after a crash at {side} request {index}"
        );
    }
}

/// A protection switched on reaches the replicas there already are, once: their settings
/// are written again when what they are to be changed (ENG-67).
#[tokio::test]
async fn a_protection_switched_on_reaches_an_existing_replica() {
    let mut world =
        World::with("[syncs.main.destinations.home.protections]\nfeatures_off = false").await;
    world.run_once().await;
    let features_off = |world: &World| {
        let replica = world.destination.get("replicas", "widgets").unwrap();
        replica.features_off
    };
    assert!(!features_off(&world));

    let sync = world.config.syncs.get_mut("main").unwrap();
    let home = sync.destinations.get_mut("home").unwrap();
    home.protections.features_off = true;
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert!(features_off(&world));

    let edits = |world: &World| {
        let requests = world.destination.requests();
        let edits = requests.iter().filter(|request| request.method == "PATCH");
        edits.count()
    };
    let before = edits(&world);
    world.run_once().await;
    assert_eq!(edits(&world), before, "written once");
}
