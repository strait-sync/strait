// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A destination's selection, from a fake-forge source to a fake-forge destination: its
//! `include` and `exclude` rules, a repository leaving it narrowed first and then
//! `stopped` with its state kept, matching again resuming it, `auto_join` off leaving a new
//! repository waiting, and an included fork made a plain repository (ticket #14: ENG-58,
//! ENG-59, ENG-61, ST-12; CLI-A7, ENG-A16 and ST-A3 in part).

#[allow(dead_code)]
mod support;

use jiff::SignedDuration;
use strait_engine::config::Rule;
use strait_engine::sync_log::Kind;
use strait_engine::{Daemon, Stop};
use strait_sdk::model::Visibility;
use support::{World, registry};

/// A replica's authority state, since when, and why it is stopped.
fn authority(world: &World, name: &str) -> Option<(String, String, Option<String>)> {
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row(
            "SELECT state, since, reason FROM authority WHERE repository = ?1",
            [world.origin(name).key],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .ok()
}

fn state(world: &World, name: &str) -> Option<String> {
    authority(world, name).map(|(state, ..)| state)
}

/// The destination of the world's sync, to change its keys between runs.
fn home(world: &mut World) -> &mut strait_engine::config::Destination {
    world
        .config
        .syncs
        .get_mut("main")
        .unwrap()
        .destinations
        .get_mut("home")
        .unwrap()
}

/// Whether the source forge served any Git request for `acme/<name>` since `seen`.
fn fetched(world: &World, name: &str, seen: &mut usize) -> bool {
    let requests = world.source.requests();
    let prefix = format!("/git/acme/{name}.git");
    let fetched = requests[*seen..]
        .iter()
        .any(|request| request.path.starts_with(&prefix));
    *seen = requests.len();
    fetched
}

fn replica_main(world: &World) -> String {
    support::refs(&world.replica())["refs/heads/main"].clone()
}

/// CLI-A7 (part): `include = [{ visibility = "public" }]` and `exclude = [{ name = "tmp-*"
/// }]` take the public repositories but those named `tmp-…`, and nothing else is read.
#[tokio::test(flavor = "multi_thread")]
async fn include_and_exclude_rules_select_as_they_say_and_nothing_else_is_read() {
    let world = World::with(
        "ceiling = \"public\"\ninclude = [{ visibility = \"public\" }]\nexclude = [{ name = \"tmp-*\" }]",
    )
    .await;
    world.source.repository("acme", "tmp-scratch");
    world.source.repository("acme", "secret");
    world.source.update_repository("acme", "secret", |secret| {
        secret.visibility = Visibility::Private;
    });
    let report = world.run_once().await;
    assert_eq!(report.failures, 0);
    assert_eq!((report.provisioned, report.not_selected), (1, 2));
    assert!(world.destination.get("replicas", "widgets").is_some());
    for name in ["tmp-scratch", "secret"] {
        assert!(world.destination.get("replicas", name).is_none(), "{name}");
        assert_eq!(state(&world, name), None, "{name}");
        assert!(!fetched(&world, name, &mut 0), "{name} isn't read");
    }
    assert!(fetched(&world, "widgets", &mut 0));
}

/// ENG-59, ST-A3 (part): a repository a rule leaves out is `stopped`, its replica and its
/// state kept as they are and its source no longer read; matching again resumes it, and
/// what the source did meanwhile reaches the replica.
#[tokio::test(flavor = "multi_thread")]
async fn a_repository_leaving_the_selection_is_stopped_and_resumes_when_it_matches_again() {
    let mut world = World::new().await;
    world.run_once().await;
    assert_eq!(state(&world, "widgets").as_deref(), Some("replicating"));
    let before = replica_main(&world);

    home(&mut world).exclude = Some(vec![Rule {
        name: Some("widgets".into()),
        ..Rule::default()
    }]);
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(report.stopped, 1);
    let stopped = authority(&world, "widgets").unwrap();
    assert_eq!(
        (stopped.0.as_str(), stopped.2.as_deref()),
        ("stopped", Some("deselected"))
    );
    assert!(
        world.destination.get("replicas", "widgets").is_some(),
        "kept"
    );

    // While stopped, the source isn't read and nothing is written, and `since` stays.
    let tip = world.commit_on_source("meanwhile");
    world
        .source
        .open_issue("acme", "widgets", "ada", "Meanwhile", Some("text"));
    let mut seen = world.source.requests().len();
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.stopped, report.issues_created), (0, 0));
    assert!(!fetched(&world, "widgets", &mut seen));
    assert_eq!(replica_main(&world), before);
    assert_eq!(authority(&world, "widgets").unwrap(), stopped);

    // Matching again resumes it, with what the source did meanwhile.
    home(&mut world).exclude = None;
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(report.resumed, 1);
    assert_eq!(state(&world, "widgets").as_deref(), Some("replicating"));
    assert_eq!(replica_main(&world), tip);
    assert_eq!(report.issues_created, 1);
}

/// ENG-A16 (part), ENG-61: a repository whose narrowing takes it out of a public-only
/// selection is narrowed first, then `stopped`; public again, it resumes and is widened.
#[tokio::test(flavor = "multi_thread")]
async fn a_repository_its_narrowing_takes_out_is_narrowed_then_stopped() {
    let world = World::with("ceiling = \"public\"\ninclude = [{ visibility = \"public\" }]").await;
    world.run_once().await;
    let replica = || world.destination.get("replicas", "widgets").unwrap();
    assert_eq!(replica().visibility, Visibility::Public);

    world
        .source
        .update_repository("acme", "widgets", |widgets| {
            widgets.visibility = Visibility::Private;
        });
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.narrowed, report.stopped), (1, 1));
    assert_eq!(replica().visibility, Visibility::Private);
    let (state, _, reason) = authority(&world, "widgets").unwrap();
    assert_eq!(
        (state.as_str(), reason.as_deref()),
        ("stopped", Some("cannot_hold"))
    );

    world
        .source
        .update_repository("acme", "widgets", |widgets| {
            widgets.visibility = Visibility::Public;
        });
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.resumed, report.widened), (1, 1));
    assert_eq!(state_of(&world), "replicating");
    assert_eq!(replica().visibility, Visibility::Public);
}

fn state_of(world: &World) -> String {
    state(world, "widgets").unwrap()
}

/// ENG-58: with `auto_join` off, the repositories the destination's first cycle found are
/// provisioned, and one created later waits, reported, until `auto_join` is on.
#[tokio::test(flavor = "multi_thread")]
async fn with_auto_join_off_a_new_repository_waits() {
    let mut world = World::with("auto_join = false").await;
    let report = world.run_once().await;
    assert_eq!(report.provisioned, 1);

    world.clock.advance(SignedDuration::from_mins(5));
    world.source.repository("acme", "gadgets");
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.provisioned, report.waiting), (0, 1));
    assert!(world.destination.get("replicas", "gadgets").is_none());
    assert!(
        !fetched(&world, "gadgets", &mut 0),
        "a waiting repository isn't read"
    );

    home(&mut world).auto_join = true;
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.provisioned, report.waiting), (1, 0));
    assert!(world.destination.get("replicas", "gadgets").is_some());
}

/// ENG-58: forks are left out by default; one a destination includes becomes a plain
/// repository, `fork_of` recorded degraded once.
#[tokio::test(flavor = "multi_thread")]
async fn an_included_fork_becomes_a_plain_repository_with_fork_of_degraded() {
    let fork_of = |world: &World| {
        let upstream = world.source.get("ada", "dotfiles").unwrap().id;
        world
            .source
            .update_repository("acme", "widgets", |widgets| {
                widgets.fork_of = Some(upstream)
            });
    };
    let world = World::new().await;
    fork_of(&world);
    let report = world.run_once().await;
    assert_eq!((report.provisioned, report.not_selected), (0, 1));

    let world = World::with("exclude = []").await;
    fork_of(&world);
    let report = world.run_once().await;
    assert_eq!(report.provisioned, 1);
    let degraded = |world: &World| {
        world
            .log()
            .into_iter()
            .filter(|logged| {
                logged.entry.kind == Kind::Degraded
                    && logged.entry.field.as_deref() == Some("fork_of")
            })
            .map(|logged| logged.entry.origin)
            .collect::<Vec<_>>()
    };
    assert_eq!(degraded(&world), [Some(world.origin("widgets"))]);
    world.clock.advance(SignedDuration::from_mins(5));
    world.run_once().await;
    assert_eq!(degraded(&world).len(), 1);
}

/// ENG-59, CLI-A2 (part): a sync removed from the configuration puts its replicas in
/// `stopped`, their state kept; put back, it resumes them.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_sync_stops_its_replicas_and_resumes_them_when_put_back() {
    let mut world = World::new().await;
    world.run_once().await;
    let sync = world.config.syncs.remove("main").unwrap();
    world.clock.advance(SignedDuration::from_mins(5));
    world.run_once().await;
    let (state, _, reason) = authority(&world, "widgets").unwrap();
    assert_eq!(
        (state.as_str(), reason.as_deref()),
        ("stopped", Some("removed"))
    );

    world.config.syncs.insert("main".into(), sync);
    let tip = world.commit_on_source("meanwhile");
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(report.resumed, 1);
    assert_eq!(state_of(&world), "replicating");
    assert_eq!(replica_main(&world), tip);
}

/// ENG-59, GIT-28: a replica stopped before its provisioning finished resumes it: its
/// settings, which hadn't landed, are written when it matches again.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_stopped_while_provisioning_finishes_its_provisioning_on_resume() {
    let mut world = World::new().await;
    let failing = world.destination.clone();
    let once = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    world.destination.on_api_request(move |method, path| {
        if method == "PATCH"
            && path == "/api/repositories/replicas/widgets"
            && !once.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            failing.answer_api([strait_fake_forge::Answer::Unavailable(503)]);
        }
    });
    world.run_once().await;
    assert_eq!(state_of(&world), "provisioning");
    let website = |world: &World| {
        world
            .destination
            .get("replicas", "widgets")
            .unwrap()
            .website
    };
    assert_eq!(website(&world), None);

    home(&mut world).exclude = Some(vec![Rule {
        name: Some("widgets".into()),
        ..Rule::default()
    }]);
    world.clock.advance(SignedDuration::from_mins(5));
    world.run_once().await;
    assert_eq!(state_of(&world), "stopped");

    home(&mut world).exclude = None;
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.resumed, report.failures), (1, 0));
    assert_eq!(state_of(&world), "replicating");
    assert!(website(&world).is_some_and(|website| website.ends_with("/acme/widgets")));
}

/// ENG-59: a catch-up a restart interrupted is read again: what the source did while the
/// repository was out of the selection still reaches the replica.
#[tokio::test(flavor = "multi_thread")]
async fn a_catch_up_a_restart_interrupted_is_read_again() {
    let mut world = World::new().await;
    world.run_once().await;
    home(&mut world).exclude = Some(vec![Rule {
        name: Some("widgets".into()),
        ..Rule::default()
    }]);
    world.clock.advance(SignedDuration::from_mins(5));
    world.run_once().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "Meanwhile", Some("text"));
    world.clock.advance(SignedDuration::from_mins(5));
    world.run_once().await;

    // Selected again, and the catch-up's issue read fails: each run is a restart.
    home(&mut world).exclude = None;
    let (source, failed) = (
        world.source.clone(),
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    );
    world.source.on_api_request(move |method, path| {
        if method == "GET"
            && path == "/api/repositories/acme/widgets/issues"
            && !failed.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            source.answer_api([strait_fake_forge::Answer::Unavailable(503)]);
        }
    });
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.resumed, report.issues_created), (1, 0));

    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(report.issues_created, 1);
}

/// How many times the source listed `acme/widgets`' labels since `seen`.
fn label_listings(world: &World, seen: usize) -> usize {
    world.source.requests()[seen..]
        .iter()
        .filter(|request| {
            request
                .path
                .starts_with("/api/repositories/acme/widgets/labels")
        })
        .count()
}

/// The repositories the state says a sync didn't read for a while.
fn unread(world: &World) -> i64 {
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row("SELECT count(*) FROM unread", [], |row| row.get(0))
        .unwrap()
}

/// ENG-59: a catch-up's reads that landed aren't read again while the others wait, in one
/// daemon's cycles, and the catch-up is done once the last one lands.
#[tokio::test(flavor = "multi_thread")]
async fn a_catch_up_reads_again_only_what_didnt_land() {
    let mut world = World::new().await;
    world.run_once().await;
    home(&mut world).exclude = Some(vec![Rule {
        name: Some("widgets".into()),
        ..Rule::default()
    }]);
    world.clock.advance(SignedDuration::from_mins(5));
    world.run_once().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "Meanwhile", Some("text"));
    world.clock.advance(SignedDuration::from_mins(5));
    world.run_once().await;
    assert_eq!(unread(&world), 1);

    // Selected again, and the catch-up's issue read fails in the first cycle.
    home(&mut world).exclude = None;
    let (source, failed) = (
        world.source.clone(),
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    );
    world.source.on_api_request(move |method, path| {
        if method == "GET"
            && path.starts_with("/api/repositories/acme/widgets/issues")
            && !failed.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            source.answer_api([strait_fake_forge::Answer::Unavailable(503)]);
        }
    });
    world.clock.advance(SignedDuration::from_mins(5));
    let seen = world.source.requests().len();
    let registry = registry();
    let mut daemon = Daemon::open(
        &world.config,
        &world.data,
        &registry,
        &world.pacing,
        &Stop::default(),
    )
    .await
    .unwrap();
    let report = daemon.next_cycle().await.unwrap();
    assert_eq!((report.resumed, report.issues_created), (1, 0));
    assert_eq!(unread(&world), 1, "the issues are still to read");
    let report = daemon.next_cycle().await.unwrap();
    assert_eq!(report.issues_created, 1);
    assert_eq!(unread(&world), 0, "the catch-up is done");
    assert_eq!(label_listings(&world, seen), 1, "the labels were read once");
}
