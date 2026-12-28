// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Read before write, drift correction and native objects (ticket #23, ENG-A9), from a
//! fake-forge source to a fake-forge destination: a copy edited on the destination is
//! restored on its next source change and what it held logged; a copy found as Strait
//! renders it now only refreshes its fingerprint; a deleted copy is created again; a replica
//! Strait can't read is `disconnected`, and a deleted one `missing`; a native object is
//! reported and left alone.

#[allow(dead_code)]
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use http::Method;
use jiff::SignedDuration;
use strait_engine::sync_log::Kind;
use strait_fake_forge::{Answer, Recorded};
use support::World;

/// The requests the destination received since `seen`.
fn destination_requests(world: &World, seen: &mut usize) -> Vec<Recorded> {
    let requests = world.destination.requests();
    let new = requests[*seen..].to_vec();
    *seen = requests.len();
    new
}

fn writes(requests: &[Recorded]) -> Vec<String> {
    requests
        .iter()
        .filter(|request| request.method != Method::GET && request.path.starts_with("/api/"))
        .map(|request| format!("{} {}", request.method, request.path))
        .collect()
}

fn entries(world: &World, kind: Kind) -> Vec<strait_engine::sync_log::Entry> {
    world
        .log()
        .into_iter()
        .map(|logged| logged.entry)
        .filter(|entry| entry.kind == kind)
        .collect()
}

/// One issue with one comment on the source, copied to the destination.
async fn copied() -> (World, u64, u64) {
    let world = World::new().await;
    let issue = world.source.open_issue(
        "acme",
        "widgets",
        "ada",
        "Widgets break",
        Some("It breaks."),
    );
    world.clock.advance(SignedDuration::from_mins(1));
    let comment = world
        .source
        .comment("acme", "widgets", issue, "ada", "Same here.");
    world.clock.advance(SignedDuration::from_mins(1));
    let report = world.run_once().await;
    assert_eq!(
        (
            report.issues_created,
            report.comments_created,
            report.failures
        ),
        (1, 1, 0),
        "{report:?}"
    );
    (world, issue, comment)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_edited_on_the_destination_is_restored_on_its_next_source_change_and_logged() {
    let (world, issue, comment) = copied().await;
    let copy_comment = world.destination.comments("replicas", "widgets", 1)[0].id;
    world
        .destination
        .edit_issue("replicas", "widgets", 1, |copy| {
            copy.body = Some("Edited on the replica.".into());
        });
    world
        .destination
        .edit_comment("replicas", "widgets", copy_comment, |copy| {
            copy.body = Some("Also edited.".into());
        });

    // The source didn't change: nothing reads or writes the copies (ENG-A8).
    let mut seen = world.destination.requests().len();
    let report = world.run_once().await;
    assert_eq!(report.corrections, 0, "{report:?}");
    assert!(
        destination_requests(&world, &mut seen)
            .iter()
            .all(|request| !request.path.contains("/issues")
                && !request.path.contains("/comments")),
    );

    world.clock.advance(SignedDuration::from_mins(1));
    world.source.edit_issue("acme", "widgets", issue, |source| {
        source.body = Some("It breaks often.".into());
    });
    world
        .source
        .edit_comment("acme", "widgets", comment, |source| {
            source.body = Some("Same here, often.".into());
        });
    world.clock.advance(SignedDuration::from_mins(1));
    let report = world.run_once().await;
    assert_eq!(
        (
            report.corrections,
            report.issues_updated,
            report.comments_updated,
            report.failures
        ),
        (2, 1, 1, 0),
        "{report:?}"
    );

    let copy = &world.destination.issues("replicas", "widgets")[0];
    assert!(
        copy.body.as_deref().unwrap().ends_with("It breaks often."),
        "{:?}",
        copy.body
    );
    let copy_comment = &world.destination.comments("replicas", "widgets", 1)[0];
    assert!(
        copy_comment
            .body
            .as_deref()
            .unwrap()
            .ends_with("Same here, often."),
        "{:?}",
        copy_comment.body
    );

    // Each correction names its object and copy, and keeps what it overwrote (ENG-31).
    let corrections = entries(&world, Kind::Correction);
    assert_eq!(corrections.len(), 2);
    let issue_entry = &corrections[0];
    assert_eq!(issue_entry.origin.as_ref().unwrap().key, {
        world.source.issues("acme", "widgets")[0].id.to_string()
    });
    assert_eq!(
        issue_entry.copy.as_ref().unwrap().key,
        Some(copy.id.to_string())
    );
    assert!(
        issue_entry
            .content
            .as_deref()
            .unwrap()
            .contains("Edited on the replica."),
        "{:?}",
        issue_entry.content
    );
    assert!(issue_entry.before.is_some() && issue_entry.after.is_some());
    assert_ne!(issue_entry.before, issue_entry.after);
    assert_eq!(
        corrections[1].content.as_deref(),
        Some(r#"{"body":"Also edited."}"#)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_found_as_rendered_refreshes_its_fingerprint_with_no_entry_and_no_write() {
    let (world, issue, _) = copied().await;
    world.clock.advance(SignedDuration::from_mins(1));
    world.source.edit_issue("acme", "widgets", issue, |source| {
        source.title = "Widgets break often".into();
    });
    world.clock.advance(SignedDuration::from_mins(1));

    // The update lands, then the destination goes down before its re-read: the state never
    // learns it was written, as after a crash between the write and the state's commit.
    let patched = Arc::new(AtomicBool::new(false));
    let destination = world.destination.clone();
    let seen_patch = patched.clone();
    world.destination.on_api_request(move |method, path| {
        if *method == Method::PATCH && path.ends_with("/issues/1") {
            seen_patch.store(true, Ordering::SeqCst);
        } else if seen_patch.load(Ordering::SeqCst) && *method == Method::GET {
            destination.set_down(true);
        }
    });
    let report = world.run_once().await;
    assert_eq!(report.issues_updated, 0, "{report:?}");
    assert!(patched.load(Ordering::SeqCst));
    assert_eq!(
        world.destination.issues("replicas", "widgets")[0].title,
        "Widgets break often"
    );
    world.destination.on_api_request(|_, _| {});
    world.destination.set_down(false);
    world.clock.advance(SignedDuration::from_hours(2));

    let mut seen = world.destination.requests().len();
    let report = world.run_once().await;
    assert_eq!(
        (report.corrections, report.issues_updated, report.failures),
        (0, 0, 0),
        "{report:?}"
    );
    let requests = destination_requests(&world, &mut seen);
    // One read, and nothing written.
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.path.ends_with("/issues/1"))
            .count(),
        1
    );
    assert_eq!(writes(&requests), Vec::<String>::new());
    assert!(entries(&world, Kind::Correction).is_empty());

    // The refreshed fingerprint holds: the next pass has nothing queued.
    let report = world.run_once().await;
    assert_eq!(report.issues_updated, 0, "{report:?}");
    assert!(
        destination_requests(&world, &mut seen)
            .iter()
            .all(|request| !request.path.contains("/issues")),
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_deleted_on_the_destination_is_created_again_with_its_comments() {
    let (world, issue, _) = copied().await;
    world.destination.delete_issue("replicas", "widgets", 1);
    world.clock.advance(SignedDuration::from_mins(1));
    world.source.edit_issue("acme", "widgets", issue, |source| {
        source.body = Some("It breaks often.".into());
    });
    world.clock.advance(SignedDuration::from_mins(1));

    let report = world.run_once().await;
    assert_eq!(
        (
            report.corrections,
            report.issues_created,
            report.comments_created,
            report.failures
        ),
        (1, 1, 1, 0),
        "{report:?}"
    );
    // A deleted number is never given again: the copy takes the next one, and the state
    // records it (ENG-32). No native object holds the source's number.
    let copies = world.destination.issues("replicas", "widgets");
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0].number, 2);
    assert!(copies[0].locked);
    assert_eq!(
        world.destination.comments("replicas", "widgets", 2).len(),
        1
    );
    assert_eq!(report.native_found, 0);
    let corrections = entries(&world, Kind::Correction);
    assert_eq!(corrections.len(), 1);
    assert_eq!(corrections[0].content, None);

    // Recorded under its new key: the next source change updates it.
    world.clock.advance(SignedDuration::from_mins(1));
    world.source.edit_issue("acme", "widgets", issue, |source| {
        source.title = "Widgets break often".into();
    });
    world.clock.advance(SignedDuration::from_mins(1));
    let report = world.run_once().await;
    assert_eq!(
        (
            report.issues_updated,
            report.issues_created,
            report.corrections
        ),
        (1, 0, 0),
        "{report:?}"
    );
    assert_eq!(
        world.destination.issues("replicas", "widgets")[0].title,
        "Widgets break often"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_not_found_on_an_unreadable_replica_disconnects_it_until_access_returns() {
    let (world, issue, _) = copied().await;
    world.clock.advance(SignedDuration::from_mins(1));
    world.source.edit_issue("acme", "widgets", issue, |source| {
        source.body = Some("It breaks often.".into());
    });
    world.clock.advance(SignedDuration::from_mins(1));

    // The copy's read answers `404`, as Forgejo does for a repository the token lost, and
    // the access check finds the replica unreadable.
    let destination = world.destination.clone();
    let armed = Arc::new(AtomicBool::new(true));
    world.destination.on_api_request(move |method, path| {
        if *method == Method::GET
            && path.ends_with("/issues/1")
            && armed.swap(false, Ordering::SeqCst)
        {
            destination.answer_api([Answer::NotFound]);
            destination.set_access("replicas", "widgets", false);
        }
    });
    let mut seen = world.destination.requests().len();
    let report = world.run_once().await;
    assert_eq!(
        (
            report.disconnected,
            report.issues_updated,
            report.corrections
        ),
        (1, 0, 0),
        "{report:?}"
    );
    assert_eq!(
        writes(&destination_requests(&world, &mut seen)),
        Vec::<String>::new()
    );
    assert!(entries(&world, Kind::Correction).is_empty());

    // While it is disconnected, a pass checks its access and writes nothing.
    world.clock.advance(SignedDuration::from_mins(1));
    let report = world.run_once().await;
    assert_eq!(report.disconnected, 0, "{report:?}");
    let requests = destination_requests(&world, &mut seen);
    assert_eq!(writes(&requests), Vec::<String>::new());
    let looked_up = |request: &&Recorded| request.path.starts_with("/api/repository-ids/");
    assert_eq!(requests.iter().filter(looked_up).count(), 1, "{requests:?}");
    assert!(
        requests
            .iter()
            .all(|request| !request.path.contains("replicas/widgets")),
        "{requests:?}"
    );

    // Access returns: the replica is written to again.
    world.destination.set_access("replicas", "widgets", true);
    world.clock.advance(SignedDuration::from_mins(1));
    let report = world.run_once().await;
    assert_eq!(
        (report.issues_updated, report.failures),
        (1, 0),
        "{report:?}"
    );
    assert!(
        world.destination.issues("replicas", "widgets")[0]
            .body
            .as_deref()
            .unwrap()
            .ends_with("It breaks often.")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replica_deleted_on_the_destination_is_missing_and_never_created_again() {
    // Strait's account owns the namespace: it can't lose access to a repository there, so
    // one gone was deleted (ENG-32).
    let (world, issue, _) = copied().await;
    world.destination.delete("replicas", "widgets");
    world.clock.advance(SignedDuration::from_mins(1));
    world.source.edit_issue("acme", "widgets", issue, |source| {
        source.body = Some("It breaks often.".into());
    });
    world.clock.advance(SignedDuration::from_mins(1));

    let report = world.run_once().await;
    assert_eq!(
        (report.missing, report.provisioned, report.issues_created),
        (1, 0, 0),
        "{report:?}"
    );

    // Never created again by itself, nor read: a person decides (ENG-32).
    let mut seen = world.destination.requests().len();
    world.clock.advance(SignedDuration::from_hours(25));
    world.commit_on_source("after");
    let report = world.run_once().await;
    assert_eq!(
        (report.missing, report.provisioned, report.refs_pushed),
        (0, 0, 0),
        "{report:?}"
    );
    assert!(world.destination.get("replicas", "widgets").is_none());
    assert!(
        destination_requests(&world, &mut seen)
            .iter()
            .all(|request| !request.path.contains("widgets")),
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replica_gone_from_a_namespace_the_account_doesnt_own_is_disconnected() {
    // A member with Write can lose access to a repository, and the forge answers alike for
    // one deleted and one lost (ENG-32).
    let (world, issue, _) = copied().await;
    let id = world.destination.get("replicas", "widgets").unwrap().id;
    world.destination.set_owner("replicas", "strait-bot", false);
    world.destination.delete("replicas", "widgets");
    world.clock.advance(SignedDuration::from_mins(1));
    world.source.edit_issue("acme", "widgets", issue, |source| {
        source.body = Some("It breaks often.".into());
    });
    world.clock.advance(SignedDuration::from_mins(1));

    let report = world.run_once().await;
    assert_eq!(
        (report.disconnected, report.missing, report.issues_created),
        (1, 0, 0),
        "{report:?}"
    );

    // Checked each pass, never created again; once the account owns the namespace, the
    // replica is known deleted.
    let mut seen = world.destination.requests().len();
    world.clock.advance(SignedDuration::from_hours(25));
    world.commit_on_source("after");
    let report = world.run_once().await;
    assert_eq!(
        (report.disconnected, report.provisioned, report.refs_pushed),
        (0, 0, 0),
        "{report:?}"
    );
    let requests = destination_requests(&world, &mut seen);
    let widgets: Vec<_> = requests
        .iter()
        .filter(|request| {
            request.path.contains("widgets") || request.path.contains("repository-ids")
        })
        .map(|request| format!("{} {}", request.method, request.path))
        .collect();
    assert_eq!(widgets, [format!("GET /api/repository-ids/{id}")]);
    assert!(world.destination.get("replicas", "widgets").is_none());

    world.destination.set_owner("replicas", "strait-bot", true);
    world.clock.advance(SignedDuration::from_mins(1));
    let report = world.run_once().await;
    assert_eq!((report.missing, report.provisioned), (1, 0), "{report:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repository_at_a_deleted_replicas_path_is_never_taken_for_it() {
    let (world, issue, _) = copied().await;
    world.destination.delete("replicas", "widgets");
    // Someone creates a repository of their own at the replica's path.
    let native = world.destination.repository("replicas", "widgets");
    world.clock.advance(SignedDuration::from_mins(1));
    world.source.edit_issue("acme", "widgets", issue, |source| {
        source.body = Some("It breaks often.".into());
    });
    world.clock.advance(SignedDuration::from_mins(1));

    let report = world.run_once().await;
    assert_eq!(
        (report.missing, report.issues_created, report.refs_pushed),
        (1, 0, 0),
        "{report:?}"
    );
    world.clock.advance(SignedDuration::from_hours(25));
    world.commit_on_source("after");
    let report = world.run_once().await;
    assert_eq!(
        (report.provisioned, report.refs_pushed),
        (0, 0),
        "{report:?}"
    );
    // Never written to: no issue, no ref, no settings.
    assert!(world.destination.issues("replicas", "widgets").is_empty());
    assert!(support::refs(&native).is_empty());
    let repository = world.destination.get("replicas", "widgets").unwrap();
    assert!(!repository.features_off && repository.website.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_native_issue_holding_a_source_number_is_reported_and_left_alone() {
    let world = World::new().await;
    world.destination.user("carol", "carol-token");
    let report = world.run_once().await;
    assert_eq!(report.provisioned, 1, "{report:?}");
    // Someone opens an issue on the replica before Strait copies the source's first.
    let native =
        world
            .destination
            .open_issue("replicas", "widgets", "carol", "By hand", Some("Native."));
    assert_eq!(native, 1);

    world.clock.advance(SignedDuration::from_mins(1));
    let first = world
        .source
        .open_issue("acme", "widgets", "ada", "Widgets break", None);
    world.clock.advance(SignedDuration::from_mins(1));
    let report = world.run_once().await;
    assert_eq!(
        (report.issues_created, report.native_found),
        (1, 1),
        "{report:?}"
    );
    let found = entries(&world, Kind::NativeObjectFound);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].field.as_deref(), Some("number"));
    assert_eq!(
        (found[0].before.as_deref(), found[0].after.as_deref()),
        (Some("1"), Some("2"))
    );

    // The next issue's number is held by Strait's own copy: nothing more to report.
    world.clock.advance(SignedDuration::from_mins(1));
    world
        .source
        .open_issue("acme", "widgets", "ada", "Second", None);
    world.source.edit_issue("acme", "widgets", first, |source| {
        source.title = "Widgets break often".into();
    });
    world.clock.advance(SignedDuration::from_mins(1));
    let report = world.run_once().await;
    assert_eq!(
        (
            report.issues_created,
            report.issues_updated,
            report.native_found
        ),
        (1, 1, 0),
        "{report:?}"
    );

    // Never edited, deleted or adopted.
    let copies = world.destination.issues("replicas", "widgets");
    let numbers: Vec<_> = copies.iter().map(|copy| copy.number).collect();
    assert_eq!(numbers, [1, 2, 3]);
    let native = &copies[0];
    assert_eq!(
        (
            native.title.as_str(),
            native.body.as_deref(),
            native.locked,
            native.author.as_ref().unwrap().login.as_str()
        ),
        ("By hand", Some("Native."), false, "carol")
    );
    assert_eq!(copies[1].title, "Widgets break often");
}
