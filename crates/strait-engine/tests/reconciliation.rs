// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The reconciliation pass (ticket #40: ENG-10, ENG-11, ENG-20, GH-24; ENG-A3, FJ-A2), over a
//! fake-forge source whose sweeps show nothing of what became of its issues: what the pass
//! finds, how soon, and the instances it doesn't run on.

#[allow(dead_code)]
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use jiff::{SignedDuration, Timestamp};
use strait_engine::config::Rule;
use strait_engine::{Daemon, Report, Stop};
use strait_fake_forge::Answer;
use strait_fake_forge::api::Issue;
use strait_sdk::model::RelationKind;
use support::World;

const CYCLE: SignedDuration = SignedDuration::from_mins(5);
const HOUR: SignedDuration = SignedDuration::from_hours(1);
const DAY: SignedDuration = SignedDuration::from_hours(24);

/// What a report counts the pass over a repository's issues as.
const PASS: &str = "reconciliation.issue";

async fn after(world: &World, time: SignedDuration) -> Report {
    world.clock.advance(time);
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    report
}

/// Copies the issues `titles` of a world's `widgets`, numbered from 1, and runs a day: what
/// happens next happens after a pass, as long as can be before the one that finds it.
async fn copied(world: World, titles: &[&str]) -> World {
    for title in titles {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, Some("SENTINEL-BODY"));
    }
    after(&world, CYCLE).await;
    assert_eq!(copies(&world).len(), titles.len());
    after(&world, DAY).await;
    world
}

fn copies(world: &World) -> Vec<Issue> {
    world.destination.issues("replicas", "widgets")
}

fn titles(world: &World) -> Vec<String> {
    copies(world).into_iter().map(|copy| copy.title).collect()
}

/// Runs every hour until a pass runs, and returns its report: within a day of `since`.
async fn next_pass(world: &World, since: Timestamp) -> Report {
    loop {
        let report = after(world, HOUR).await;
        assert!(world.now().duration_since(since) <= DAY, "no pass in a day");
        if report.slots.contains_key(PASS) {
            assert_eq!(report.slots[PASS], 1, "{report:?}");
            return report;
        }
    }
}

/// The ticket's last criterion, ENG-20 and ADR 0008's deletion bound.
#[tokio::test(flavor = "multi_thread")]
async fn a_deletion_no_sweep_shows_is_stubbed_within_a_day() {
    let world = copied(World::new().await, &["One", "Two", "Three"]).await;
    world.source.hide_issue_changes("acme", "widgets", true);
    world.source.delete_issue("acme", "widgets", 2);
    let deleted = world.now();
    let sweep = after(&world, CYCLE).await;
    assert_eq!(sweep.issues_updated, 0, "{sweep:?}");
    assert_eq!(titles(&world), ["One", "Two", "Three"]);

    next_pass(&world, deleted).await;
    assert_eq!(titles(&world), ["One", "Deleted at the source", "Three"]);
}

/// ADR 0008's bound, at its worst: the issue goes right after a pass that ran on time, and the
/// runs to come don't fall on the next one's hour.
#[tokio::test(flavor = "multi_thread")]
async fn a_deletion_right_after_a_pass_is_still_stubbed_within_a_day() {
    let world = copied(World::new().await, &["One", "Two"]).await;
    let due = scheduled(&world).pop().unwrap();
    let report = after(&world, due.duration_since(world.now())).await;
    assert_eq!(report.slots.get(PASS), Some(&1), "{report:?}");
    world.source.hide_issue_changes("acme", "widgets", true);
    world.source.delete_issue("acme", "widgets", 2);
    let deleted = world.now();
    while titles(&world)[1] == "Two" {
        after(&world, SignedDuration::from_mins(50)).await;
        let late = world.now().duration_since(deleted);
        assert!(late <= DAY, "not stubbed after {late:#}");
    }
}

/// ADR 0008: an issue whose stamp moved goes to the normal read of what changed, in the same
/// cycle, and one the state never held is read alike.
#[tokio::test(flavor = "multi_thread")]
async fn an_edit_and_an_issue_no_sweep_shows_are_read_after_the_pass() {
    let world = copied(World::new().await, &["One", "Two"]).await;
    world.source.hide_issue_changes("acme", "widgets", true);
    world.source.edit_issue("acme", "widgets", 1, |issue| {
        issue.title = "Renamed".into();
    });
    world
        .source
        .open_issue("acme", "widgets", "ada", "Three", None);
    let changed = world.now();
    after(&world, CYCLE).await;
    assert_eq!(titles(&world), ["One", "Two"]);

    let report = next_pass(&world, changed).await;
    assert_eq!(report.issues_read, 2, "{report:?}");
    assert_eq!(titles(&world), ["Renamed", "Two", "Three"]);
}

/// ENG-11, GH-24: relations have no stamp of their own and move no issue's, so the pass lists
/// them. An issue whose relations the source can't serve keeps those the state holds.
#[tokio::test(flavor = "multi_thread")]
async fn a_relation_no_sweep_shows_reaches_its_replicas_with_the_pass() {
    let world = copied(World::new().await, &["One", "Two", "Three"]).await;
    world.source.hide_issue_changes("acme", "widgets", true);
    let at = |number| ("acme", "widgets", number);
    world.source.relate(RelationKind::Blocks, at(1), at(2));
    world
        .source
        .set_issue_unreadable("acme", "widgets", 3, true);
    let related = world.now();
    let line = |world: &World| {
        copies(world)[1]
            .body
            .clone()
            .unwrap()
            .contains("Blocked by #1")
    };
    after(&world, CYCLE).await;
    assert!(!line(&world));

    let report = next_pass(&world, related).await;
    assert!(line(&world), "{:?}", copies(&world)[1].body);
    // No issue changed, and none was read for it.
    assert_eq!(report.issues_read, 0, "{report:?}");
}

/// ENG-59: a relation changed while no destination selected its repository moved neither issue,
/// so the catch-up doesn't read it; the first pass once it is selected again does.
#[tokio::test(flavor = "multi_thread")]
async fn a_relation_changed_while_its_repository_was_left_out_comes_with_the_pass() {
    let mut world = copied(World::new().await, &["One", "Two"]).await;
    let leave_out = |world: &mut World, left_out: bool| {
        let sync = world.config.syncs.get_mut("main").unwrap();
        let rule = Rule {
            name: Some("widgets".into()),
            ..Rule::default()
        };
        sync.destinations.get_mut("home").unwrap().exclude = left_out.then(|| vec![rule]);
    };
    leave_out(&mut world, true);
    after(&world, HOUR).await;
    let at = |number| ("acme", "widgets", number);
    world.source.relate(RelationKind::Blocks, at(1), at(2));
    // The relation probes meanwhile see the change, for no one.
    for _ in 0..DAY.as_hours() {
        let report = after(&world, HOUR).await;
        assert_eq!(report.slots.get(PASS), None, "{report:?}");
    }
    leave_out(&mut world, false);
    let selected = world.now();
    next_pass(&world, selected).await;
    let body = copies(&world)[1].body.clone().unwrap();
    assert!(body.contains("Blocked by #1"), "{body}");
}

/// ENG-11: the pass lists keys and never content, in one listing a day where nothing changed.
#[tokio::test(flavor = "multi_thread")]
async fn a_pass_that_finds_nothing_only_lists_keys() {
    let world = copied(World::new().await, &["One", "Two"]).await;
    let mut seen;
    let start = world.now();
    loop {
        seen = world.source.requests().len();
        let report = after(&world, HOUR).await;
        assert!(world.now().duration_since(start) <= DAY);
        if report.slots.contains_key(PASS) {
            break;
        }
    }
    let issues: Vec<_> = world.source.requests()[seen..]
        .iter()
        .map(|request| request.path.clone())
        .filter(|path| path.contains("/widgets/issue") || path.contains("/widgets/keys"))
        .collect();
    assert_eq!(issues, ["/api/repositories/acme/widgets/keys?kind=issue"]);
}

/// ENG-A3 (part), FJ-A2 (part): where the instance tolerates no repeated full listing and its
/// connector can't list keys only, no pass is scheduled, and deletions the sweeps miss are
/// said not to be detected.
#[tokio::test(flavor = "multi_thread")]
async fn without_repeated_listings_no_pass_runs_and_the_bound_is_not_detected() {
    let world = World::configured("", "repeated_listings = false", "").await;
    let world = copied(world, &["One", "Two"]).await;
    world.source.hide_issue_changes("acme", "widgets", true);
    world.source.delete_issue("acme", "widgets", 2);
    let mut report = Report::default();
    for _ in 0..48 {
        report = after(&world, HOUR).await;
        assert_eq!(report.slots.get(PASS), None, "{report:?}");
    }
    assert_eq!(report.deletion_bounds["main"].to_string(), "not detected");
    assert_eq!(titles(&world), ["One", "Two"]);
    assert_eq!(scheduled(&world), []);
    let listed = |path: &str| path.contains("/keys?") || path.ends_with("/issue-ids");
    let requests = world.source.requests();
    assert!(!requests.iter().any(|request| listed(&request.path)));
}

/// ENG-11: a connector that lists keys only runs the pass wherever its instance is, as GitHub's.
#[tokio::test(flavor = "multi_thread")]
async fn a_source_that_lists_keys_only_is_reconciled_whatever_its_instance_tolerates() {
    let world = World::configured("", "repeated_listings = false", "").await;
    world.source.set_keys_only(true);
    let world = copied(world, &["One", "Two"]).await;
    world.source.hide_issue_changes("acme", "widgets", true);
    world.source.delete_issue("acme", "widgets", 1);
    let report = next_pass(&world, world.now()).await;
    assert_eq!(report.deletion_bounds["main"].to_string(), "24h");
    assert_eq!(titles(&world), ["Deleted at the source", "Two"]);
}

/// A pass that fails, like any other bounded work, waits for the next cycle and not for
/// another day.
#[tokio::test(flavor = "multi_thread")]
async fn a_pass_that_fails_runs_again_at_the_next_cycle() {
    let world = copied(World::new().await, &["One", "Two"]).await;
    world.source.hide_issue_changes("acme", "widgets", true);
    world.source.delete_issue("acme", "widgets", 2);
    let lost = Arc::new(AtomicBool::new(true));
    let (forge, losing) = (world.source.clone(), lost.clone());
    world.source.on_api_request(move |_, path| {
        // Its keys can't be listed, though its sweep and the rest of it answer.
        if path.ends_with("/widgets/keys") && losing.load(Ordering::Relaxed) {
            forge.answer_api([Answer::Unavailable(503)]);
        }
    });
    let start = world.now();
    let failed = loop {
        world.clock.advance(HOUR);
        let report = world.run_once().await;
        assert!(world.now().duration_since(start) <= DAY, "no pass in a day");
        if report.failures > 0 {
            break report;
        }
    };
    assert_eq!(failed.slots.get(PASS), None, "{failed:?}");
    assert_eq!(titles(&world), ["One", "Two"]);

    lost.store(false, Ordering::Relaxed);
    let report = after(&world, CYCLE).await;
    assert_eq!(report.slots.get(PASS), Some(&1), "{report:?}");
    assert_eq!(titles(&world), ["One", "Deleted at the source"]);
}

/// ENG-10: like the other cadences, the pass stays due until what it found is read, so that a
/// restart, as each run here is, finds it again and not a day later.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_whose_read_fails_after_the_pass_is_found_again_at_the_next_run() {
    let world = copied(World::new().await, &["One", "Two"]).await;
    world.source.hide_issue_changes("acme", "widgets", true);
    world.source.edit_issue("acme", "widgets", 1, |issue| {
        issue.title = "Renamed".into();
    });
    let forge = world.source.clone();
    let failed = AtomicBool::new(false);
    world.source.on_api_request(move |_, path| {
        if path.ends_with("/widgets/issues") && !failed.swap(true, Ordering::Relaxed) {
            forge.answer_api([Answer::Unavailable(503)]);
        }
    });
    let start = world.now();
    loop {
        world.clock.advance(HOUR);
        let report = world.run_once().await;
        assert!(world.now().duration_since(start) <= DAY, "no pass in a day");
        if report.failures > 0 {
            break;
        }
    }
    assert_eq!(titles(&world), ["One", "Two"]);
    after(&world, CYCLE).await;
    assert_eq!(titles(&world), ["Renamed", "Two"]);
}

/// ST-6: an issue is known as of the last listing that read it with its comments. One listed
/// without a comment the source couldn't read is found again by the next pass, whether or not
/// the state held it before, and the pass keeps its cadence meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn an_issue_read_without_one_of_its_comments_is_found_again_by_the_next_pass() {
    for held in [true, false] {
        let world = copied(World::new().await, &["One", "Two"]).await;
        let source = &world.source;
        source.hide_issue_changes("acme", "widgets", true);
        let number = if held {
            2
        } else {
            source.open_issue("acme", "widgets", "ada", "Three", None)
        };
        let comment = source.comment("acme", "widgets", number, "ada", "Unread at first.");
        source.set_comment_unreadable(comment, true);
        let comments = || world.destination.comments("replicas", "widgets", number);
        next_pass(&world, world.now()).await;
        assert_eq!(comments(), [], "held: {held}");
        source.set_comment_unreadable(comment, false);
        let report = after(&world, CYCLE).await;
        assert_eq!(report.slots.get(PASS), None, "{report:?}");
        next_pass(&world, world.now()).await;
        assert_eq!(comments().len(), 1, "held: {held}");
    }
}

/// One that waits is dropped once the repository has its issues off.
#[tokio::test(flavor = "multi_thread")]
async fn a_pass_that_can_t_run_any_more_doesn_t_wait() {
    let world = copied(World::new().await, &["One"]).await;
    let due = scheduled(&world).pop().unwrap();
    world.clock.advance(due.duration_since(world.now()));
    let forge = world.source.clone();
    world.source.on_api_request(move |_, path| {
        if path.ends_with("/widgets/keys") {
            forge.answer_api([Answer::Unavailable(503)]);
        }
    });
    let registry = support::registry();
    let (config, data, stop) = (&world.config, &world.data, Stop::default());
    let mut daemon = Daemon::open(config, data, &registry, &world.pacing, &stop)
        .await
        .unwrap();
    for failures in [1, 1] {
        let report = daemon.next_cycle().await.unwrap();
        assert_eq!(report.failures, failures, "{report:?}");
    }
    world
        .source
        .update_repository("acme", "widgets", |repository| {
            repository.features_off = true
        });
    let report = daemon.next_cycle().await.unwrap();
    assert_eq!((report.failures, report.backlog), (0, 0), "{report:?}");
}

/// While a read of what the pass found fails, the daemon doesn't list the repository's issues
/// again each cycle; the pass is done once the read lands.
#[tokio::test(flavor = "multi_thread")]
async fn a_pass_isn_t_run_again_while_what_it_found_waits_to_be_read() {
    let world = copied(World::new().await, &["One", "Two"]).await;
    world.source.hide_issue_changes("acme", "widgets", true);
    world.source.edit_issue("acme", "widgets", 1, |issue| {
        issue.title = "Renamed".into();
    });
    let due = scheduled(&world).pop().unwrap();
    world.clock.advance(due.duration_since(world.now()));
    let forge = world.source.clone();
    let failing = Arc::new(AtomicBool::new(true));
    let fails = failing.clone();
    world.source.on_api_request(move |_, path| {
        if path.ends_with("/widgets/issues") && fails.load(Ordering::Relaxed) {
            forge.answer_api([Answer::Unavailable(503)]);
        }
    });
    let registry = support::registry();
    let (config, data, stop) = (&world.config, &world.data, Stop::default());
    let mut daemon = Daemon::open(config, data, &registry, &world.pacing, &stop)
        .await
        .unwrap();
    let passes = |report: &Report| {
        let kinds = report.passes.iter().map(|pass| pass.kind.as_str());
        kinds.filter(|kind| *kind == "reconciliation issue").count()
    };
    let mut ran = 0;
    for _ in 0..6 {
        let report = daemon.next_cycle().await.unwrap();
        assert_eq!(report.failures, 1, "{report:?}");
        assert_eq!(report.slots.get(PASS), None, "{report:?}");
        ran += passes(&report);
    }
    assert_eq!(ran, 1);
    failing.store(false, Ordering::Relaxed);
    let report = daemon.next_cycle().await.unwrap();
    assert_eq!(report.slots.get(PASS), Some(&1), "{report:?}");
    assert_eq!(passes(&report), 0);
    assert_eq!(titles(&world), ["Renamed", "Two"]);
}

/// The issues of a repository that turned them off are still there: none is gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_repository_with_its_issues_off_isn_t_reconciled() {
    let world = copied(World::new().await, &["One", "Two"]).await;
    world
        .source
        .update_repository("acme", "widgets", |repository| {
            repository.features_off = true
        });
    for _ in 0..25 {
        let report = after(&world, HOUR).await;
        assert_eq!(report.slots.get(PASS), None, "{report:?}");
    }
    assert_eq!(titles(&world), ["One", "Two"]);
}

/// A world whose `widgets` goes to `mirrors` too, by a sync of its own.
async fn with_two_syncs() -> World {
    let world = World::with(
        r#"[syncs.second]
        source = { credential = "ada", org = "acme" }

        [syncs.second.destinations.home]
        credential = "bot"
        org = "mirrors""#,
    )
    .await;
    world.destination.organization("mirrors");
    world.destination.set_owner("mirrors", "strait-bot", true);
    copied(world, &["One", "Two"]).await
}

/// Whether the second issue says it is blocked by the first, on the replicas of each sync.
fn blocked(world: &World) -> [bool; 2] {
    ["replicas", "mirrors"].map(|namespace| {
        let copy = &world.destination.issues(namespace, "widgets")[1];
        copy.body.as_deref().unwrap().contains("Blocked by #1")
    })
}

/// ENG-10, ENG-58: the relations a sync shows are those it read itself, so each sync of a source
/// runs a pass of its own.
#[tokio::test(flavor = "multi_thread")]
async fn each_sync_of_a_source_reconciles_what_it_read() {
    let world = with_two_syncs().await;
    world.source.hide_issue_changes("acme", "widgets", true);
    let at = |number| ("acme", "widgets", number);
    world.source.relate(RelationKind::Blocks, at(1), at(2));
    for _ in 0..DAY.as_hours() {
        after(&world, HOUR).await;
    }
    assert_eq!(blocked(&world), [true, true]);
}

/// The pass of one sync, which succeeds, doesn't put off another's, which failed.
#[tokio::test(flavor = "multi_thread")]
async fn a_sync_s_pass_doesn_t_stand_for_another_s() {
    let world = with_two_syncs().await;
    world.source.hide_issue_changes("acme", "widgets", true);
    let at = |number| ("acme", "widgets", number);
    world.source.relate(RelationKind::Blocks, at(1), at(2));
    let forge = world.source.clone();
    let failed = AtomicBool::new(false);
    world.source.on_api_request(move |_, path| {
        if path.ends_with("/widgets/keys") && !failed.swap(true, Ordering::Relaxed) {
            forge.answer_api([Answer::Unavailable(503)]);
        }
    });
    // Both are due by then.
    world.clock.advance(DAY);
    let report = world.run_once().await;
    assert_eq!(report.failures, 1, "{report:?}");
    assert_eq!(blocked(&world), [false, true]);
    after(&world, CYCLE).await;
    assert_eq!(blocked(&world), [true, true]);
}

/// When the pass is next due, for each repository the state schedules it for.
fn scheduled(world: &World) -> Vec<Timestamp> {
    let state = rusqlite::Connection::open(world.dir.join("data/state.sqlite")).unwrap();
    let mut rows = state
        .prepare("SELECT due FROM schedule WHERE slot = ?1")
        .unwrap();
    rows.query_map([PASS], |row| row.get::<_, String>(0))
        .unwrap()
        .map(|due| due.unwrap().parse().unwrap())
        .collect()
}
