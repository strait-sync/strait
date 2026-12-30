// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Milestones closed at the source, on a destination that ignores a closed milestone put on an
//! issue, as GitLab before 19.8 (ticket #134: GL-37, GIT-28, ENG-26, ENG-31, ENG-48): a milestone is
//! created open and closed after its issues, and an issue it comes to later names it on its
//! fields line. A destination that takes closed ones, as Forgejo, keeps its order.

#[allow(dead_code)]
mod support;

use std::sync::{Arc, Mutex};

use http::Method;
use jiff::SignedDuration;
use strait_engine::Report;
use strait_engine::sync_log::{Entry, Kind};
use strait_fake_forge::Answer;
use strait_fake_forge::api::{Issue, Milestone};
use strait_sdk::model::MilestoneState;
use support::{World, numbering_registry};

const MILESTONES: &str = "/api/repositories/replicas/widgets/milestones";
const ISSUES: &str = "/api/repositories/replicas/widgets/issues";

/// A world whose destination ignores a closed milestone put on an issue, and says so.
async fn world() -> World {
    let mut world = World::new().await;
    world.connectors = numbering_registry;
    world.destination.set_closed_milestones_ignored(true);
    world
}

/// The next pass, five minutes later.
async fn next(world: &World) -> Report {
    world.clock.advance(SignedDuration::from_mins(5));
    world.run_once().await
}

/// The next pass, in which nothing fails.
async fn clean(world: &World) -> Report {
    let report = next(world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    report
}

fn milestone(world: &World, title: &str) -> u64 {
    world.source.create_milestone("acme", "widgets", title)
}

fn turn(world: &World, milestone: u64, state: MilestoneState) {
    let closed = state == MilestoneState::Closed;
    let edit = |milestone: &mut Milestone| {
        milestone.state = state;
        milestone.closed_at = closed.then_some(milestone.updated_at);
    };
    world
        .source
        .edit_milestone("acme", "widgets", milestone, edit);
}

/// Opens an issue of `milestone` at the source.
fn issue(world: &World, title: &str, milestone: u64) -> u64 {
    let number = world
        .source
        .open_issue("acme", "widgets", "ada", title, Some("Text."));
    put(world, number, Some(milestone));
    number
}

fn put(world: &World, number: u64, milestone: Option<u64>) {
    world.source.edit_issue("acme", "widgets", number, |issue| {
        issue.milestone = milestone;
    });
}

fn rename(world: &World, number: u64, title: &str) {
    world.source.edit_issue("acme", "widgets", number, |issue| {
        issue.title = title.into();
    });
}

/// The replica's milestones, each with its state.
fn milestones(world: &World) -> Vec<(String, MilestoneState)> {
    let held = world.destination.milestones("replicas", "widgets");
    held.into_iter().map(|one| (one.title, one.state)).collect()
}

fn copy(world: &World, number: u64) -> Issue {
    let issues = world.destination.issues("replicas", "widgets");
    let mut issues = issues.into_iter();
    issues.find(|issue| issue.number == number).unwrap()
}

/// The title of the milestone a copy is in, and the one its fields line names.
fn shown(world: &World, number: u64) -> (Option<String>, Option<String>) {
    let copy = copy(world, number);
    let held = world.destination.milestones("replicas", "widgets");
    let native = held.into_iter().find(|one| Some(one.id) == copy.milestone);
    let body = copy.body.unwrap_or_default();
    let line = body.split_once("Milestone: ").map(|(_, rest)| rest);
    let named = line.map(|rest| {
        rest.chars()
            .take_while(|c| !" ·*<\n".contains(*c))
            .collect()
    });
    (native.map(|milestone| milestone.title), named)
}

fn native(title: &str) -> (Option<String>, Option<String>) {
    (Some(title.into()), None)
}

fn on_its_line(title: &str) -> (Option<String>, Option<String>) {
    (None, Some(title.into()))
}

const CLOSED: MilestoneState = MilestoneState::Closed;
const OPEN: MilestoneState = MilestoneState::Open;

fn only(title: &str, state: MilestoneState) -> Vec<(String, MilestoneState)> {
    vec![(title.into(), state)]
}

/// The writes the destination got since `seen`, but those of anything else than an issue or a
/// milestone.
fn writes(world: &World, seen: usize) -> Vec<String> {
    world.destination.requests()[seen..]
        .iter()
        .filter(|one| one.method != Method::GET)
        .filter(|one| one.path.starts_with(MILESTONES) || one.path.starts_with(ISSUES))
        .filter(|one| !one.path.ends_with("/lock"))
        .map(|one| {
            let what = if one.path.starts_with(ISSUES) {
                "issue"
            } else {
                "milestone"
            };
            format!("{} {what}", one.method)
        })
        .collect()
}

/// Keeps the body of each edit of an issue the destination gets from now on.
fn edits(world: &World) -> Arc<Mutex<Vec<String>>> {
    let kept = Arc::new(Mutex::new(Vec::new()));
    let edits = kept.clone();
    world
        .destination
        .refuse_writes(422, move |method, path, body| {
            if *method == Method::PATCH && path.starts_with(ISSUES) {
                edits.lock().unwrap().push(body.to_string());
            }
            false
        });
    kept
}

fn corrections(world: &World) -> Vec<Entry> {
    let log = world.log().into_iter().map(|logged| logged.entry);
    log.filter(|entry| entry.kind == Kind::Correction).collect()
}

/// A world whose issue 1 is in `v1`, both copied and `v1` closed since.
async fn closed() -> (World, u64) {
    let world = world().await;
    let v1 = milestone(&world, "v1");
    issue(&world, "One", v1);
    turn(&world, v1, CLOSED);
    clean(&world).await;
    assert_eq!(shown(&world, 1), native("v1"));
    assert_eq!(milestones(&world), only("v1", CLOSED));
    (world, v1)
}

/// GL-37, GIT-28: created open, its issues put in it, then closed, in one pass.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_copies_of_a_closed_milestones_issues_are_in_it_and_it_ends_closed() {
    let world = world().await;
    let v1 = milestone(&world, "v1");
    issue(&world, "One", v1);
    issue(&world, "Two", v1);
    turn(&world, v1, CLOSED);
    let seen = world.destination.requests().len();
    clean(&world).await;

    assert_eq!(shown(&world, 1), native("v1"));
    assert_eq!(shown(&world, 2), native("v1"));
    assert_eq!(milestones(&world), only("v1", CLOSED));
    assert_eq!(
        writes(&world, seen),
        [
            "POST milestone",
            "POST issue",
            "POST issue",
            "PATCH milestone"
        ]
    );
    let degraded = |entry: &Entry| entry.field.as_deref() == Some("milestone");
    let log = world.log().into_iter().map(|logged| logged.entry);
    assert_eq!(log.filter(degraded).count(), 0);

    let seen = world.destination.requests().len();
    clean(&world).await;
    assert!(writes(&world, seen).is_empty());
}

/// SCOPE-17: where a closed milestone is taken, as on Forgejo, it is created closed, and written
/// once.
#[tokio::test(flavor = "multi_thread")]
async fn a_destination_that_takes_closed_milestones_keeps_its_order() {
    let world = World::new().await;
    let v1 = milestone(&world, "v1");
    issue(&world, "One", v1);
    turn(&world, v1, CLOSED);
    let seen = world.destination.requests().len();
    clean(&world).await;
    assert_eq!(writes(&world, seen), ["POST milestone", "POST issue"]);
    assert_eq!(milestones(&world), only("v1", CLOSED));

    // One put in it later has it too.
    issue(&world, "Two", v1);
    clean(&world).await;
    assert_eq!(shown(&world, 1), native("v1"));
    assert_eq!(shown(&world, 2), native("v1"));
}

/// ENG-26: an edit of an issue sends its milestone only where it changed.
#[tokio::test(flavor = "multi_thread")]
async fn an_edit_leaves_an_issue_in_its_closed_milestone() {
    let (world, _) = closed().await;
    let sent = edits(&world);
    rename(&world, 1, "One, again");
    let report = clean(&world).await;
    assert_eq!((report.issues_updated, report.corrections), (1, 0));
    assert_eq!(copy(&world, 1).title, "One, again");
    assert_eq!(shown(&world, 1), native("v1"));
    let edit = |body: &String| serde_json::from_str::<serde_json::Value>(body).unwrap();
    let sent: Vec<_> = sent.lock().unwrap().iter().map(edit).collect();
    assert_eq!(sent.len(), 1);
    assert!(sent[0]["milestone"].is_null(), "{sent:?}");

    // What is recorded of it covers every field all the same: nothing is left to write, and a
    // change of the milestone alone is found on the next edit.
    let seen = world.destination.requests().len();
    clean(&world).await;
    assert!(writes(&world, seen).is_empty());
    put(&world, 1, None);
    clean(&world).await;
    assert_eq!(shown(&world, 1), (None, None));
    assert!(corrections(&world).is_empty());
}

/// ENG-31, GL-39: an edit that left the milestone out, stored otherwise than it was sent, is
/// recorded as it is there, its milestone with it: the next edit finds no one else's change.
#[tokio::test(flavor = "multi_thread")]
async fn an_edit_stored_otherwise_is_recorded_with_its_milestone() {
    let (world, _) = closed().await;
    let forge = world.destination.clone();
    let label = forge.create_label("replicas", "widgets", "theirs", "d73a4a");
    let patched = Mutex::new(false);
    // The forge puts a label on the issue as it edits it, before the connector reads it back.
    world.destination.on_api_request(move |method, path| {
        let mut patched = patched.lock().unwrap();
        if *patched && *method == Method::GET {
            forge.edit_issue("replicas", "widgets", 1, |issue| issue.labels = vec![label]);
            *patched = false;
        }
        *patched |= *method == Method::PATCH && path.starts_with(ISSUES);
    });
    rename(&world, 1, "One, again");
    clean(&world).await;
    world.destination.on_api_request(|_, _| {});
    assert_eq!(copy(&world, 1).labels, [label]);

    let seen = world.destination.requests().len();
    clean(&world).await;
    assert!(writes(&world, seen).is_empty());
    rename(&world, 1, "One, once more");
    clean(&world).await;
    assert!(corrections(&world).is_empty(), "{:?}", corrections(&world));
    assert!(copy(&world, 1).labels.is_empty());
    assert_eq!(shown(&world, 1), native("v1"));
}

/// ENG-48: a new issue and one that changes milestone, once the milestone is closed there.
#[tokio::test(flavor = "multi_thread")]
async fn an_issue_put_in_a_milestone_closed_already_names_it_on_its_fields_line() {
    let (world, v1) = closed().await;
    let v2 = milestone(&world, "v2");
    issue(&world, "Two", v2);
    clean(&world).await;
    assert_eq!(shown(&world, 2), native("v2"));

    issue(&world, "Three", v1);
    put(&world, 2, Some(v1));
    clean(&world).await;
    assert_eq!(shown(&world, 3), on_its_line("v1"));
    assert_eq!(shown(&world, 2), on_its_line("v1"), "and is in v2 no more");
    assert_eq!(shown(&world, 1), native("v1"));

    // Edited since, each stays as it is.
    rename(&world, 2, "Two, again");
    rename(&world, 3, "Three, again");
    clean(&world).await;
    assert_eq!(shown(&world, 2), on_its_line("v1"));
    assert_eq!(shown(&world, 3), on_its_line("v1"));
    assert!(corrections(&world).is_empty());
    let seen = world.destination.requests().len();
    clean(&world).await;
    assert!(writes(&world, seen).is_empty());
}

/// Kills the next pass at its first request `wanted` picks, before the forge takes it or, where
/// `lands`, after.
async fn killed_at(world: &World, wanted: fn(&Method, &str) -> bool, lands: bool) {
    let forge = world.destination.clone();
    let reached = Arc::new(tokio::sync::Notify::new());
    let at = reached.clone();
    world.destination.on_api_request(move |method, path| {
        if wanted(method, path) {
            forge.answer_api([if lands {
                Answer::HangAfter
            } else {
                Answer::Hang
            }]);
            at.notify_one();
        }
    });
    world.clock.advance(SignedDuration::from_mins(5));
    tokio::select! {
        report = world.run_once() => panic!("the pass wasn't cut short: {report:?}"),
        () = async {
            reached.notified().await;
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        } => {}
    }
    world.destination.on_api_request(|_, _| {});
    world.destination.answer_api([]);
    world.clock.advance(SignedDuration::from_mins(15));
}

/// The request that closes a milestone already created.
fn closing(method: &Method, path: &str) -> bool {
    *method == Method::PATCH && path.starts_with(MILESTONES)
}

/// GIT-28, ENG-83: cut short before the milestone is closed, or after with no answer, the next
/// pass closes it, and makes nothing twice.
#[tokio::test(flavor = "multi_thread")]
async fn a_pass_cut_short_before_the_closing_closes_it_next_time() {
    for lands in [false, true] {
        let world = world().await;
        let v1 = milestone(&world, "v1");
        issue(&world, "One", v1);
        issue(&world, "Two", v1);
        turn(&world, v1, CLOSED);
        killed_at(&world, closing, lands).await;
        let left = if lands { CLOSED } else { OPEN };
        assert_eq!(milestones(&world), only("v1", left));
        assert_eq!(world.destination.issues("replicas", "widgets").len(), 2);

        let seen = world.destination.requests().len();
        clean(&world).await;
        assert_eq!(milestones(&world), only("v1", CLOSED));
        assert_eq!(world.destination.issues("replicas", "widgets").len(), 2);
        assert_eq!(shown(&world, 1), native("v1"));
        assert_eq!(shown(&world, 2), native("v1"));
        let written = writes(&world, seen);
        let expected: &[&str] = if lands { &[] } else { &["PATCH milestone"] };
        assert_eq!(written, expected, "landed: {lands}");
        assert!(corrections(&world).is_empty());

        // An issue that comes since finds it closed.
        issue(&world, "Three", v1);
        clean(&world).await;
        assert_eq!(shown(&world, 3), on_its_line("v1"));
    }
}

/// The same, with an issue that comes to the milestone while nothing says whether its closing
/// landed: it is asked first.
#[tokio::test(flavor = "multi_thread")]
async fn an_issue_put_in_a_milestone_whose_closing_got_no_answer_isn_t_left_without_it() {
    let world = world().await;
    let v1 = milestone(&world, "v1");
    issue(&world, "One", v1);
    turn(&world, v1, CLOSED);
    killed_at(&world, closing, true).await;
    issue(&world, "Two", v1);
    clean(&world).await;
    assert_eq!(shown(&world, 1), native("v1"));
    assert_eq!(shown(&world, 2), on_its_line("v1"));
}

/// ENG-31: an issue someone took out of a closed milestone on the replica, or moved to another,
/// is corrected to its fields line.
#[tokio::test(flavor = "multi_thread")]
async fn an_issue_taken_out_of_a_closed_milestone_there_is_corrected_on_its_fields_line() {
    for moved in [false, true] {
        let (world, _) = closed().await;
        let theirs = moved.then(|| {
            world
                .destination
                .create_milestone("replicas", "widgets", "theirs")
        });
        world
            .destination
            .edit_issue("replicas", "widgets", 1, |issue| issue.milestone = theirs);
        rename(&world, 1, "One, again");
        let report = clean(&world).await;
        assert_eq!(report.corrections, 1, "{report:?}");
        assert_eq!(shown(&world, 1), on_its_line("v1"));
    }
}

/// A milestone reopened at the source takes back the issues that named it on their fields line,
/// before it closes again.
#[tokio::test(flavor = "multi_thread")]
async fn a_milestone_reopened_takes_the_issues_that_named_it() {
    let (world, v1) = closed().await;
    issue(&world, "Two", v1);
    clean(&world).await;
    assert_eq!(shown(&world, 2), on_its_line("v1"));

    turn(&world, v1, OPEN);
    clean(&world).await;
    assert_eq!(milestones(&world), only("v1", OPEN));
    assert_eq!(shown(&world, 2), native("v1"));
    assert_eq!(shown(&world, 1), native("v1"));

    turn(&world, v1, CLOSED);
    let seen = world.destination.requests().len();
    clean(&world).await;
    assert_eq!(milestones(&world), only("v1", CLOSED));
    assert_eq!(shown(&world, 2), native("v1"));
    // Closing it writes none of its issues.
    assert_eq!(writes(&world, seen), ["PATCH milestone"]);
}

/// ENG-38, GL-37: an instance upgraded to a version that takes closed ones puts the issues that
/// named one in it, and closes the one that waited for its issues.
#[tokio::test(flavor = "multi_thread")]
async fn an_instance_that_comes_to_take_closed_milestones_catches_up() {
    let (world, v1) = closed().await;
    issue(&world, "Two", v1);
    clean(&world).await;
    assert_eq!(shown(&world, 2), on_its_line("v1"));
    let v2 = milestone(&world, "v2");
    issue(&world, "Three", v2);
    turn(&world, v2, CLOSED);
    killed_at(&world, closing, false).await;
    let both = |v2| vec![("v1".to_string(), CLOSED), ("v2".to_string(), v2)];
    assert_eq!(milestones(&world), both(OPEN));

    world.destination.set_closed_milestones_ignored(false);
    clean(&world).await;
    assert_eq!(milestones(&world), both(CLOSED));
    assert_eq!(shown(&world, 1), native("v1"));
    assert_eq!(shown(&world, 2), native("v1"));
    assert_eq!(shown(&world, 3), native("v2"));
    let seen = world.destination.requests().len();
    clean(&world).await;
    assert!(writes(&world, seen).is_empty());

    // From then on, one that comes to a closed milestone is in it.
    issue(&world, "Four", v1);
    clean(&world).await;
    assert_eq!(shown(&world, 4), native("v1"));
}

/// A milestone deleted at the source leaves the fields lines that named it.
#[tokio::test(flavor = "multi_thread")]
async fn a_closed_milestone_deleted_at_the_source_leaves_the_fields_lines() {
    let (world, v1) = closed().await;
    issue(&world, "Two", v1);
    clean(&world).await;
    assert_eq!(shown(&world, 2), on_its_line("v1"));
    world.source.delete_milestone("acme", "widgets", v1);
    clean(&world).await;
    clean(&world).await;
    assert!(milestones(&world).is_empty());
    assert_eq!(shown(&world, 1), (None, None));
    assert_eq!(shown(&world, 2), (None, None));
}

/// GL-37: the closing waits for an issue that fails and is tried again, never for one the
/// destination refused.
#[tokio::test(flavor = "multi_thread")]
async fn the_closing_waits_for_the_issues_tried_again_and_for_no_refused_one() {
    for (status, waits) in [(503, true), (422, false)] {
        let world = world().await;
        let v1 = milestone(&world, "v1");
        issue(&world, "One", v1);
        issue(&world, "Two", v1);
        turn(&world, v1, CLOSED);
        let refused = |method: &Method, path: &str, body: &str| {
            *method == Method::POST && path.ends_with("/issues") && body.contains("Two")
        };
        world.destination.refuse_writes(status, refused);
        next(&world).await;
        assert_eq!(shown(&world, 1), native("v1"));
        let state = if waits { OPEN } else { CLOSED };
        assert_eq!(milestones(&world), only("v1", state), "{status}");

        world.destination.accept_writes();
        world.clock.advance(SignedDuration::from_mins(15));
        next(&world).await;
        assert_eq!(milestones(&world), only("v1", CLOSED), "{status}");
        if waits {
            assert_eq!(shown(&world, 2), native("v1"));
        }
    }
}

/// GL-37, ENG-83: a milestone created and not read back, once or again right after, isn't closed
/// before its issues are in it: nothing says yet that it is open.
#[tokio::test(flavor = "multi_thread")]
async fn a_milestone_created_and_not_read_back_waits_for_its_issues() {
    for answer in [
        Answer::NotFound,
        Answer::Unavailable(500),
        Answer::Unavailable(503),
    ] {
        for reads in 1..=2 {
            let world = world().await;
            let v1 = milestone(&world, "v1");
            issue(&world, "One", v1);
            issue(&world, "Two", v1);
            turn(&world, v1, CLOSED);
            let (forge, failing) = (world.destination.clone(), answer);
            let left = Mutex::new(None);
            world.destination.on_api_request(move |method, path| {
                let mut left = left.lock().unwrap();
                if *method == Method::POST && path.starts_with(MILESTONES) {
                    *left = Some(reads);
                } else if let Some(more @ 1..) = &mut *left
                    && *method == Method::GET
                    && path.starts_with(MILESTONES)
                {
                    *more -= 1;
                    forge.answer_api([failing]);
                }
            });
            for _ in 0..4 {
                world.clock.advance(SignedDuration::from_mins(15));
                next(&world).await;
            }
            let at = format!("{answer:?}, {reads} times");
            assert_eq!(milestones(&world), only("v1", CLOSED), "{at}");
            assert_eq!(shown(&world, 1), native("v1"), "{at}");
            assert_eq!(shown(&world, 2), native("v1"), "{at}");
        }
    }
}

/// SCOPE-17: only the closing waits. A milestone renamed as it closes leaves its title to the
/// next one, whose issues are in it.
#[tokio::test(flavor = "multi_thread")]
async fn a_milestone_renamed_as_it_closes_leaves_its_title_at_once() {
    let world = world().await;
    world.destination.refuse_taken_names();
    let first = milestone(&world, "Next");
    issue(&world, "One", first);
    clean(&world).await;

    let rename = |one: &mut Milestone| one.title = "v1".into();
    world
        .source
        .edit_milestone("acme", "widgets", first, rename);
    turn(&world, first, CLOSED);
    let second = milestone(&world, "Next");
    issue(&world, "Two", second);
    let report = clean(&world).await;
    assert_eq!(report.rejected, 0, "{report:?}");
    let mut held = milestones(&world);
    held.sort_by(|one, other| one.0.cmp(&other.0));
    assert_eq!(held, [("Next".into(), OPEN), ("v1".into(), CLOSED)]);
    assert_eq!(shown(&world, 1), native("v1"));
    assert_eq!(shown(&world, 2), native("Next"));
}

/// Its other fields are written while its closing waits, once.
#[tokio::test(flavor = "multi_thread")]
async fn a_milestone_whose_closing_waits_is_edited_meanwhile() {
    let world = world().await;
    let v1 = milestone(&world, "v1");
    issue(&world, "One", v1);
    clean(&world).await;
    let describe = |one: &mut Milestone| one.description = Some("The first.".into());
    world.source.edit_milestone("acme", "widgets", v1, describe);
    turn(&world, v1, CLOSED);
    issue(&world, "Two", v1);
    world.destination.refuse_writes(503, |method, path, _| {
        *method == Method::POST && path.ends_with("/issues")
    });
    let seen = world.destination.requests().len();
    for _ in 0..2 {
        next(&world).await;
    }
    let held = world
        .destination
        .milestones("replicas", "widgets")
        .remove(0);
    assert_eq!(held.description.as_deref(), Some("The first."));
    assert_eq!(held.state, OPEN);
    let written = writes(&world, seen).into_iter();
    let edits = written.filter(|write| write.ends_with("milestone"));
    assert_eq!(edits.count(), 1);

    world.destination.accept_writes();
    world.clock.advance(SignedDuration::from_mins(15));
    clean(&world).await;
    assert_eq!(milestones(&world), only("v1", CLOSED));
    assert_eq!(shown(&world, 2), native("v1"));
}

/// An issue the source never serves whole again, whose copy is there, holds no milestone open for
/// ever; on a first copy, a list that isn't whole holds them all.
#[tokio::test(flavor = "multi_thread")]
async fn an_issue_unreadable_for_good_holds_no_milestone_once_the_replica_is_complete() {
    let world = world().await;
    let v1 = milestone(&world, "v1");
    issue(&world, "One", v1);
    let other = world
        .source
        .open_issue("acme", "widgets", "ada", "Other", None);
    let unreadable = |unreadable| {
        world
            .source
            .set_issue_unreadable("acme", "widgets", other, unreadable);
    };
    turn(&world, v1, CLOSED);
    unreadable(true);
    next(&world).await;
    assert!(world.destination.issues("replicas", "widgets").is_empty());
    assert_ne!(
        milestones(&world),
        only("v1", CLOSED),
        "its issues are to come"
    );
    unreadable(false);
    clean(&world).await;
    assert_eq!(milestones(&world), only("v1", CLOSED));
    assert_eq!(shown(&world, 1), native("v1"));

    let v2 = milestone(&world, "v2");
    put(&world, 1, Some(v2));
    clean(&world).await;
    unreadable(true);
    rename(&world, other, "Other, again");
    turn(&world, v2, CLOSED);
    next(&world).await;
    let held = vec![("v1".to_string(), CLOSED), ("v2".to_string(), CLOSED)];
    assert_eq!(milestones(&world), held);
    assert_eq!(shown(&world, 1), native("v2"));
}

/// ENG-31, ENG-83: a milestone whose last write was never read back, then deleted on the replica,
/// is created again with its issues, though nothing ever said whether it was closed.
#[tokio::test(flavor = "multi_thread")]
async fn a_milestone_deleted_there_before_it_was_read_back_comes_back() {
    let (world, v1) = closed().await;
    let retitle = |one: &mut Milestone| one.title = "v1.0".into();
    world.source.edit_milestone("acme", "widgets", v1, retitle);
    let forge = world.destination.clone();
    let written = Mutex::new(false);
    world.destination.on_api_request(move |method, path| {
        let mut written = written.lock().unwrap();
        *written |= *method == Method::PATCH && path.starts_with(MILESTONES);
        if *written && *method == Method::GET && path.starts_with(MILESTONES) {
            forge.answer_api([Answer::Unavailable(500)]);
        }
    });
    next(&world).await;
    assert_eq!(milestones(&world), only("v1.0", CLOSED));
    world.destination.on_api_request(|_, _| {});
    let held = world.destination.milestones("replicas", "widgets");
    world
        .destination
        .delete_milestone("replicas", "widgets", held[0].id);

    for _ in 0..3 {
        world.clock.advance(SignedDuration::from_mins(15));
        next(&world).await;
    }
    assert_eq!(milestones(&world), only("v1.0", CLOSED));
    assert_eq!(shown(&world, 1), native("v1.0"));
}

/// An issue that names a closed milestone on its fields line, and that the source no longer
/// serves, doesn't hold it open once it is reopened and closed again.
#[tokio::test(flavor = "multi_thread")]
async fn an_issue_unreadable_since_it_named_a_milestone_does_not_hold_it_open() {
    let (world, v1) = closed().await;
    let late = issue(&world, "Late", v1);
    clean(&world).await;
    assert_eq!(shown(&world, late), on_its_line("v1"));
    let unreadable = |unreadable| {
        world
            .source
            .set_issue_unreadable("acme", "widgets", late, unreadable);
    };
    unreadable(true);
    turn(&world, v1, OPEN);
    next(&world).await;
    assert_eq!(milestones(&world), only("v1", OPEN));
    turn(&world, v1, CLOSED);
    for _ in 0..2 {
        next(&world).await;
    }
    assert_eq!(milestones(&world), only("v1", CLOSED));

    // Served again, it is in a milestone that is closed.
    unreadable(false);
    clean(&world).await;
    assert_eq!(shown(&world, late), on_its_line("v1"));
    assert_eq!(shown(&world, 1), native("v1"));
}

/// An update that fails holds its own milestone open, and no other.
#[tokio::test(flavor = "multi_thread")]
async fn an_update_that_fails_holds_its_own_milestone_alone() {
    let world = world().await;
    let (v1, v2) = (milestone(&world, "v1"), milestone(&world, "v2"));
    let one = world
        .source
        .open_issue("acme", "widgets", "ada", "One", None);
    issue(&world, "Two", v2);
    clean(&world).await;

    put(&world, one, Some(v1));
    turn(&world, v1, CLOSED);
    turn(&world, v2, CLOSED);
    world.destination.refuse_writes(503, |method, path, _| {
        *method == Method::PATCH && path == format!("{ISSUES}/1")
    });
    next(&world).await;
    let held = |v1| vec![("v1".to_string(), v1), ("v2".to_string(), CLOSED)];
    // The instance backs off after it, so that v2's closing may wait for the next pass too.
    assert_eq!(milestones(&world)[0], held(OPEN)[0]);

    world.destination.accept_writes();
    world.clock.advance(SignedDuration::from_mins(15));
    clean(&world).await;
    assert_eq!(milestones(&world), held(CLOSED));
    assert_eq!(shown(&world, 1), native("v1"));
}

/// ENG-32: a closed milestone deleted on the replica comes back with the issues it held.
#[tokio::test(flavor = "multi_thread")]
async fn a_closed_milestone_deleted_there_comes_back_with_its_issues() {
    let (world, v1) = closed().await;
    let held = world.destination.milestones("replicas", "widgets")[0].id;
    world
        .destination
        .delete_milestone("replicas", "widgets", held);
    world.source.edit_milestone("acme", "widgets", v1, |one| {
        one.description = Some("The first.".into());
    });
    for _ in 0..3 {
        clean(&world).await;
    }
    assert_eq!(milestones(&world), only("v1", CLOSED));
    assert_eq!(shown(&world, 1), native("v1"));
    let seen = world.destination.requests().len();
    clean(&world).await;
    assert!(writes(&world, seen).is_empty());
}

/// What an earlier release left: a milestone copied closed before its issues, which lost it, and
/// nothing recorded of its state. Its issues name it on their fields line, but those that are in
/// it; and nothing is asked of it again.
#[tokio::test(flavor = "multi_thread")]
async fn the_issues_an_earlier_release_left_without_their_milestone_name_it() {
    let (world, v1) = closed().await;
    issue(&world, "Two", v1);
    clean(&world).await;
    let one = copy(&world, 1);
    let state = rusqlite::Connection::open(world.dir.join("data/state.sqlite")).unwrap();
    // Without the state of the copies, the capability, or the fields line of the second.
    state
        .execute_batch(
            "UPDATE copies SET closed = NULL;
             DELETE FROM capabilities WHERE capability = 'issue.closed_milestone';
             UPDATE probes SET hash = NULL, result = NULL WHERE scope = 'beta';
             UPDATE copies SET written_fingerprint = 'an earlier rendering'
              WHERE kind = 'issue' AND copy_number = 2;
             DELETE FROM render_dependencies WHERE target = 'open_milestone';",
        )
        .unwrap();
    drop(state);
    world
        .destination
        .edit_issue("replicas", "widgets", 2, |issue| {
            issue.body = Some("Text.".into());
        });
    clean(&world).await;
    assert_eq!(shown(&world, 1), native("v1"));
    assert_eq!(copy(&world, 1).updated_at, one.updated_at, "not written");
    assert_eq!(shown(&world, 2), on_its_line("v1"));

    let seen = world.destination.requests().len();
    clean(&world).await;
    let asked = world.destination.requests()[seen..]
        .iter()
        .filter(|one| one.path.starts_with(MILESTONES))
        .count();
    assert_eq!(asked, 0);
}
