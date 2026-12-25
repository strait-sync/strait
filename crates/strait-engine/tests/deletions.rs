// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Issues deleted and transferred at the source (ticket #38: ENG-20, ENG-69, ENG-71, ENG-72;
//! ENG-A5, ENG-A17), from a fake-forge source to a fake-forge destination: a deletion is
//! confirmed before anything is written, and the copy left is a stub that keeps its number.

#[allow(dead_code)]
mod support;

use std::sync::atomic::{AtomicBool, Ordering};

use http::Method;
use jiff::SignedDuration;
use strait_engine::Report;
use strait_engine::sync_log::{Kind, Logged};
use strait_fake_forge::api::Issue;
use strait_sdk::model::IssueState;
use support::{World, numbering_registry};

const CYCLE: SignedDuration = SignedDuration::from_mins(5);

async fn after(world: &World, time: SignedDuration) -> Report {
    world.clock.advance(time);
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    report
}

/// A world whose `widgets` has these issues, numbered from 1, each copied.
async fn copied(titles: &[&str]) -> World {
    let world = World::new().await;
    for title in titles {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, Some("SENTINEL-BODY"));
    }
    after(&world, CYCLE).await;
    assert_eq!(numbered(&world, "widgets").len(), titles.len());
    world
}

/// The issues of a replica, by number.
fn numbered(world: &World, replica: &str) -> Vec<(u64, String)> {
    let copies = world.destination.issues("replicas", replica);
    copies
        .into_iter()
        .map(|copy| (copy.number, copy.title))
        .collect()
}

fn copy(world: &World, replica: &str, number: u64) -> Issue {
    let copies = world.destination.issues("replicas", replica);
    copies
        .into_iter()
        .find(|copy| copy.number == number)
        .unwrap()
}

/// Asserts that a copy is a stub whose text is `text`, with nothing else of the source than its
/// origin marker.
fn assert_stub(copy: &Issue, text: &str) {
    assert_eq!(copy.title, "Deleted at the source");
    assert_eq!(copy.state, IssueState::Closed);
    assert!(copy.locked);
    assert!(copy.labels.is_empty());
    assert_eq!(copy.milestone, None);
    let body = copy.body.as_deref().unwrap();
    let marker = body
        .strip_prefix("<!-- strait:attribution -->\n<!-- strait origin ")
        .unwrap_or_else(|| panic!("{body}"));
    let (_, rest) = marker.split_once(" -->\n").unwrap();
    assert_eq!(rest, format!("<!-- /strait -->\n\n{text}"));
}

/// The requests the source received for issues since `seen`, which moves to now.
fn issue_requests(world: &World, seen: &mut usize) -> Vec<String> {
    let requests = world.source.requests();
    let paths = requests[*seen..]
        .iter()
        .map(|request| request.path.clone())
        .filter(|path| path.contains("/issue"))
        .collect();
    *seen = requests.len();
    paths
}

/// ENG-A5 (part), ENG-A17 (part), ENG-20, ENG-71.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_issue_s_copy_becomes_a_stub_that_keeps_its_number() {
    let world = World::new().await;
    let source = &world.source;
    let label = source.create_label("acme", "widgets", "bug", "#d73a4a");
    let milestone = source.create_milestone("acme", "widgets", "v1.0");
    for title in ["One", "Two", "Three"] {
        source.open_issue("acme", "widgets", "ada", title, Some("SENTINEL-BODY"));
    }
    source.edit_issue("acme", "widgets", 2, |issue| {
        issue.labels = vec![label];
        issue.milestone = Some(milestone);
    });
    source.comment("acme", "widgets", 2, "ada", "SENTINEL-COMMENT");
    after(&world, CYCLE).await;
    world
        .destination
        .comment("replicas", "widgets", 2, "strait-bot", "A native comment");
    assert_eq!(
        world.destination.comments("replicas", "widgets", 2).len(),
        2
    );

    let mut seen = source.requests().len();
    source.delete_issue("acme", "widgets", 2);
    let report = after(&world, CYCLE).await;
    assert_eq!(
        (report.issues_updated, report.comments_removed),
        (1, 1),
        "{report:?}"
    );
    assert_eq!(
        numbered(&world, "widgets"),
        [
            (1, "One".into()),
            (2, "Deleted at the source".into()),
            (3, "Three".into())
        ]
    );
    let stub = copy(&world, "widgets", 2);
    assert_stub(&stub, "This issue was deleted at the source.");
    let left = world.destination.comments("replicas", "widgets", 2);
    let left: Vec<_> = left
        .iter()
        .map(|comment| comment.body.as_deref().unwrap())
        .collect();
    assert_eq!(left, ["A native comment"]);
    assert!(!issue_requests(&world, &mut seen).is_empty());

    // Its deletion is known: nothing is read or written for it again.
    for _ in 0..2 {
        let report = after(&world, CYCLE).await;
        assert_eq!(report.issues_updated, 0, "{report:?}");
        assert_eq!(issue_requests(&world, &mut seen), Vec::<String>::new());
    }
    assert_eq!(copy(&world, "widgets", 2), stub);
}

/// Transfers the issue 2 of a source whose `gadgets` has an issue of its own, and returns the
/// number of its successor there.
fn transfer(world: &World) -> u64 {
    let successor = world.source.transfer_issue("acme", "widgets", 2, "gadgets");
    assert_eq!(successor, 2);
    successor
}

/// A world whose issue `Two` of `widgets` has a comment, and is named by the issue `One`.
async fn with_gadgets(extra: &str) -> World {
    let world = World::with(extra).await;
    let source = &world.source;
    source.repository("acme", "gadgets");
    source.open_issue("acme", "gadgets", "ada", "Gadget", None);
    source.open_issue("acme", "widgets", "ada", "One", Some("See #2."));
    source.open_issue("acme", "widgets", "ada", "Two", Some("SENTINEL-BODY"));
    source.comment("acme", "widgets", 2, "ada", "SENTINEL-COMMENT");
    after(&world, CYCLE).await;
    assert_eq!(
        world.destination.comments("replicas", "widgets", 2).len(),
        1
    );
    assert!(text(&world, 1).ends_with("\n\nSee #2."));
    world
}

/// The body of the copy of an issue of `widgets`.
fn text(world: &World, number: u64) -> String {
    copy(world, "widgets", number).body.unwrap()
}

/// ENG-A5 (part), ENG-69, ENG-42: the old copy points at the successor's, which takes its
/// comments, and so does what named the issue.
#[tokio::test(flavor = "multi_thread")]
async fn a_transferred_issue_s_old_copy_is_a_stub_that_points_at_its_successor_s() {
    let world = with_gadgets("").await;
    transfer(&world);
    after(&world, CYCLE).await;
    after(&world, CYCLE).await;

    assert_eq!(
        numbered(&world, "gadgets"),
        [(1, "Gadget".into()), (2, "Two".into())]
    );
    assert_eq!(
        world.destination.comments("replicas", "gadgets", 2).len(),
        1
    );
    assert_stub(
        &copy(&world, "widgets", 2),
        "This issue was moved to replicas/gadgets#2.",
    );
    assert!(
        world
            .destination
            .comments("replicas", "widgets", 2)
            .is_empty()
    );
    assert!(text(&world, 1).ends_with("\n\nSee replicas/gadgets#2."));

    let mut seen = world.source.requests().len();
    let report = after(&world, CYCLE).await;
    assert_eq!(report.issues_updated, 0, "{report:?}");
    assert_eq!(issue_requests(&world, &mut seen), Vec::<String>::new());
}

/// ENG-69: with no replica of the successor's repository there, its source URL.
#[tokio::test(flavor = "multi_thread")]
async fn a_successor_that_isn_t_replicated_is_pointed_at_on_the_source() {
    let world = with_gadgets("include = [{ name = \"widgets\" }]").await;
    transfer(&world);
    after(&world, CYCLE).await;
    let link = format!(
        "[acme/gadgets#2]({}acme/gadgets/issues/2)",
        world.source.url()
    );
    let stub = copy(&world, "widgets", 2);
    assert_stub(&stub, &format!("This issue was moved to {link}."));
    after(&world, CYCLE).await;
    assert!(text(&world, 1).ends_with(&format!("\n\nSee {link}.")));
    assert_eq!(copy(&world, "widgets", 2), stub);
}

/// ENG-20, ENG-A5 (part): a source that can't say whether the repository still answers says
/// nothing of the issue, and the next cycle asks again.
#[tokio::test(flavor = "multi_thread")]
async fn no_deletion_is_recorded_while_the_repository_can_t_be_read() {
    let world = copied(&["One", "Two"]).await;
    let source = world.source.clone();
    source.delete_issue("acme", "widgets", 2);
    let lost = AtomicBool::new(false);
    let forge = source.clone();
    source.on_api_request(move |_, path| {
        // Its keys were listed, and then the access goes.
        if path.ends_with("/widgets/issues/2") && !lost.swap(true, Ordering::Relaxed) {
            forge.set_access("acme", "widgets", false);
        }
    });
    world.clock.advance(CYCLE);
    let report = world.run_once().await;
    assert_eq!(report.failures, 1, "{report:?}");
    assert_eq!(
        numbered(&world, "widgets"),
        [(1, "One".into()), (2, "Two".into())]
    );

    source.set_access("acme", "widgets", true);
    after(&world, CYCLE).await;
    assert_eq!(copy(&world, "widgets", 2).title, "Deleted at the source");
}

/// ENG-20, ADR 0008: a source that counts as many issues as before holds another one.
#[tokio::test(flavor = "multi_thread")]
async fn an_issue_opened_meanwhile_doesn_t_hide_a_deletion() {
    let world = copied(&["One", "Two"]).await;
    world.source.delete_issue("acme", "widgets", 1);
    world
        .source
        .open_issue("acme", "widgets", "ada", "Three", None);
    after(&world, CYCLE).await;
    assert_eq!(
        numbered(&world, "widgets"),
        [
            (1, "Deleted at the source".into()),
            (2, "Two".into()),
            (3, "Three".into())
        ]
    );
}

/// ENG-72, ENG-69: what someone wrote on the copy, or on the stub since, goes with the next
/// write, and is in the sync log. The pointer is rendered again once the successor's copy
/// appears.
#[tokio::test(flavor = "multi_thread")]
async fn a_stub_edited_on_the_replica_is_corrected() {
    let world = with_gadgets("").await;
    let edit = |title: &'static str| {
        world
            .destination
            .edit_issue("replicas", "widgets", 2, move |issue| {
                issue.title = title.into();
                issue.state = IssueState::Open;
            });
    };
    edit("Edited before");
    transfer(&world);
    world.break_creates("/gadgets/issues", "Two");
    world.clock.advance(CYCLE);
    let report = world.run_once().await;
    assert_eq!((report.corrections, report.failures), (1, 1), "{report:?}");
    let link = format!(
        "[acme/gadgets#2]({}acme/gadgets/issues/2)",
        world.source.url()
    );
    assert_stub(
        &copy(&world, "widgets", 2),
        &format!("This issue was moved to {link}."),
    );

    edit("Edited since");
    world.destination.accept_writes();
    after(&world, CYCLE).await;
    after(&world, CYCLE).await;
    assert_stub(
        &copy(&world, "widgets", 2),
        "This issue was moved to replicas/gadgets#2.",
    );
    let corrected = |logged: &Logged| logged.entry.kind == Kind::Correction;
    let log: Vec<_> = world.log().into_iter().filter(corrected).collect();
    assert_eq!(log.len(), 2, "{log:?}");
}

/// ENG-92, ENG-69: one transferred before any copy keeps its number too.
#[tokio::test(flavor = "multi_thread")]
async fn an_issue_transferred_before_its_copy_leaves_a_stub_at_its_number() {
    let world = World::new().await;
    world.source.repository("acme", "gadgets");
    after(&world, CYCLE).await;
    for title in ["One", "Two", "Three"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, None);
    }
    world.break_creates("/widgets/issues", "One");
    world.clock.advance(CYCLE);
    world.run_once().await;
    world.source.transfer_issue("acme", "widgets", 2, "gadgets");
    world.destination.accept_writes();
    after(&world, CYCLE).await;
    after(&world, CYCLE).await;
    assert_eq!(
        numbered(&world, "widgets"),
        [
            (1, "One".into()),
            (2, "Deleted at the source".into()),
            (3, "Three".into())
        ]
    );
    assert_stub(
        &copy(&world, "widgets", 2),
        "This issue was moved to replicas/gadgets#1.",
    );
}

/// ENG-71: Strait's comments go even where the destination refuses the stub, which waits as
/// any refused copy does (ENG-78).
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_stub_still_loses_strait_s_comments() {
    let world = with_gadgets("").await;
    world.source.delete_issue("acme", "widgets", 2);
    world.destination.refuse_writes(422, |method, path, _| {
        *method == Method::PATCH && path.ends_with("/widgets/issues/2")
    });
    let report = after(&world, CYCLE).await;
    assert_eq!(
        (report.rejected, report.comments_removed),
        (1, 1),
        "{report:?}"
    );
    assert_eq!(copy(&world, "widgets", 2).title, "Two");
    assert!(
        world
            .destination
            .comments("replicas", "widgets", 2)
            .is_empty()
    );
}

/// ENG-32, ENG-71: a destination that gives an issue its source's number gives it to the stub
/// too, when somebody deleted the copy there.
#[tokio::test(flavor = "multi_thread")]
async fn a_stub_in_place_of_a_copy_deleted_there_takes_its_number_again() {
    let mut world = World::new().await;
    world.connectors = numbering_registry;
    for title in ["One", "Two", "Three"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, None);
    }
    after(&world, CYCLE).await;
    world.destination.delete_issue("replicas", "widgets", 2);
    world.source.delete_issue("acme", "widgets", 2);
    after(&world, CYCLE).await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "Four", None);
    after(&world, CYCLE).await;
    assert_stub(
        &copy(&world, "widgets", 2),
        "This issue was deleted at the source.",
    );
    assert_eq!(copy(&world, "widgets", 4).title, "Four");
}

/// ENG-20, ADR 0008: an issue the source can't read whole, one Strait copied or a new one, hides
/// no deletion in its repository.
#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_issue_doesn_t_hide_a_deletion() {
    let world = copied(&["One", "Two", "Three"]).await;
    let source = &world.source;
    source.edit_issue("acme", "widgets", 1, |issue| issue.title = "Edited".into());
    source.set_issue_unreadable("acme", "widgets", 1, true);
    source.delete_issue("acme", "widgets", 2);
    after(&world, CYCLE).await;
    assert_stub(
        &copy(&world, "widgets", 2),
        "This issue was deleted at the source.",
    );
    assert_eq!(copy(&world, "widgets", 1).title, "One");

    source.open_issue("acme", "widgets", "ada", "Four", None);
    source.set_issue_unreadable("acme", "widgets", 4, true);
    source.delete_issue("acme", "widgets", 3);
    after(&world, CYCLE).await;
    assert_stub(
        &copy(&world, "widgets", 3),
        "This issue was deleted at the source.",
    );
}
