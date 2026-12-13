// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Issue locks and field masks from a fake-forge source to a fake-forge destination: every
//! copy locked by a second call, never locked again for a reason, and a field the source
//! can't read never written (ticket #21: ENG-26, ENG-68, FJ-22).

#[allow(dead_code)]
mod support;

use jiff::SignedDuration;
use support::World;

const SIGNPOST: &str = "Replica: comment on the source";

/// The lock calls the destination received, as `METHOD path`.
fn lock_calls(world: &World) -> Vec<String> {
    world
        .destination
        .requests()
        .into_iter()
        .filter(|request| request.path.ends_with("/lock"))
        .map(|request| format!("{} {}", request.method, request.path))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn every_created_copy_is_locked_with_the_signposting_reason_and_never_again() {
    let world = World::new().await;
    for title in ["One", "Two"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, Some("text"));
    }
    let report = world.run_once().await;
    assert_eq!((report.issues_created, report.failures), (2, 0));

    // A second call after each create, with the fixed reason (FJ-22).
    assert_eq!(
        lock_calls(&world),
        [
            "PUT /api/repositories/replicas/widgets/issues/1/lock",
            "PUT /api/repositories/replicas/widgets/issues/2/lock",
        ]
    );
    for copy in world.destination.issues("replicas", "widgets") {
        assert!(copy.locked, "{copy:?}");
        assert_eq!(copy.lock_reason.as_deref(), Some(SIGNPOST));
    }

    // An edit at the source updates the copy and locks nothing again; a locked source keeps
    // the copy's reason and shows its own on the fields line.
    world.clock.advance(SignedDuration::from_mins(5));
    world.source.edit_issue("acme", "widgets", 1, |issue| {
        issue.title = "One, edited".into();
        issue.locked = true;
        issue.lock_reason = Some("too heated".into());
    });
    let report = world.run_once().await;
    assert_eq!((report.issues_updated, report.failures), (1, 0));
    assert_eq!(lock_calls(&world).len(), 2);
    let copy = &world.destination.issues("replicas", "widgets")[0];
    assert_eq!(copy.title, "One, edited");
    assert_eq!(copy.lock_reason.as_deref(), Some(SIGNPOST));
    assert!(
        copy.body
            .as_deref()
            .unwrap()
            .contains("Locked as too heated"),
        "{:?}",
        copy.body
    );

    // Nothing changed: nothing written, nothing locked.
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.issues_created, report.issues_updated), (0, 0));
    assert_eq!(lock_calls(&world).len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn with_the_protection_off_a_copy_takes_its_sources_lock_and_keeps_its_first_reason() {
    let world = World::with("protections.lock_issues = false").await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "Open", Some("text"));
    world
        .source
        .open_issue("acme", "widgets", "ada", "Heated", Some("text"));
    world.source.edit_issue("acme", "widgets", 2, |issue| {
        issue.locked = true;
        issue.lock_reason = Some("too heated".into());
    });
    let report = world.run_once().await;
    assert_eq!((report.issues_created, report.failures), (2, 0));
    let copies = world.destination.issues("replicas", "widgets");
    assert!(!copies[0].locked);
    assert!(copies[1].locked);
    // GitHub's reason, as the source gives it (FJ-22).
    assert_eq!(copies[1].lock_reason.as_deref(), Some("too heated"));
    assert_eq!(
        lock_calls(&world),
        ["PUT /api/repositories/replicas/widgets/issues/2/lock"]
    );

    // A changed source reason rewrites the fields line and never relocks (FJ-A4).
    world.clock.advance(SignedDuration::from_mins(5));
    world.source.edit_issue("acme", "widgets", 2, |issue| {
        issue.lock_reason = Some("spam".into());
    });
    let report = world.run_once().await;
    assert_eq!((report.issues_updated, report.failures), (1, 0));
    assert_eq!(lock_calls(&world).len(), 1);
    let copy = &world.destination.issues("replicas", "widgets")[1];
    assert_eq!(copy.lock_reason.as_deref(), Some("too heated"));
    assert!(
        copy.body.as_deref().unwrap().contains("Locked as spam"),
        "{:?}",
        copy.body
    );

    // The source unlocks: so does the copy.
    world.clock.advance(SignedDuration::from_mins(5));
    world.source.edit_issue("acme", "widgets", 2, |issue| {
        issue.locked = false;
        issue.lock_reason = None;
    });
    world.run_once().await;
    assert!(!world.destination.issues("replicas", "widgets")[1].locked);
    assert_eq!(
        lock_calls(&world)[1],
        "DELETE /api/repositories/replicas/widgets/issues/2/lock"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_field_the_source_cant_read_is_never_written_nor_cleared() {
    let world = World::with("protections.lock_issues = false").await;
    world.source.withhold_issue_field("locked");
    world
        .source
        .open_issue("acme", "widgets", "ada", "One", Some("text"));
    let report = world.run_once().await;
    assert_eq!((report.issues_created, report.failures), (1, 0));
    assert!(lock_calls(&world).is_empty());

    // Someone locks the copy. The source can't say whether its issue is locked, so an
    // update never clears the copy's lock (ENG-A7).
    world
        .destination
        .edit_issue("replicas", "widgets", 1, |copy| {
            copy.locked = true;
            copy.lock_reason = Some("off-topic".into());
        });
    world.clock.advance(SignedDuration::from_mins(5));
    world.source.edit_issue("acme", "widgets", 1, |issue| {
        issue.title = "One, edited".into();
    });
    let report = world.run_once().await;
    assert_eq!((report.issues_updated, report.failures), (1, 0));
    let copy = &world.destination.issues("replicas", "widgets")[0];
    assert_eq!(copy.title, "One, edited");
    assert!(copy.locked);
    assert!(lock_calls(&world).is_empty());
    // The mask the state records leaves the lock out.
    let mask: String = rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row(
            "SELECT field_mask FROM copies WHERE kind = 'issue'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(mask, "title,body,state,labels,milestone");
}
