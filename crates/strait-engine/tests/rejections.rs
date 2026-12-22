// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Copies a destination refuses, set aside with a rejection record until something changes,
//! while the rest of the batch goes on; the issues that wait for one or go without it; and
//! the stub that keeps later numbers in place (ticket #28: ENG-14, ENG-28, ENG-77 to
//! ENG-81, ST-8, ST-26; ENG-A4, ENG-A8, ENG-A18, ST-A8, FJ-A4 in part).

#[allow(dead_code)]
mod support;

use http::Method;
use jiff::SignedDuration;
use strait_engine::Report;
use strait_engine::retry::Within;
use strait_engine::sync_log::{Entry, Kind};
use support::World;

/// Runs the next cycle, an hour later, when labels and milestones are listed again.
async fn next(world: &World) -> Report {
    world.clock.advance(SignedDuration::from_hours(1));
    world.run_once().await
}

/// The `rejected` and `cleared` entries of the sync log.
fn entries(world: &World) -> Vec<Entry> {
    world
        .log()
        .into_iter()
        .map(|logged| logged.entry)
        .filter(|entry| matches!(entry.kind, Kind::Rejected | Kind::Cleared))
        .collect()
}

/// The destination refuses, with `status`, every write to a path ending in `path` whose
/// body holds `text`.
fn refuse(world: &World, status: u16, path: &'static str, text: &'static str) {
    world.destination.refuse_writes(status, move |_, at, body| {
        at.ends_with(path) && body.contains(text)
    });
}

/// The API writes the destination received since `seen`, which moves to now.
fn writes(world: &World, seen: &mut usize) -> Vec<String> {
    let requests = world.destination.requests();
    let writes = requests[*seen..]
        .iter()
        .filter(|request| request.method != Method::GET && request.path.starts_with("/api/"))
        .map(|request| format!("{} {}", request.method, request.path))
        .collect();
    *seen = requests.len();
    writes
}

/// ENG-A18, ENG-A8 (part): a label the destination refuses is set aside, its issue written
/// without it, and nothing more is sent for it until it changes on the source.
#[tokio::test(flavor = "multi_thread")]
async fn a_rejected_label_waits_for_its_source_to_change() {
    let world = World::new().await;
    let label = world
        .source
        .create_label("acme", "widgets", "area/ui", "#c5def5");
    let number = world
        .source
        .open_issue("acme", "widgets", "ada", "Widgets break", None);
    world.source.edit_issue("acme", "widgets", number, |issue| {
        issue.labels = vec![label];
    });
    refuse(&world, 422, "/labels", "area/ui");

    let report = world.run_once().await;
    assert_eq!(
        (report.rejected, report.issues_created, report.failures),
        (1, 1, 0),
        "{report:?}"
    );
    let copies = world.destination.issues("replicas", "widgets");
    assert!(copies[0].labels.is_empty(), "{:?}", copies[0]);
    let logged = entries(&world);
    let [rejected] = logged.as_slice() else {
        panic!("one entry: {logged:#?}");
    };
    assert_eq!(rejected.kind, Kind::Rejected);
    assert_eq!(rejected.origin.as_ref().unwrap().key, label.to_string());
    let copy = rejected.copy.as_ref().unwrap();
    assert_eq!(
        (copy.sync.as_str(), copy.destination.as_str(), &copy.key),
        ("main", "home", &None)
    );
    assert_eq!(rejected.after.as_deref(), Some("validation"));

    // The destination would take it now, but nothing that decides it changed.
    world.destination.accept_writes();
    let mut seen = world.destination.requests().len();
    let report = next(&world).await;
    assert_eq!((report.rejected, report.failures), (0, 0), "{report:?}");
    assert_eq!(writes(&world, &mut seen), Vec::<String>::new());
    assert_eq!(entries(&world).len(), 1);

    world.source.edit_label("acme", "widgets", label, |label| {
        label.color = "#d73a4a".into();
    });
    let report = next(&world).await;
    assert_eq!(
        (report.labels_created, report.failures),
        (1, 0),
        "{report:?}"
    );
    let logged = entries(&world);
    assert_eq!(logged.len(), 2, "{logged:#?}");
    assert_eq!(logged[1].kind, Kind::Cleared);
    assert_eq!(logged[1].origin, logged[0].origin);
    assert_eq!(logged[1].before.as_deref(), Some("validation"));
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

fn expected(titles: [&str; 3]) -> Vec<(u64, String)> {
    (1..).zip(titles.map(String::from)).collect()
}

/// A world whose source has the issues One, Two and Three, Two holding a comment, with the
/// destination refusing to create Two.
async fn refusing_two() -> World {
    let world = World::new().await;
    for title in ["One", "Two", "Three"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, Some("Text"));
    }
    world
        .source
        .comment("acme", "widgets", 2, "ada", "Same here");
    refuse(&world, 422, "/issues", "Two");
    world
}

/// ENG-81, FJ-A4 (part): a rejected create is followed by a stub, which keeps its number and
/// those after it. Its comments wait, rejected themselves by nothing (ENG-80). A retry
/// writes the issue over the stub, at its own number, then its comments.
#[tokio::test(flavor = "multi_thread")]
async fn a_rejected_issue_gets_a_stub_in_its_place_until_it_is_written() {
    let world = refusing_two().await;
    let report = world.run_once().await;
    assert_eq!(
        (
            report.issues_created,
            report.stubs_created,
            report.rejected,
            report.comments_created,
            report.failures
        ),
        (2, 1, 1, 0, 0),
        "{report:?}"
    );
    assert_eq!(
        numbered(&world),
        expected(["One", "Not available on this replica", "Three"])
    );
    let stub = &world.destination.issues("replicas", "widgets")[1];
    let body = stub.body.as_deref().unwrap();
    assert!(!body.contains("Text") && !body.contains("ada"), "{body}");
    assert!(stub.locked);
    assert_eq!(entries(&world).len(), 1);

    // Nothing changed: neither the issue, nor its stub, nor its comment is sent.
    let mut seen = world.destination.requests().len();
    let report = next(&world).await;
    assert_eq!((report.rejected, report.failures), (0, 0), "{report:?}");
    assert_eq!(writes(&world, &mut seen), Vec::<String>::new());

    world.destination.accept_writes();
    world
        .source
        .edit_issue("acme", "widgets", 2, |issue| issue.title = "Second".into());
    let report = next(&world).await;
    assert_eq!(
        (
            report.issues_created,
            report.issues_updated,
            report.comments_created,
            report.corrections,
            report.failures
        ),
        (0, 1, 1, 0, 0),
        "{report:?}"
    );
    assert_eq!(numbered(&world), expected(["One", "Second", "Three"]));
    let kinds: Vec<Kind> = entries(&world).iter().map(|entry| entry.kind).collect();
    assert_eq!(kinds, [Kind::Rejected, Kind::Cleared]);

    let report = next(&world).await;
    assert_eq!(report.issues_updated, 0, "written once: {report:?}");
}

/// ENG-81: when the destination refuses the stub too, the numbers after it shift, and
/// neither is sent again until something changes.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_stub_lets_the_later_numbers_shift() {
    let world = refusing_two().await;
    refuse(&world, 422, "/issues", "Not available on this replica");
    let report = world.run_once().await;
    assert_eq!(
        (
            report.issues_created,
            report.stubs_created,
            report.rejected,
            report.failures
        ),
        (2, 0, 1, 0),
        "{report:?}"
    );
    assert_eq!(
        numbered(&world),
        [(1, "One".to_string()), (2, "Three".to_string())]
    );
    assert_eq!(entries(&world).len(), 1, "one rejection: the issue's");

    let mut seen = world.destination.requests().len();
    next(&world).await;
    assert_eq!(writes(&world, &mut seen), Vec::<String>::new());

    world.destination.accept_writes();
    world
        .source
        .edit_issue("acme", "widgets", 2, |issue| issue.title = "Second".into());
    let report = next(&world).await;
    assert_eq!(
        (report.issues_created, report.comments_created),
        (1, 1),
        "{report:?}"
    );
    assert_eq!(numbered(&world)[2], (3, "Second".to_string()));
}

/// A stub that fails for now is still owed: the creates after it wait for it, and the next
/// cycle writes it in its place without sending the rejected issue again (ENG-81).
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_stub_holds_the_creates_until_it_lands() {
    let world = refusing_two().await;
    world.break_creates("/issues", "Not available on this replica");
    let report = world.run_once().await;
    assert_eq!(
        (report.issues_created, report.rejected, report.failures),
        (1, 1, 1),
        "{report:?}"
    );

    world.destination.accept_writes();
    let report = next(&world).await;
    assert_eq!(
        (
            report.issues_created,
            report.stubs_created,
            report.rejected,
            report.failures
        ),
        (1, 1, 0, 0),
        "{report:?}"
    );
    assert_eq!(
        numbered(&world),
        expected(["One", "Not available on this replica", "Three"])
    );
}

/// Changes the state directly, as an earlier release would have left it.
fn state(world: &World, change: &str) {
    let connection = rusqlite::Connection::open(world.dir.join("data/state.sqlite")).unwrap();
    assert_eq!(connection.execute(change, []).unwrap(), 1, "{change}");
}

/// ENG-A18 (part): a rejected copy is skipped until one of its triggers changes: its
/// destination connector's version, Strait's rendering, a probe's result for its scope, or
/// the destination's section of the configuration. A daily probe that finds the same is
/// none of them.
#[tokio::test(flavor = "multi_thread")]
async fn a_rejected_copy_is_retried_when_one_of_its_keys_changes() {
    type Trigger = fn(&mut World);
    let triggers: [(&str, Trigger); 4] = [
        ("the connector's version", |world| {
            state(world, "UPDATE rejections SET connector_version = '0.0.1'");
        }),
        ("the rendering version", |world| {
            state(world, "UPDATE rejections SET rendering_version = 0");
        }),
        ("a probe's result", |world| {
            world.destination.set_version(Some("18.0.0"));
        }),
        ("the configuration", |world| {
            let main = world.config.syncs.get_mut("main").unwrap();
            main.destinations.get_mut("home").unwrap().archive_orphaned = true;
        }),
    ];
    for (name, change) in triggers {
        let mut world = World::new().await;
        world.destination.set_version(Some("17.0.3"));
        world
            .source
            .create_label("acme", "widgets", "area/ui", "#c5def5");
        refuse(&world, 422, "/labels", "area/ui");
        assert_eq!(world.run_once().await.rejected, 1, "{name}");
        world.destination.accept_writes();

        // A day later: the probes ran again, and found the same.
        world.clock.advance(SignedDuration::from_hours(25));
        assert_eq!(world.run_once().await.labels_created, 0, "{name}");

        change(&mut world);
        let report = next(&world).await;
        assert_eq!(report.labels_created, 1, "{name}: {report:?}");
        assert_eq!(entries(&world).len(), 2, "{name}");
    }
}

/// ENG-78, ST-26: a retry refused again keeps the record and logs nothing; one refused with
/// another outcome is another rejection.
#[tokio::test(flavor = "multi_thread")]
async fn a_retry_refused_again_logs_nothing() {
    let world = World::new().await;
    let label = world
        .source
        .create_label("acme", "widgets", "area/ui", "#c5def5");
    refuse(&world, 422, "/labels", "area/ui");
    world.run_once().await;
    let recolor = |color: &str| {
        world.source.edit_label("acme", "widgets", label, |label| {
            label.color = color.into();
        });
    };

    recolor("#d73a4a");
    let mut seen = world.destination.requests().len();
    let report = next(&world).await;
    assert_eq!((report.rejected, report.failures), (0, 0), "{report:?}");
    assert_eq!(writes(&world, &mut seen).len(), 1, "tried once");
    assert_eq!(entries(&world).len(), 1);

    // A native label holds the name now.
    world.destination.accept_writes();
    refuse(&world, 409, "/labels", "area/ui");
    recolor("#0e8a16");
    let report = next(&world).await;
    assert_eq!((report.rejected, report.failures), (1, 0), "{report:?}");
    let logged = entries(&world);
    assert_eq!(logged.len(), 2, "{logged:#?}");
    assert_eq!(logged[1].kind, Kind::Rejected);
    assert_eq!(logged[1].after.as_deref(), Some("path_taken"));
}

/// ENG-A8 (part): an update the destination refuses leaves the copy as it was, and the other
/// issues and the copy's comments are written. An edit the source takes back clears it.
#[tokio::test(flavor = "multi_thread")]
async fn a_rejected_update_leaves_its_copy_as_it_was() {
    let world = World::new().await;
    for title in ["One", "Two"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, None);
    }
    world.run_once().await;
    refuse(&world, 422, "/issues/1", "Uno");
    let retitle = |number: u64, title: &str| {
        world.source.edit_issue("acme", "widgets", number, |issue| {
            issue.title = title.into();
        });
    };
    world.clock.advance(SignedDuration::from_mins(1));
    retitle(1, "Uno");
    retitle(2, "Dos");
    world
        .source
        .comment("acme", "widgets", 1, "ada", "Same here");
    let report = next(&world).await;
    assert_eq!(
        (
            report.rejected,
            report.issues_updated,
            report.stubs_created,
            report.comments_created,
            report.failures
        ),
        (1, 1, 0, 1, 0),
        "{report:?}"
    );
    assert_eq!(
        numbered(&world),
        [(1, "One".to_string()), (2, "Dos".to_string())]
    );
    let rejected = &entries(&world)[0];
    assert!(rejected.copy.as_ref().unwrap().key.is_some());

    retitle(1, "One");
    let mut seen = world.destination.requests().len();
    next(&world).await;
    let sent = writes(&world, &mut seen);
    assert!(sent.len() <= 1, "{sent:?}");
    let kinds: Vec<Kind> = entries(&world).iter().map(|entry| entry.kind).collect();
    assert_eq!(kinds, [Kind::Rejected, Kind::Cleared]);
}

/// ENG-A4 (part), ENG-14: an issue that breaks a forge which takes the others is tried three
/// times, then rejected with `unavailable`, and the rest of its batch is written. It is
/// tried again once a day, and logs nothing while it keeps failing.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_unavailable_three_times_is_rejected_and_retried_daily() {
    let world = World::new().await;
    for title in ["One", "Two", "Three"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, None);
    }
    world.break_creates("/issues", "Two");
    for attempt in 1..=2 {
        let report = next(&world).await;
        assert_eq!(
            (report.rejected, report.failures),
            (0, 1),
            "attempt {attempt}: {report:?}"
        );
        assert_eq!(numbered(&world).len(), 1, "Three waits for Two");
    }
    let report = next(&world).await;
    assert_eq!(
        (report.rejected, report.issues_created, report.failures),
        (1, 1, 0),
        "{report:?}"
    );
    assert_eq!(
        numbered(&world),
        expected(["One", "Not available on this replica", "Three"])
    );
    assert_eq!(entries(&world)[0].after.as_deref(), Some("unavailable"));

    let mut seen = world.destination.requests().len();
    next(&world).await;
    assert_eq!(writes(&world, &mut seen), Vec::<String>::new());

    // The stub is what a retry writes over: a day later it still breaks the forge.
    world.destination.refuse_writes(503, |_, path, body| {
        path.ends_with("/issues/2") && body.contains("Two")
    });
    world.clock.advance(SignedDuration::from_hours(24));
    let mut seen = world.destination.requests().len();
    let report = world.run_once().await;
    assert_eq!((report.rejected, report.failures), (0, 0), "{report:?}");
    assert_eq!(writes(&world, &mut seen).len(), 1, "tried once");
    assert_eq!(entries(&world).len(), 1);

    world.destination.accept_writes();
    let report = next(&world).await;
    assert_eq!(report.issues_updated, 0, "not before a day: {report:?}");
    world.clock.advance(SignedDuration::from_hours(24));
    let report = world.run_once().await;
    assert_eq!(report.issues_updated, 1, "{report:?}");
    assert_eq!(numbered(&world), expected(["One", "Two", "Three"]));
}

/// ENG-14: a forge that is down rejects nothing, however long: its failures are its own, not
/// the item's.
#[tokio::test(flavor = "multi_thread")]
async fn a_forge_that_is_down_rejects_nothing() {
    let world = World::new().await;
    world.run_once().await;
    world.clock.advance(SignedDuration::from_mins(1));
    for title in ["One", "Two"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, None);
    }
    // Every write fails, and what each cycle reads before it answers.
    world
        .destination
        .refuse_writes(503, |_, path, _| path.contains("/issues"));
    next(&world).await;
    world.destination.set_down(true);
    for _ in 0..4 {
        next(&world).await;
    }
    world.destination.set_down(false);
    world.destination.accept_writes();
    let report = next(&world).await;
    assert_eq!(
        (report.issues_created, report.failures),
        (2, 0),
        "{report:?}"
    );
    assert!(entries(&world).is_empty(), "{:#?}", entries(&world));
}

/// ST-A8 (part): neither entry holds anything of what was refused, nor of the refusal.
#[tokio::test(flavor = "multi_thread")]
async fn no_entry_of_a_rejection_holds_a_sentinel() {
    let world = World::new().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "SENTINEL", Some("SENTINEL body"));
    refuse(&world, 422, "/issues", "SENTINEL");
    world.run_once().await;
    world.destination.accept_writes();
    world.source.edit_issue("acme", "widgets", 1, |issue| {
        issue.body = Some("SENTINEL again".into());
    });
    next(&world).await;
    let logged = entries(&world);
    assert_eq!(logged.len(), 2, "{logged:#?}");
    assert!(!format!("{logged:?}").contains("SENTINEL"), "{logged:#?}");
}

/// ENG-77, GIT-28: a new replica whose settings the destination refuses gets nothing of its
/// source, and they aren't sent again until something changes. The rejection is the
/// repository's own.
#[tokio::test(flavor = "multi_thread")]
async fn rejected_settings_leave_a_new_replica_empty() {
    let mut world = World::new().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "One", None);
    refuse(&world, 422, "/replicas/widgets", "website");
    let report = world.run_once().await;
    assert_eq!((report.rejected, report.failures), (1, 0), "{report:?}");
    let [rejected] = &entries(&world)[..] else {
        panic!("{:#?}", entries(&world));
    };
    assert_eq!(rejected.origin, Some(world.origin("widgets")));
    let empty = |world: &World| {
        let refs = support::refs(&world.replica());
        numbered(world).is_empty() && !refs.contains_key("refs/heads/main")
    };
    assert!(empty(&world));

    let mut seen = world.destination.requests().len();
    let report = next(&world).await;
    assert_eq!((report.rejected, report.failures), (0, 0), "{report:?}");
    assert_eq!(writes(&world, &mut seen), Vec::<String>::new());

    world.destination.accept_writes();
    let main = world.config.syncs.get_mut("main").unwrap();
    main.destinations.get_mut("home").unwrap().archive_orphaned = true;
    let report = next(&world).await;
    assert_eq!(
        (report.issues_created, report.failures),
        (1, 0),
        "{report:?}"
    );
    assert!(!empty(&world));
    assert_eq!(entries(&world)[1].kind, Kind::Cleared);
}

/// ENG-79: an unarchive the destination refuses fails its batch once, as a missing role: no
/// item of it is rejected, and nothing is tried again before a probe or `strait retry` finds
/// the role back.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_unarchive_rejects_no_item_of_its_batch() {
    let world = World::new().await;
    let archived = |archived: bool| {
        world
            .source
            .update_repository("acme", "widgets", |widgets| widgets.archived = archived);
    };
    archived(true);
    world.run_once().await;
    world.clock.advance(SignedDuration::from_mins(1));
    for title in ["One", "Two"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, None);
    }
    refuse(&world, 403, "/replicas/widgets", "\"archived\":false");
    let report = next(&world).await;
    assert_eq!(
        (report.rejected, report.failures, report.issues_created),
        (0, 1, 0),
        "{report:?}"
    );
    assert!(entries(&world).is_empty(), "{:#?}", entries(&world));
    let lowered: Vec<_> = world
        .log()
        .into_iter()
        .map(|logged| logged.entry)
        .filter(|entry| entry.kind == Kind::Capability)
        .collect();
    assert_eq!(lowered.len(), 1, "{lowered:#?}");
    assert_eq!(lowered[0].field.as_deref(), Some("repository.archived"));

    let mut seen = world.destination.requests().len();
    let report = next(&world).await;
    assert_eq!((report.failures, report.disconnected), (0, 0), "{report:?}");
    assert_eq!(writes(&world, &mut seen), Vec::<String>::new());

    world.destination.accept_writes();
    world.retry(Some("acme/widgets"), None).await.unwrap();
    let report = next(&world).await;
    assert_eq!(
        (report.issues_created, report.failures),
        (2, 0),
        "{report:?}"
    );
    assert!(
        world
            .destination
            .get("replicas", "widgets")
            .unwrap()
            .archived
    );
}

/// ENG-A18 (part), ADR 0015: `strait retry` clears the rejections in its scope, one object,
/// one repository or everything, and the next cycle writes those copies alone.
#[tokio::test(flavor = "multi_thread")]
async fn strait_retry_clears_the_rejections_in_its_scope() {
    let world = World::new().await;
    world.source.repository("acme", "gadgets");
    let label = |repository: &str, name: &str| {
        let id = world
            .source
            .create_label("acme", repository, name, "#c5def5");
        format!("alpha:label:{id}")
    };
    let first = label("widgets", "refused/1");
    label("widgets", "refused/2");
    label("gadgets", "refused/3");
    refuse(&world, 422, "/labels", "refused/");
    assert_eq!(world.run_once().await.rejected, 3);
    world.destination.accept_writes();
    assert_eq!(next(&world).await.labels_created, 0);

    let object = |object| Within {
        object: Some(object),
        ..Within::default()
    };
    let cleared = world.retry_within(object(&first)).await.unwrap().cleared;
    let [only] = &cleared[..] else {
        panic!("{cleared:#?}");
    };
    assert_eq!(
        (
            only.object().as_str(),
            only.sync.as_str(),
            only.destination.as_str(),
            only.outcome.as_str()
        ),
        (first.as_str(), "main", "home", "validation")
    );
    assert_eq!(next(&world).await.labels_created, 1);

    let gadgets = Within {
        repository: Some("acme/gadgets"),
        ..Within::default()
    };
    assert_eq!(world.retry_within(gadgets).await.unwrap().cleared.len(), 1);
    assert_eq!(next(&world).await.labels_created, 1);

    let rest = world.retry_within(Within::default()).await.unwrap();
    assert_eq!(rest.cleared.len(), 1);
    assert_eq!(next(&world).await.labels_created, 1);
    let kinds: Vec<Kind> = entries(&world).iter().map(|entry| entry.kind).collect();
    assert_eq!(kinds, [[Kind::Rejected; 3], [Kind::Cleared; 3]].concat());

    // Nothing is left, and an address of no such form is refused.
    let nothing = world.retry_within(object(&first)).await.unwrap();
    assert!(nothing.cleared.is_empty());
    let refused = world.retry_within(object("label 3")).await.unwrap_err();
    assert!(
        matches!(refused, strait_engine::Error::Usage(_)),
        "{refused}"
    );
}

/// Two issues edited and two opened on the source, a minute after the last cycle.
fn change_four_issues(world: &World) {
    world.clock.advance(SignedDuration::from_mins(1));
    for (number, title) in [(1, "Uno"), (2, "Dos")] {
        world.source.edit_issue("acme", "widgets", number, |issue| {
            issue.title = title.into();
        });
    }
    for title in ["Tres", "Cuatro"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, None);
    }
}

/// A world whose replica holds the issues One and Two.
async fn with_two_issues() -> World {
    let world = World::new().await;
    for title in ["One", "Two"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, None);
    }
    world.run_once().await;
    world
}

fn titles(world: &World) -> Vec<String> {
    numbered(world)
        .into_iter()
        .map(|(_, title)| title)
        .collect()
}

/// ENG-77: a replica someone archived refuses every write, which is the replica's refusal
/// and none of its copies': the batch fails once, and nothing is rejected. The next cycle
/// unarchives the replica, as its source isn't archived, and writes what waited.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_archived_by_hand_rejects_no_copy() {
    let world = with_two_issues().await;
    world
        .destination
        .update_repository("replicas", "widgets", |widgets| widgets.archived = true);
    change_four_issues(&world);
    let report = next(&world).await;
    assert_eq!((report.rejected, report.failures), (0, 1), "{report:?}");
    assert!(entries(&world).is_empty(), "{:#?}", entries(&world));

    let report = next(&world).await;
    assert_eq!((report.unarchived, report.failures), (1, 0), "{report:?}");
    assert_eq!(titles(&world), ["Uno", "Dos", "Tres", "Cuatro"]);
}

/// ENG-77: so is an account that lost Write on the replica since the last probe, here as the
/// cycle's first issue is written: once it has it back, everything is written, with no
/// `strait retry`.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_role_lost_rejects_no_copy() {
    let world = with_two_issues().await;
    let destination = world.destination.clone();
    world.destination.on_api_request(move |method, path| {
        if method != Method::GET && path.contains("/issues") {
            destination.set_permissions("replicas", "widgets", false, true);
        }
    });
    change_four_issues(&world);
    let report = next(&world).await;
    assert_eq!((report.rejected, report.failures), (0, 1), "{report:?}");
    assert_eq!(titles(&world), ["One", "Two"]);
    world.destination.on_api_request(|_, _| {});
    world
        .destination
        .set_permissions("replicas", "widgets", true, true);
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(titles(&world), ["Uno", "Dos", "Tres", "Cuatro"]);
    assert!(entries(&world).is_empty(), "{:#?}", entries(&world));
}

/// ENG-77: with the role there, a `refused` is the object's own.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_write_with_the_role_present_rejects_its_copy() {
    let world = with_two_issues().await;
    refuse(&world, 403, "/issues/1", "Uno");
    change_four_issues(&world);
    let report = next(&world).await;
    assert_eq!((report.rejected, report.failures), (1, 0), "{report:?}");
    assert_eq!(titles(&world), ["One", "Dos", "Tres", "Cuatro"]);
    assert_eq!(entries(&world)[0].after.as_deref(), Some("refused"));
}

/// ENG-81, FJ-A4 (part): a stub created but not yet locked is still owed its lock, whether
/// or not the issue is tried again.
#[tokio::test(flavor = "multi_thread")]
async fn a_stub_that_couldnt_be_locked_is_finished_next_cycle() {
    let world = refusing_two().await;
    world
        .destination
        .refuse_writes(503, |_, path, _| path.ends_with("/issues/2/lock"));
    let locked = |world: &World| {
        let issues = world.destination.issues("replicas", "widgets");
        issues[1].locked
    };
    let report = world.run_once().await;
    assert_eq!(
        (report.stubs_created, report.failures),
        (1, 1),
        "{report:?}"
    );
    assert!(!locked(&world));

    world.destination.accept_writes();
    let report = next(&world).await;
    assert_eq!(
        (report.stubs_created, report.rejected, report.failures),
        (0, 0, 0),
        "{report:?}"
    );
    assert!(locked(&world));
    assert_eq!(
        numbered(&world),
        expected(["One", "Not available on this replica", "Three"])
    );
    let mut seen = world.destination.requests().len();
    next(&world).await;
    assert_eq!(writes(&world, &mut seen), Vec::<String>::new());
}

/// ENG-79: an archive the destination refuses is a missing role too: it isn't sent again,
/// and what the source still changes is written meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_archive_leaves_the_replica_written_to() {
    let world = with_two_issues().await;
    refuse(&world, 403, "/replicas/widgets", "\"archived\":true");
    world
        .source
        .update_repository("acme", "widgets", |widgets| widgets.archived = true);
    let report = next(&world).await;
    assert_eq!((report.archived, report.failures), (0, 1), "{report:?}");

    world.clock.advance(SignedDuration::from_mins(1));
    world
        .source
        .edit_issue("acme", "widgets", 1, |issue| issue.title = "Uno".into());
    let mut seen = world.destination.requests().len();
    let report = next(&world).await;
    assert_eq!(
        (report.issues_updated, report.failures),
        (1, 0),
        "{report:?}"
    );
    let archives = writes(&world, &mut seen)
        .into_iter()
        .filter(|write| write.ends_with("/replicas/widgets"))
        .count();
    assert_eq!(archives, 0);

    world.destination.accept_writes();
    world.retry(Some("acme/widgets"), None).await.unwrap();
    assert_eq!(next(&world).await.archived, 1);
}

/// ENG-79: an unarchive that fails counts once, whatever waited for it, a ref push included.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_unarchive_before_a_push_counts_once() {
    for (status, again) in [(503, 1), (403, 0)] {
        let world = World::new().await;
        world
            .source
            .update_repository("acme", "widgets", |widgets| widgets.archived = true);
        world.run_once().await;
        let tip = world.commit_on_source("more");
        refuse(&world, status, "/replicas/widgets", "\"archived\":false");
        let report = next(&world).await;
        assert_eq!(report.failures, 1, "{status}: {report:?}");
        let report = next(&world).await;
        assert_eq!(report.failures, again, "{status}: {report:?}");

        world.destination.accept_writes();
        world.retry(None, None).await.unwrap();
        let report = next(&world).await;
        assert_eq!(report.failures, 0, "{status}: {report:?}");
        assert_eq!(support::refs(&world.replica())["refs/heads/main"], tip);
    }
}

/// ENG-14: three `unavailable`s in a row, and no other answer between them.
#[tokio::test(flavor = "multi_thread")]
async fn another_answer_between_unavailables_starts_the_count_again() {
    let world = World::new().await;
    world
        .source
        .create_label("acme", "widgets", "area/ui", "#c5def5");
    let attempts = [
        (503, 0),
        (503, 0),
        (404, 0),
        (503, 0),
        (503, 0),
        (429, 0),
        (503, 0),
        (503, 0),
        (503, 1),
    ];
    for (status, rejected) in attempts {
        world.destination.accept_writes();
        refuse(&world, status, "/labels", "area/ui");
        let report = next(&world).await;
        assert_eq!(report.rejected, rejected, "{status}: {report:?}");
    }
}

/// ENG-77: a replica's own fields are its repository's copy: refused, they are set aside, and
/// hold back neither its provisioning nor its issues. A change retries them.
#[tokio::test(flavor = "multi_thread")]
async fn refused_repository_fields_are_set_aside() {
    let world = World::new().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "One", None);
    let describe = |text: &str| {
        world
            .source
            .update_repository("acme", "widgets", |widgets| {
                widgets.description = Some(text.into());
            });
    };
    describe("Widgets");
    refuse(&world, 403, "/replicas/widgets", "description");
    let report = world.run_once().await;
    assert_eq!(
        (report.rejected, report.issues_created, report.failures),
        (1, 1, 0),
        "{report:?}"
    );
    let mut seen = world.destination.requests().len();
    let report = next(&world).await;
    assert_eq!((report.rejected, report.failures), (0, 0), "{report:?}");
    assert_eq!(writes(&world, &mut seen), Vec::<String>::new());

    world.destination.accept_writes();
    describe("All the widgets");
    next(&world).await;
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert_eq!(replica.description.as_deref(), Some("All the widgets"));
    let kinds: Vec<Kind> = entries(&world).iter().map(|entry| entry.kind).collect();
    assert_eq!(kinds, [Kind::Rejected, Kind::Cleared]);
}

/// ENG-77, ENG-66: a rename the destination refuses keeps the replica's path, degraded, and
/// everything else is written.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_rename_keeps_the_path_and_the_rest_goes_on() {
    let world = World::new().await;
    world.run_once().await;
    let tip = world.commit_on_source("more");
    world.source.rename("acme", "widgets", "gadgets");
    refuse(&world, 403, "/replicas/widgets", "gadgets");
    let report = next(&world).await;
    assert_eq!((report.renamed, report.failures), (0, 0), "{report:?}");
    assert_eq!(support::refs(&world.replica())["refs/heads/main"], tip);
}

/// ENG-77, FJ-6: an account that lost Admin on the replica since the last probe is found by
/// the refusal of a write that takes it: that write waits for the role, and is rejected
/// neither then nor once the role is back.
#[tokio::test(flavor = "multi_thread")]
async fn an_admin_role_lost_leaves_the_repository_fields_waiting() {
    let world = with_two_issues().await;
    let destination = world.destination.clone();
    world.destination.on_api_request(move |method, _| {
        if method != Method::GET {
            destination.set_permissions("replicas", "widgets", true, false);
        }
    });
    world
        .source
        .update_repository("acme", "widgets", |widgets| {
            widgets.description = Some("Widgets".into());
        });
    let report = next(&world).await;
    assert_eq!((report.rejected, report.failures), (0, 1), "{report:?}");
    let report = next(&world).await;
    assert_eq!((report.rejected, report.failures), (0, 0), "{report:?}");

    world.destination.on_api_request(|_, _| {});
    world
        .destination
        .set_permissions("replicas", "widgets", true, true);
    world.clock.advance(SignedDuration::from_hours(24));
    let report = world.run_once().await;
    assert_eq!((report.rejected, report.failures), (0, 0), "{report:?}");
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert_eq!(replica.description.as_deref(), Some("Widgets"));
    assert!(entries(&world).is_empty(), "{:#?}", entries(&world));
}

/// GIT-28, FJ-15: a new replica gets nothing while the protections it is to have now are
/// refused, whatever an earlier cycle set, and a retry sends them again before the rejection
/// is cleared.
#[tokio::test(flavor = "multi_thread")]
async fn refused_protections_hold_back_a_replica_an_earlier_cycle_signposted() {
    let mut world =
        World::with("protections = { signposting = false, features_off = false }").await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "One", None);
    world
        .source
        .update_repository("acme", "widgets", |widgets| {
            widgets.description = Some("Widgets".into());
        });
    // No protection to set, so none is missing: only the description is left.
    refuse(
        &world,
        503,
        "/replicas/widgets",
        "\"description\":\"Widgets\"",
    );
    world.run_once().await;

    let main = world.config.syncs.get_mut("main").unwrap();
    main.destinations.get_mut("home").unwrap().protections = Default::default();
    world.destination.accept_writes();
    refuse(&world, 422, "/replicas/widgets", "website");
    for rejected in [1, 0] {
        let report = next(&world).await;
        assert_eq!(
            (report.rejected, report.issues_created, report.failures),
            (rejected, 0, 0),
            "{report:?}"
        );
    }

    world.destination.accept_writes();
    world.retry(None, None).await.unwrap();
    let report = next(&world).await;
    assert_eq!(
        (report.issues_created, report.failures),
        (1, 0),
        "{report:?}"
    );
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert!(
        replica.features_off && replica.website.is_some(),
        "{replica:?}"
    );
}

/// ENG-14: a new replica's description that breaks its forge is rejected after three
/// attempts, though its settings land each time, and the replica gets its issues.
#[tokio::test(flavor = "multi_thread")]
async fn repository_fields_unavailable_three_times_are_rejected() {
    let world = World::new().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "One", None);
    world
        .source
        .update_repository("acme", "widgets", |widgets| {
            widgets.description = Some("Widgets".into());
        });
    refuse(
        &world,
        503,
        "/replicas/widgets",
        "\"description\":\"Widgets\"",
    );
    for (rejected, issues, failures) in [(0, 0, 1), (0, 0, 1), (1, 1, 0)] {
        let report = next(&world).await;
        assert_eq!(
            (report.rejected, report.issues_created, report.failures),
            (rejected, issues, failures),
            "{report:?}"
        );
    }
    assert_eq!(entries(&world)[0].after.as_deref(), Some("unavailable"));
}

/// ENG-25, ENG-79: an archive Strait lifted for a batch stays owed when the destination
/// refuses it, even once the source is gone: it is restored when the role is back.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_rearchive_is_restored_after_the_source_is_gone() {
    let world = World::new().await;
    world
        .source
        .update_repository("acme", "widgets", |widgets| widgets.archived = true);
    world.run_once().await;
    world.commit_on_source("more");
    refuse(&world, 403, "/replicas/widgets", "\"archived\":true");
    let report = next(&world).await;
    assert_eq!((report.refs_pushed, report.failures), (1, 1), "{report:?}");
    let archived = |world: &World| {
        let replica = world.destination.get("replicas", "widgets").unwrap();
        replica.archived
    };
    assert!(!archived(&world));

    // Refused, it isn't sent again, and holds no write back.
    world.commit_on_source("again");
    let mut seen = world.destination.requests().len();
    let report = next(&world).await;
    assert_eq!((report.refs_pushed, report.failures), (1, 0), "{report:?}");
    assert_eq!(writes(&world, &mut seen), Vec::<String>::new());

    world.source.delete("acme", "widgets");
    world.destination.accept_writes();
    world.retry(None, None).await.unwrap();
    next(&world).await;
    assert!(archived(&world));
}

/// ENG-77: so is a replica archived once a refusal of the same batch was its issue's own.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_archived_after_a_first_refusal_rejects_no_other_copy() {
    let world = with_two_issues().await;
    refuse(&world, 403, "/issues/1", "Uno");
    let destination = world.destination.clone();
    world.destination.on_api_request(move |method, path| {
        if method != Method::GET && path.ends_with("/issues/2") {
            destination.update_repository("replicas", "widgets", |widgets| {
                widgets.archived = true;
            });
        }
    });
    change_four_issues(&world);
    let report = next(&world).await;
    assert_eq!((report.rejected, report.failures), (1, 1), "{report:?}");

    world.destination.on_api_request(|_, _| {});
    let report = next(&world).await;
    assert_eq!((report.unarchived, report.failures), (1, 0), "{report:?}");
    assert_eq!(titles(&world), ["One", "Dos", "Tres", "Cuatro"]);
}

/// ST-26: a copy deleted on the destination, which then refuses to take it again, has no key
/// left to name in its `rejected` entry.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_recreation_names_no_copy() {
    let world = with_two_issues().await;
    world.destination.delete_issue("replicas", "widgets", 2);
    world.clock.advance(SignedDuration::from_mins(1));
    world
        .source
        .edit_issue("acme", "widgets", 2, |issue| issue.title = "Dos".into());
    refuse(&world, 422, "/issues", "Dos");
    let report = next(&world).await;
    assert_eq!(report.rejected, 1, "{report:?}");
    assert_eq!(entries(&world)[0].copy.as_ref().unwrap().key, None);
}

/// CLI-23: `strait retry` takes back the name it prints, whatever the instance's id holds.
#[tokio::test(flavor = "multi_thread")]
async fn a_printed_object_name_names_that_object() {
    let mut world = World::new().await;
    let alpha = world.config.instances.remove("alpha").unwrap();
    let instance = "alpha:issue:west";
    world.config.instances.insert(instance.into(), alpha);
    world.config.credentials.get_mut("ada").unwrap().instance = instance.into();
    world
        .source
        .open_issue("acme", "widgets", "ada", "One", None);
    refuse(&world, 422, "/issues", "One");
    assert_eq!(world.run_once().await.rejected, 1);

    let key = entries(&world)[0].origin.clone().unwrap().key;
    let name = format!("alpha:issue:west:issue:{key}");
    let within = Within {
        object: Some(&name),
        ..Within::default()
    };
    let retried = world.retry_within(within).await.unwrap();
    let cleared: Vec<String> = retried.cleared.iter().map(|one| one.object()).collect();
    assert_eq!(cleared, [name]);
}
