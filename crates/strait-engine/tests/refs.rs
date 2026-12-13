// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Git refs on a replica: the intended value recorded before each push, a crash on either
//! side of a push, drift a failed lease finds, and the overwritten tips it keeps (ticket
//! #11). Crashes are a push the fake forge refuses before it lands, or takes and then
//! answers with a `500`, so that the engine never records it.

#[allow(dead_code)]
mod support;

use std::collections::BTreeMap;

use strait_engine::sync_log::Kind;
use strait_fake_forge::PushFault;
use support::{World, refs};

/// The replica's kept tips: `refs/strait/overwritten/…` and `refs/strait/rewritten/…`.
fn kept(world: &World) -> BTreeMap<String, String> {
    refs(&world.replica())
        .into_iter()
        .filter(|(name, _)| {
            name.starts_with("refs/strait/overwritten/")
                || name.starts_with("refs/strait/rewritten/")
        })
        .collect()
}

/// The replica's branches and tags.
fn replicated(world: &World) -> BTreeMap<String, String> {
    refs(&world.replica())
        .into_iter()
        .filter(|(name, _)| !name.starts_with("refs/strait/"))
        .collect()
}

fn source(world: &World) -> BTreeMap<String, String> {
    refs(&world.source.path("acme", "widgets"))
}

/// A push that landed but that the engine never recorded, a crash between the two, is
/// Strait's own write on the next run: recorded, with no drift and no log entry (GIT-12,
/// ST-A5, GIT-A5). For a deletion, the ref is found absent.
#[tokio::test(flavor = "multi_thread")]
async fn a_crash_between_a_push_and_its_recording_leaves_no_drift() {
    let world = World::new().await;
    world.run_once().await;

    world.commit_on_source("two");
    world.push(&format!(
        "git push -q {widgets} :feature",
        widgets = world.source.path("acme", "widgets").display()
    ));
    world
        .destination
        .fail_pushes("replicas", "widgets", [PushFault::After]);
    let report = world.run_once().await;
    assert_eq!(report.failures, 1);
    assert_eq!(replicated(&world), source(&world), "the push landed");

    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(report.corrections, 0);
    assert!(world.log().is_empty(), "{:#?}", world.log());
    assert!(kept(&world).is_empty());

    // The leases name what landed: the next change pushes with no drift.
    world.commit_on_source("three");
    let report = world.run_once().await;
    assert_eq!((report.refs_pushed, report.failures), (1, 0));
    assert_eq!(replicated(&world), source(&world));
    assert!(world.log().is_empty());
}

/// A crash before a push lands leaves the ref as it was: the next run pushes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_crash_before_a_push_lands_pushes_again() {
    let world = World::new().await;
    world.run_once().await;
    let before = replicated(&world);

    world.commit_on_source("two");
    world
        .destination
        .fail_pushes("replicas", "widgets", [PushFault::Before]);
    assert_eq!(world.run_once().await.failures, 1);
    assert_eq!(replicated(&world), before);

    let report = world.run_once().await;
    assert_eq!((report.refs_pushed, report.failures), (1, 0));
    assert_eq!(replicated(&world), source(&world));
    assert!(world.log().is_empty());
}

/// A branch someone else moved on the replica is drift: its tip is kept once under
/// `refs/strait/overwritten/`, the branch is restored to the source's tip, and the
/// correction is logged (GIT-13, GIT-A5).
#[tokio::test(flavor = "multi_thread")]
async fn drift_on_a_branch_is_backed_up_restored_and_logged() {
    let world = World::new().await;
    world.run_once().await;

    let drifted = world.drift("main", "native");
    let tip = world.commit_on_source("two");
    let report = world.run_once().await;
    assert_eq!((report.corrections, report.failures), (1, 0), "{report:?}");
    assert_eq!(replicated(&world), source(&world));

    let kept = kept(&world);
    assert_eq!(kept.len(), 1, "{kept:?}");
    let (name, value) = kept.iter().next().unwrap();
    assert!(
        name.starts_with("refs/strait/overwritten/heads/main/"),
        "{name}"
    );
    assert_eq!(*value, drifted);

    let log = world.log();
    assert_eq!(log.len(), 1, "{log:#?}");
    let entry = &log[0].entry;
    assert_eq!(entry.kind, Kind::Correction);
    assert_eq!(entry.origin, Some(world.origin("widgets")));
    assert_eq!(entry.r#ref.as_deref(), Some("refs/heads/main"));
    assert_eq!(entry.before.as_deref(), Some(drifted.as_str()));
    assert_eq!(entry.after.as_deref(), Some(tip.as_str()));
    assert!(!entry.after_crash);
    assert_eq!(entry.at, world.now());

    // Nothing more to correct on the next run.
    let report = world.run_once().await;
    assert_eq!((report.corrections, report.failures), (0, 0));
    assert_eq!(world.log().len(), 1);
}

/// A crash between the backup and the force-update doesn't make a second backup, and the
/// correction the next run logs is marked "after a crash" (GIT-A5, ENG-A19).
#[tokio::test(flavor = "multi_thread")]
async fn a_crash_between_the_backup_and_the_restore_backs_up_once() {
    let world = World::new().await;
    world.run_once().await;

    let drifted = world.drift("main", "native");
    world.commit_on_source("two");
    // The lease fails before any push is sent; then the backup lands and the restore
    // doesn't.
    world
        .destination
        .fail_pushes("replicas", "widgets", [PushFault::Pass, PushFault::Before]);
    assert_eq!(world.run_once().await.failures, 1);
    assert_eq!(replicated(&world)["refs/heads/main"], drifted);

    let report = world.run_once().await;
    assert_eq!((report.corrections, report.failures), (1, 0), "{report:?}");
    assert_eq!(replicated(&world), source(&world));
    assert_eq!(kept(&world).values().collect::<Vec<_>>(), [&drifted]);

    // Each attempt logged its entry before writing; the second is after a crash.
    let log = world.log();
    let crashes: Vec<bool> = log.iter().map(|logged| logged.entry.after_crash).collect();
    assert_eq!(crashes, [false, true], "{log:#?}");
}

/// A crash after the restore landed is Strait's own write: the correction it logged before
/// writing stays the only one, and the destination shows no correction without an entry
/// (ST-A8).
#[tokio::test(flavor = "multi_thread")]
async fn a_crash_after_the_restore_logs_nothing_more() {
    let world = World::new().await;
    world.run_once().await;

    world.drift("main", "native");
    world.commit_on_source("two");
    world
        .destination
        .fail_pushes("replicas", "widgets", [PushFault::Pass, PushFault::After]);
    assert_eq!(world.run_once().await.failures, 1);
    assert_eq!(replicated(&world), source(&world), "the restore landed");
    assert_eq!(world.log().len(), 1);

    let report = world.run_once().await;
    assert_eq!((report.corrections, report.failures), (0, 0), "{report:?}");
    assert_eq!(world.log().len(), 1);
    assert_eq!(kept(&world).len(), 1);
}

/// A branch someone deleted on the replica is drift with no tip to keep: it is pushed
/// again, and the correction logged.
#[tokio::test(flavor = "multi_thread")]
async fn a_branch_deleted_on_the_replica_is_restored() {
    let world = World::new().await;
    world.run_once().await;

    support::sh(&world.replica(), "git update-ref -d refs/heads/main");
    let tip = world.commit_on_source("two");
    let report = world.run_once().await;
    assert_eq!((report.corrections, report.failures), (1, 0), "{report:?}");
    assert_eq!(replicated(&world), source(&world));
    assert!(kept(&world).is_empty());
    let entry = &world.log()[0].entry;
    assert_eq!(entry.before, None);
    assert_eq!(entry.after.as_deref(), Some(tip.as_str()));
}

/// Losing `log.sqlite` loses the history, never sync (ST-30, ST-A8).
#[tokio::test(flavor = "multi_thread")]
async fn deleting_the_sync_log_leaves_sync_running() {
    let world = World::new().await;
    world.run_once().await;
    world.drift("main", "native");
    world.commit_on_source("two");
    world.run_once().await;
    assert_eq!(world.log().len(), 1);

    for file in ["log.sqlite", "log.sqlite-wal", "log.sqlite-shm"] {
        let _ = std::fs::remove_file(world.dir.join("data").join(file));
    }
    world.drift("main", "again");
    world.commit_on_source("three");
    let report = world.run_once().await;
    assert_eq!((report.corrections, report.failures), (1, 0), "{report:?}");
    assert_eq!(replicated(&world), source(&world));
    assert_eq!(world.log().len(), 1, "a new log, with the new correction");
}
