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
use strait_engine::{Costs, Daemon, Report, Stop};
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

/// The listing a pass makes.
const KEYS: &str = "/api/repositories/acme/widgets/keys?kind=issue";

/// What was asked of the source about the issues of `widgets`, past the first `seen` requests.
fn issue_requests(world: &World, seen: usize) -> Vec<String> {
    world.source.requests()[seen..]
        .iter()
        .map(|request| request.path.clone())
        .filter(|path| path.contains("/widgets/issue") || path.contains("/widgets/keys"))
        .collect()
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

/// The same change at the source, dated a minute ago: one its listings showed late.
fn a_minute_ago(world: &World, change: impl FnOnce()) {
    let minute = SignedDuration::from_mins(1);
    world.clock.advance(-minute);
    change();
    world.clock.advance(minute);
}

/// #119: a delta read lists what was updated since the last one started, and so neither an edit
/// nor an issue the source showed late. Each is read on its own after it, with its comments,
/// and the next pass finds nothing left to read.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_dated_before_the_issue_cursor_is_read_on_its_own_after_the_pass() {
    let world = copied(World::new().await, &["One", "Two"]).await;
    let source = &world.source;
    source.edit_issue("acme", "widgets", 1, |issue| {
        issue.title = "Read since".into();
    });
    after(&world, CYCLE).await;
    source.hide_issue_changes("acme", "widgets", true);
    a_minute_ago(&world, || {
        source.edit_issue("acme", "widgets", 2, |issue| {
            issue.title = "Renamed".into();
        });
        source.comment("acme", "widgets", 2, "ada", "On the second.");
        source.open_issue("acme", "widgets", "ada", "Three", None);
        source.comment("acme", "widgets", 3, "ada", "On the third.");
        let at = |number| ("acme", "widgets", number);
        source.relate(RelationKind::Blocks, at(1), at(3));
    });
    let changed = world.now();
    after(&world, CYCLE).await;
    assert_eq!(titles(&world), ["Read since", "Two"]);

    next_pass(&world, changed).await;
    assert_eq!(titles(&world), ["Read since", "Renamed", "Three"]);
    for (number, text) in [(2, "On the second."), (3, "On the third.")] {
        let comments = world.destination.comments("replicas", "widgets", number);
        assert_eq!(comments.len(), 1, "{comments:?}");
        let body = comments[0].body.as_deref().unwrap();
        assert!(body.contains(text), "{body}");
    }
    let body = copies(&world)[2].body.clone().unwrap();
    assert!(body.contains("Blocked by #1"), "{body}");

    // The sweeps count the third at last, and a read since the cursor still lists neither.
    source.hide_issue_changes("acme", "widgets", false);
    after(&world, CYCLE).await;
    let seen = source.requests().len();
    next_pass(&world, world.now()).await;
    assert_eq!(issue_requests(&world, seen), [KEYS]);
}

/// `widgets` with three issues copied, its sweeps hiding what follows, and its third issue, then
/// its second, renamed a minute before a read since the cursor would list them.
async fn renamed_before_the_cursor() -> World {
    let world = copied(World::new().await, &["One", "Two", "Three"]).await;
    let rename = |number, title: &str| {
        world.source.edit_issue("acme", "widgets", number, |issue| {
            issue.title = title.into();
        });
    };
    rename(1, "Read since");
    after(&world, CYCLE).await;
    world.source.hide_issue_changes("acme", "widgets", true);
    a_minute_ago(&world, || {
        rename(2, "Renamed");
        rename(3, "Renamed too");
    });
    world
}

/// The reads of issues on their own among the passes of a report, as they ended.
fn own_reads(report: &Report) -> Vec<(u64, u64, bool)> {
    let passes = report.passes.iter();
    let reads = passes.filter(|pass| pass.kind == "read issue");
    let cost = |costs: &Costs| costs.values().sum();
    reads
        .map(|pass| (cost(&pass.estimated), cost(&pass.actual), pass.failed))
        .collect()
}

/// ENG-10, ENG-19: each is a pass of its own, estimated and recorded. One that fails doesn't
/// hold back the others, and keeps the reconciliation pass due, so that a restart, as each run
/// here is, finds it again.
#[tokio::test(flavor = "multi_thread")]
async fn an_issue_whose_own_read_fails_holds_back_no_other_and_is_found_again() {
    let world = renamed_before_the_cursor().await;
    let forge = world.source.clone();
    let failed = AtomicBool::new(false);
    world.source.on_api_request(move |_, path| {
        if path.ends_with("/widgets/issues/2") && !failed.swap(true, Ordering::Relaxed) {
            forge.answer_api([Answer::Unavailable(503)]);
        }
    });
    let start = world.now();
    let report = loop {
        world.clock.advance(HOUR);
        let report = world.run_once().await;
        assert!(world.now().duration_since(start) <= DAY, "no pass in a day");
        if report.failures > 0 {
            break report;
        }
    };
    // With a request kept for its comments, which neither has.
    assert_eq!(own_reads(&report), [(2, 1, true), (2, 1, false)]);
    assert_eq!(report.slots.get(PASS), None, "{report:?}");
    assert_eq!(titles(&world), ["Read since", "Two", "Renamed too"]);

    let report = after(&world, CYCLE).await;
    assert_eq!(report.slots.get(PASS), Some(&1), "{report:?}");
    assert_eq!(titles(&world), ["Read since", "Renamed", "Renamed too"]);
}

/// Opens a daemon over a world, for as long as the test runs.
macro_rules! daemon {
    ($world:ident, $daemon:ident) => {
        let registry = support::registry();
        let (config, data, stop) = (&$world.config, &$world.data, Stop::default());
        let mut $daemon = Daemon::open(config, data, &registry, &$world.pacing, &stop)
            .await
            .unwrap();
    };
}

/// ADR 0008, FJ-20: one that fails holds back nothing else where its issue has its copy: an
/// issue opened meanwhile is created. Nor does it hold the sync's detection cursor, which
/// doesn't cover it (ENG-19): a restart doesn't read again what was read.
#[tokio::test(flavor = "multi_thread")]
async fn an_issue_whose_own_read_keeps_failing_holds_back_nothing_else() {
    let world = renamed_before_the_cursor().await;
    let forge = world.source.clone();
    world.source.on_api_request(move |_, path| {
        if path.ends_with("/widgets/issues/2") {
            forge.answer_api([Answer::Unavailable(503)]);
        }
    });
    let due = scheduled(&world).pop().unwrap();
    world.clock.advance(due.duration_since(world.now()));
    daemon!(world, daemon);
    let report = daemon.next_cycle().await.unwrap();
    assert_eq!((report.failures, report.backlog), (1, 1), "{report:?}");

    let source = &world.source;
    source.hide_issue_changes("acme", "widgets", false);
    source.open_issue("acme", "widgets", "ada", "Four", None);
    for _ in 0..3 {
        let report = daemon.next_cycle().await.unwrap();
        assert_eq!((report.failures, report.backlog), (1, 1), "{report:?}");
    }
    assert_eq!(titles(&world), ["Read since", "Two", "Renamed too", "Four"]);

    drop(daemon);
    let seen = source.requests().len();
    world.clock.advance(CYCLE);
    world.run_once().await;
    let requests = issue_requests(&world, seen);
    // The pass found the one that fails again, and nothing else asked for a listing.
    let first = requests.iter().take(2).collect::<Vec<_>>();
    assert!(
        first[0] == KEYS && first[1].contains("/widgets/issues?"),
        "{requests:?}"
    );
}

/// FJ-20, GH-36: an issue the state doesn't hold, which the source can't read whole, has no
/// place in the order of the copies yet: no later one is created before it, over a restart too,
/// as each run here is.
#[tokio::test(flavor = "multi_thread")]
async fn no_issue_is_created_before_one_found_that_can_t_be_read_yet() {
    let world = copied(World::new().await, &["One", "Two"]).await;
    let source = &world.source;
    source.edit_issue("acme", "widgets", 1, |issue| {
        issue.title = "Read since".into();
    });
    after(&world, CYCLE).await;
    source.hide_issue_changes("acme", "widgets", true);
    a_minute_ago(&world, || {
        source.open_issue("acme", "widgets", "ada", "Three", None);
    });
    source.set_issue_unreadable("acme", "widgets", 3, true);
    let due = scheduled(&world).pop().unwrap();
    let report = after(&world, due.duration_since(world.now())).await;
    assert_eq!(own_reads(&report), [(2, 1, true)], "{report:?}");
    assert_eq!(report.slots.get(PASS), None, "{report:?}");

    source.hide_issue_changes("acme", "widgets", false);
    source.open_issue("acme", "widgets", "ada", "Four", None);
    for _ in 0..3 {
        after(&world, CYCLE).await;
        assert_eq!(titles(&world), ["Read since", "Two"]);
    }
    source.set_issue_unreadable("acme", "widgets", 3, false);
    let report = after(&world, CYCLE).await;
    assert_eq!(report.slots.get(PASS), Some(&1), "{report:?}");
    assert_eq!(titles(&world), ["Read since", "Two", "Three", "Four"]);
}

/// FJ-20, GH-36: one the source reads without one of its comments is read again each cycle, and
/// gets no new comment meanwhile, so that its copy keeps their order, over a restart too; the
/// pass is done all the same, and its keys aren't listed again for it.
#[tokio::test(flavor = "multi_thread")]
async fn an_issue_read_on_its_own_without_one_of_its_comments_gets_them_all_in_order() {
    for held in [true, false] {
        let world = copied(World::new().await, &["One", "Two"]).await;
        let source = &world.source;
        source.edit_issue("acme", "widgets", 1, |issue| {
            issue.title = "Read since".into();
        });
        after(&world, CYCLE).await;
        source.hide_issue_changes("acme", "widgets", true);
        let number = if held { 2 } else { 3 };
        a_minute_ago(&world, || {
            if !held {
                source.open_issue("acme", "widgets", "ada", "Three", None);
            }
            let comment = |text| source.comment("acme", "widgets", number, "ada", text);
            source.set_comment_unreadable(comment("Unread at first."), true);
            world.clock.advance(SignedDuration::from_secs(1));
            comment("After it.");
        });
        let unread = source.comments("acme", "widgets", number)[0].id;
        let comments = || world.destination.comments("replicas", "widgets", number);
        let due = scheduled(&world).pop().unwrap();
        world.clock.advance(due.duration_since(world.now()));
        daemon!(world, daemon);
        for passes in [Some(1), None, None] {
            let report = daemon.next_cycle().await.unwrap();
            assert_eq!(own_reads(&report), [(2, 2, true)], "{report:?}");
            assert_eq!(report.slots.get(PASS).copied(), passes, "{report:?}");
            assert_eq!(comments(), []);
        }
        assert_eq!(
            copies(&world).len() as u64,
            number,
            "the issue has its copy"
        );
        drop(daemon);
        let report = after(&world, CYCLE).await;
        assert_eq!(own_reads(&report), [], "{report:?}");
        assert_eq!(comments(), []);

        source.set_comment_unreadable(unread, false);
        next_pass(&world, world.now()).await;
        let bodies: Vec<_> = comments()
            .into_iter()
            .map(|comment| comment.body.unwrap())
            .collect();
        assert_eq!(bodies.len(), 2, "held: {held}");
        assert!(bodies[0].contains("Unread at first.") && bodies[1].contains("After it."));
    }
}

/// ENG-20: an issue the state never held may be gone by the time it is read: nothing of it is
/// copied, and nothing is left to read.
#[tokio::test(flavor = "multi_thread")]
async fn an_issue_gone_before_its_own_read_leaves_nothing() {
    let world = copied(World::new().await, &["One", "Two"]).await;
    let source = &world.source;
    source.edit_issue("acme", "widgets", 1, |issue| {
        issue.title = "Read since".into();
    });
    after(&world, CYCLE).await;
    source.hide_issue_changes("acme", "widgets", true);
    a_minute_ago(&world, || {
        source.open_issue("acme", "widgets", "ada", "Three", None);
    });
    let (forge, deleted) = (source.clone(), AtomicBool::new(false));
    source.on_api_request(move |_, path| {
        if path.ends_with("/widgets/issues/3") && !deleted.swap(true, Ordering::Relaxed) {
            forge.delete_issue("acme", "widgets", 3);
        }
    });
    let report = next_pass(&world, world.now()).await;
    assert_eq!(own_reads(&report), [(2, 1, false)], "{report:?}");
    assert_eq!(titles(&world), ["Read since", "Two"]);
}

/// An issue that waits for its own read is dropped once its repository has its issues off.
#[tokio::test(flavor = "multi_thread")]
async fn an_issue_waiting_for_its_own_read_is_dropped_with_its_repository_s_issues() {
    let world = renamed_before_the_cursor().await;
    let due = scheduled(&world).pop().unwrap();
    world.clock.advance(due.duration_since(world.now()));
    let forge = world.source.clone();
    world.source.on_api_request(move |_, path| {
        if path.ends_with("/widgets/issues/2") {
            forge.answer_api([Answer::Unavailable(503)]);
        }
    });
    daemon!(world, daemon);
    for _ in 0..2 {
        let report = daemon.next_cycle().await.unwrap();
        assert_eq!((report.failures, report.backlog), (1, 1), "{report:?}");
    }
    let source = &world.source;
    source.update_repository("acme", "widgets", |repository| {
        repository.features_off = true;
    });
    let report = daemon.next_cycle().await.unwrap();
    assert_eq!((report.failures, report.backlog), (0, 0), "{report:?}");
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
    assert_eq!(issue_requests(&world, seen), [KEYS]);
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
