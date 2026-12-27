// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Issues on a destination that gives them their source's number and date to an owner alone,
//! as GitLab does (ticket #31: ENG-33, ENG-81, ENG-92, GL-21, GL-22, GL-26).

#[allow(dead_code)]
mod support;

use jiff::{SignedDuration, Timestamp};
use strait_engine::Report;
use strait_engine::retry::Within;
use strait_engine::sync_log::{Entry, Kind};
use support::{World, numbering_registry};

/// A world whose destination takes numbers and dates from Strait's account, an owner.
async fn owned() -> World {
    let mut world = World::new().await;
    world.connectors = numbering_registry;
    world
}

/// The account becomes an owner of the destination's organization, or no longer is one: it can
/// still write there.
fn set_owner(world: &World, owner: bool) {
    let destination = &world.destination;
    destination.set_owner("replicas", "strait-bot", owner);
    destination.set_can_create("replicas", "strait-bot", true);
    destination.set_permissions("replicas", "widgets", true, true);
}

/// Runs the next cycle, an hour later.
async fn next(world: &World) -> Report {
    world.clock.advance(SignedDuration::from_hours(1));
    world.run_once().await
}

fn open(world: &World, title: &str) -> u64 {
    world
        .source
        .open_issue("acme", "widgets", "ada", title, Some("Text"))
}

/// The destination's issues, by number and title.
fn numbered(world: &World) -> Vec<(u64, String)> {
    world
        .destination
        .issues("replicas", "widgets")
        .into_iter()
        .map(|issue| (issue.number, issue.title))
        .collect()
}

fn expected(issues: &[(u64, &str)]) -> Vec<(u64, String)> {
    issues
        .iter()
        .map(|(number, title)| (*number, title.to_string()))
        .collect()
}

fn entries(world: &World, kind: Kind) -> Vec<Entry> {
    world
        .log()
        .into_iter()
        .map(|logged| logged.entry)
        .filter(|entry| entry.kind == kind)
        .collect()
}

/// The capability entries, but those of the neutralisation techniques, which are none of what
/// a write found.
fn lowered(world: &World) -> Vec<Entry> {
    let mut entries = entries(world, Kind::Capability);
    entries.retain(|entry| {
        let capability = entry.field.as_deref().unwrap_or_default();
        !capability.starts_with("neutralisation.")
    });
    entries
}

fn refuse(world: &World, title: &'static str) {
    world.destination.refuse_writes(422, move |_, at, body| {
        at.ends_with("/issues") && body.contains(title)
    });
}

/// GL-21, GL-26: copies keep their source's numbers and dates, a number the source no longer
/// gives included, and an update writes neither again.
#[tokio::test(flavor = "multi_thread")]
async fn copies_keep_their_sources_numbers_and_dates() {
    let world = owned().await;
    let opened: Timestamp = world.now();
    for title in ["One", "Two", "Three"] {
        open(&world, title);
    }
    world
        .source
        .comment("acme", "widgets", 3, "ada", "Same here");
    world.source.delete_issue("acme", "widgets", 2);
    world.clock.advance(SignedDuration::from_hours(30));
    let report = world.run_once().await;
    assert_eq!(
        (
            report.issues_created,
            report.comments_created,
            report.native_found,
            report.failures
        ),
        (2, 1, 0, 0),
        "{report:?}"
    );
    assert_eq!(numbered(&world), expected(&[(1, "One"), (3, "Three")]));
    let copies = world.destination.issues("replicas", "widgets");
    assert!(copies.iter().all(|copy| copy.created_at == opened));
    let comments = world.destination.comments("replicas", "widgets", 3);
    assert_eq!(comments[0].created_at, opened);

    world
        .source
        .edit_issue("acme", "widgets", 3, |issue| issue.title = "Third".into());
    let report = next(&world).await;
    assert_eq!(
        (report.issues_updated, report.corrections, report.failures),
        (1, 0, 0),
        "{report:?}"
    );
    assert_eq!(numbered(&world), expected(&[(1, "One"), (3, "Third")]));
    assert_eq!(lowered(&world), []);
    assert!(entries(&world, Kind::Degraded).is_empty());
}

/// ENG-33, GL-21: a native issue holding a source number makes the copy take the next free
/// one, reported once. A later issue whose number that copy took isn't a native object's.
#[tokio::test(flavor = "multi_thread")]
async fn a_native_issue_holding_the_number_moves_the_copy_to_the_next_free_one() {
    let world = owned().await;
    world.run_once().await;
    open(&world, "One");
    world
        .destination
        .open_issue("replicas", "widgets", "strait-bot", "Native", None);
    let report = next(&world).await;
    assert_eq!(
        (report.issues_created, report.native_found, report.failures),
        (1, 1, 0),
        "{report:?}"
    );
    open(&world, "Two");
    let report = next(&world).await;
    assert_eq!(
        (report.issues_created, report.native_found, report.failures),
        (1, 0, 0),
        "{report:?}"
    );
    assert_eq!(
        numbered(&world),
        expected(&[(1, "Native"), (2, "One"), (3, "Two")])
    );
    let found = entries(&world, Kind::NativeObjectFound);
    let [found] = found.as_slice() else {
        panic!("one entry: {found:#?}");
    };
    assert_eq!(
        (found.before.as_deref(), found.after.as_deref()),
        (Some("1"), Some("2"))
    );
    assert_eq!(lowered(&world), []);
}

/// ENG-32: a copy deleted on the destination is created again at its source's number.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_copy_is_created_again_at_its_number() {
    let world = owned().await;
    for title in ["One", "Two", "Three"] {
        open(&world, title);
    }
    world.run_once().await;
    world.destination.delete_issue("replicas", "widgets", 2);
    world
        .source
        .edit_issue("acme", "widgets", 2, |issue| issue.title = "Second".into());
    let report = next(&world).await;
    assert_eq!(
        (report.issues_created, report.corrections, report.failures),
        (1, 1, 0),
        "{report:?}"
    );
    assert_eq!(
        numbered(&world),
        expected(&[(1, "One"), (2, "Second"), (3, "Three")])
    );
    assert!(entries(&world, Kind::NativeObjectFound).is_empty());
}

/// ENG-81, GL-22: an owner's rejected issue leaves a gap, with no stub, which a native issue
/// doesn't fill, and a retry creates it at its own number.
#[tokio::test(flavor = "multi_thread")]
async fn a_rejected_issue_leaves_a_gap_its_retry_fills() {
    let world = owned().await;
    for title in ["One", "Two", "Three"] {
        open(&world, title);
    }
    refuse(&world, "Two");
    let report = world.run_once().await;
    assert_eq!(
        (
            report.issues_created,
            report.stubs_created,
            report.rejected,
            report.native_found,
            report.failures
        ),
        (2, 0, 1, 0, 0),
        "{report:?}"
    );
    assert_eq!(numbered(&world), expected(&[(1, "One"), (3, "Three")]));
    world
        .destination
        .open_issue("replicas", "widgets", "strait-bot", "Native", None);
    let report = next(&world).await;
    assert_eq!(
        (report.stubs_created, report.rejected, report.failures),
        (0, 0, 0),
        "{report:?}"
    );

    world.destination.accept_writes();
    world
        .source
        .edit_issue("acme", "widgets", 2, |issue| issue.title = "Second".into());
    let report = next(&world).await;
    assert_eq!(
        (report.issues_created, report.native_found, report.failures),
        (1, 0, 0),
        "{report:?}"
    );
    assert_eq!(
        numbered(&world),
        expected(&[(1, "One"), (2, "Second"), (3, "Three"), (4, "Native")])
    );
    assert_eq!(entries(&world, Kind::Cleared).len(), 1);
}

/// ENG-81, ADR 0015: with Owner lost, an issue that left a gap stays rejected, whatever asks
/// for its retry, and is never created at another number. With Owner again, it is created.
#[tokio::test(flavor = "multi_thread")]
async fn a_gap_waits_for_owner() {
    let world = owned().await;
    for title in ["One", "Two", "Three"] {
        open(&world, title);
    }
    refuse(&world, "Two");
    world.run_once().await;
    world.destination.accept_writes();
    set_owner(&world, false);
    let kept = expected(&[(1, "One"), (3, "Three")]);

    // The probe's result changed, then its source, then a person asks: each would retry it.
    let report = next(&world).await;
    assert_eq!((report.rejected, report.failures), (0, 0), "{report:?}");
    assert_eq!(numbered(&world), kept);
    world
        .source
        .edit_issue("acme", "widgets", 2, |issue| issue.title = "Second".into());
    next(&world).await;
    assert_eq!(numbered(&world), kept);
    let within = Within {
        repository: None,
        destination: None,
        object: None,
    };
    let retried = world.retry_within(within).await.unwrap();
    assert_eq!(retried.cleared.len(), 1);
    let report = next(&world).await;
    assert_eq!(
        (report.rejected, report.stubs_created, report.failures),
        (1, 0, 0),
        "{report:?}"
    );
    assert_eq!(numbered(&world), kept);
    let rejected = entries(&world, Kind::Rejected);
    assert_eq!(rejected.last().unwrap().after.as_deref(), Some("refused"));

    set_owner(&world, true);
    let report = next(&world).await;
    assert_eq!(
        (report.issues_created, report.failures),
        (1, 0),
        "{report:?}"
    );
    assert_eq!(
        numbered(&world),
        expected(&[(1, "One"), (2, "Second"), (3, "Three")])
    );
}

/// ENG-81, ADR 0015: a gap waits for Owner even when no later issue has a copy yet. The next
/// number isn't its own: here a number deleted at the source is before it. No stub takes one
/// for it, and the issues after it go on.
#[tokio::test(flavor = "multi_thread")]
async fn a_gap_no_later_issue_follows_waits_for_owner_too() {
    let world = owned().await;
    open(&world, "One");
    let never_seen = open(&world, "Never seen");
    world.source.delete_issue("acme", "widgets", never_seen);
    open(&world, "Three");
    refuse(&world, "Three");
    world.run_once().await;
    set_owner(&world, false);
    world.destination.accept_writes();
    let report = next(&world).await;
    assert_eq!(
        (report.issues_created, report.stubs_created, report.failures),
        (0, 0, 0),
        "{report:?}"
    );
    assert_eq!(numbered(&world), expected(&[(1, "One")]));

    open(&world, "Four");
    let report = next(&world).await;
    assert_eq!(
        (report.issues_created, report.stubs_created, report.failures),
        (1, 0, 0),
        "{report:?}"
    );
    assert_eq!(numbered(&world), expected(&[(1, "One"), (2, "Four")]));

    set_owner(&world, true);
    let within = Within {
        repository: None,
        destination: None,
        object: None,
    };
    world.retry_within(within).await.unwrap();
    next(&world).await;
    assert_eq!(
        numbered(&world),
        expected(&[(1, "One"), (2, "Four"), (3, "Three")])
    );
}

/// ADR 0015: Strait stopped while it sets a refused issue aside still knows that the issue
/// left its number free, and gives it no other once its account is no longer Owner.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_cut_short_never_loses_its_gap() {
    let world = owned().await;
    open(&world, "One");
    world.run_once().await;
    open(&world, "Two");
    refuse(&world, "Two");
    let state = || rusqlite::Connection::open(world.dir.join("data/state.sqlite")).unwrap();
    let stop = "CREATE TRIGGER stop BEFORE INSERT ON rejections
                BEGIN SELECT RAISE(ABORT, 'stopped'); END";
    state().execute_batch(stop).unwrap();
    let stopped = next(&world).await;
    assert_eq!(
        (stopped.failures, stopped.issues_created),
        (1, 0),
        "{stopped:?}"
    );
    state().execute_batch("DROP TRIGGER stop").unwrap();

    set_owner(&world, false);
    world.destination.accept_writes();
    let report = next(&world).await;
    assert_eq!(
        (report.issues_created, report.stubs_created, report.failures),
        (0, 0, 0),
        "{report:?}"
    );
    assert_eq!(numbered(&world), expected(&[(1, "One")]));
}

/// The world after a first cycle whose creates of "Gone" and what follows failed, and "Gone",
/// with its comment, deleted on the source since: before any copy of it.
async fn gone_before_its_copy(world: &World, after: &[&str]) {
    open(world, "One");
    let gone = open(world, "Gone");
    world
        .source
        .comment("acme", "widgets", gone, "ada", "Gone too");
    for title in after {
        open(world, title);
    }
    world.break_creates("/issues", "Gone");
    world.run_once().await;
    world.source.delete_issue("acme", "widgets", gone);
    world.destination.accept_writes();
}

/// How many reads of single issues or comments the source got.
fn reads(world: &World) -> usize {
    let requests = world.source.requests();
    requests
        .iter()
        .filter(|request| request.path.contains("/issues/2"))
        .count()
}

/// ENG-92: on a destination that gives issues their number, one deleted at the source before
/// any copy leaves a gap: no stub, nothing queued there, and the creates after it go on.
#[tokio::test(flavor = "multi_thread")]
async fn an_issue_gone_before_its_copy_leaves_a_gap_and_no_queue() {
    let world = owned().await;
    gone_before_its_copy(&world, &["Three"]).await;
    let report = next(&world).await;
    assert_eq!(
        (report.issues_created, report.stubs_created, report.failures),
        (1, 0, 0),
        "{report:?}"
    );
    assert_eq!(numbered(&world), expected(&[(1, "One"), (3, "Three")]));

    let seen = reads(&world);
    assert!(seen > 0, "it was read once, and found gone");
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(reads(&world), seen, "it is read no more");
    // Losing Owner owes it no stub: a later issue is there, at its own number.
    set_owner(&world, false);
    let report = next(&world).await;
    assert_eq!(
        (report.stubs_created, report.failures),
        (0, 0),
        "{report:?}"
    );
    assert_eq!(reads(&world), seen);
}

/// ENG-92: with Owner lost before any later issue is copied, the gap gets its stub, so that
/// the next issue keeps its number.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_issues_gap_gets_a_stub_once_numbers_follow_creation() {
    let world = owned().await;
    gone_before_its_copy(&world, &[]).await;
    let report = next(&world).await;
    assert_eq!(
        (report.stubs_created, report.failures),
        (0, 0),
        "{report:?}"
    );
    set_owner(&world, false);
    open(&world, "Three");
    let report = next(&world).await;
    assert_eq!(
        (report.issues_created, report.stubs_created, report.failures),
        (1, 1, 0),
        "{report:?}"
    );
    assert_eq!(
        numbered(&world),
        expected(&[(1, "One"), (2, "Deleted at the source"), (3, "Three")])
    );
}

/// GL-8: an account that isn't an owner asks for no number or date, which the forge would drop
/// without a word: nothing is downgraded, and a rejected issue gets a stub.
#[tokio::test(flavor = "multi_thread")]
async fn without_owner_numbers_follow_creation() {
    let world = owned().await;
    set_owner_before_provisioning(&world);
    for title in ["One", "Two", "Three"] {
        open(&world, title);
    }
    refuse(&world, "Two");
    let report = world.run_once().await;
    assert_eq!(
        (report.issues_created, report.stubs_created, report.failures),
        (2, 1, 0),
        "{report:?}"
    );
    let lowered: Vec<_> = entries(&world, Kind::Capability)
        .into_iter()
        .filter(|entry| entry.after.as_deref() == Some("downgraded"))
        .collect();
    assert!(lowered.is_empty(), "{lowered:#?}");
    assert!(entries(&world, Kind::Degraded).is_empty());
}

fn set_owner_before_provisioning(world: &World) {
    world.destination.set_owner("replicas", "strait-bot", false);
    world
        .destination
        .set_can_create("replicas", "strait-bot", true);
}

/// GL-45: a destination that links the source's issues as its tracker is told so when a text
/// is composed for it, and an `ABC-N` of the source's links to none of them; without
/// signposting there is no such tracker, and nothing to change.
#[tokio::test(flavor = "multi_thread")]
async fn a_text_for_a_replica_with_an_external_tracker_links_nothing_there() {
    for (protections, expected) in [
        ("", "See `ABC-1`"),
        ("protections = { signposting = false }", "See ABC-1"),
    ] {
        let mut world = World::with(protections).await;
        world.connectors = numbering_registry;
        let source = &world.source;
        source.open_issue("acme", "widgets", "ada", "One", Some("See ABC-1"));
        source.comment("acme", "widgets", 1, "ada", "See ABC-1");
        world.run_once().await;
        let issue = world.destination.issues("replicas", "widgets").remove(0);
        let comment = world.destination.comments("replicas", "widgets", 1);
        for body in [issue.body, comment[0].body.clone()] {
            let body = body.unwrap();
            assert!(body.ends_with(&format!("\n{expected}")), "{body}");
        }
    }
}
