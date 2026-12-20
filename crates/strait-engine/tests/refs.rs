// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Git refs on a replica: the intended value recorded before each push, a crash on either
//! side of a push, drift a failed lease finds, and the overwritten tips it keeps (ticket
//! #11). Crashes are a push the fake forge refuses before it lands, or takes and then
//! answers with a `500`, so that the engine never records it.

#[allow(dead_code)]
mod support;

use std::collections::BTreeMap;

use jiff::SignedDuration;
use strait_engine::config::KeepTips;
use strait_engine::purge::{Place, Selector};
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

/// The replica's forge refuses pushes to `refs/strait/overwritten/*`, with an `update` hook.
fn refuse_overwritten_tips(world: &World) {
    support::sh(
        &world.replica(),
        "printf '#!/bin/sh\\ncase \"$1\" in refs/strait/overwritten/*) exit 1;; esac\\n' \
             > hooks/update
         chmod +x hooks/update",
    );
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

/// A crash on either side of the backup push keeps one backup: the next run finds it, or
/// pushes it, and marks its correction "after a crash" (ENG-A19).
#[tokio::test(flavor = "multi_thread")]
async fn a_crash_around_the_backup_push_backs_up_once() {
    for fault in [PushFault::Before, PushFault::After] {
        let world = World::new().await;
        world.run_once().await;

        let drifted = world.drift("main", "native");
        world.commit_on_source("two");
        world
            .destination
            .fail_pushes("replicas", "widgets", [fault]);
        assert_eq!(world.run_once().await.failures, 1, "{fault:?}");
        assert_eq!(replicated(&world)["refs/heads/main"], drifted, "{fault:?}");

        let report = world.run_once().await;
        assert_eq!((report.corrections, report.failures), (1, 0), "{fault:?}");
        assert_eq!(replicated(&world), source(&world), "{fault:?}");
        assert_eq!(
            kept(&world).values().collect::<Vec<_>>(),
            [&drifted],
            "{fault:?}"
        );
        let crashes: Vec<bool> = world
            .log()
            .iter()
            .map(|logged| logged.entry.after_crash)
            .collect();
        assert_eq!(crashes, [false, true], "{fault:?}");
    }
}

/// A restore that loses a race with another writer is no crash: its intent is settled,
/// and the next run corrects the ref again with no "after a crash" mark (ST-25).
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_that_loses_a_race_is_not_a_crash() {
    let world = World::new().await;
    world.run_once().await;
    let raced = world.drift("main", "raced");
    let drifted = world.drift("main", "native");
    world.commit_on_source("two");
    // Another writer moves main once the backup lands, before the restore.
    support::sh(
        &world.replica(),
        &format!(
            "printf '#!/bin/sh\\nwhile read old new name; do\\n  case \"$name\" in \\
               refs/strait/overwritten/*) git update-ref refs/heads/main {raced};; esac\\ndone\\n' \\
               > hooks/post-receive
             chmod +x hooks/post-receive"
        ),
    );
    assert_eq!(world.run_once().await.failures, 1);
    assert_eq!(replicated(&world)["refs/heads/main"], raced);
    support::sh(&world.replica(), "rm hooks/post-receive");
    // A kept tip is named by the second it was kept in.
    world.clock.advance(SignedDuration::from_secs(1));

    let report = world.run_once().await;
    assert_eq!((report.corrections, report.failures), (1, 0), "{report:?}");
    assert_eq!(replicated(&world), source(&world));
    let mut backed_up: Vec<String> = kept(&world).into_values().collect();
    backed_up.sort();
    let mut expected = vec![drifted, raced];
    expected.sort();
    assert_eq!(backed_up, expected);
    let crashes: Vec<bool> = world
        .log()
        .iter()
        .map(|logged| logged.entry.after_crash)
        .collect();
    assert_eq!(crashes, [false, false]);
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

/// Overwritten tips are deleted in the daily pass once 90 days old (GIT-16, GIT-18, GIT-A6).
#[tokio::test(flavor = "multi_thread")]
async fn overwritten_tips_expire_after_90_days() {
    let world = World::new().await;
    world.run_once().await;
    world.drift("main", "native");
    world.commit_on_source("two");
    world.run_once().await;
    assert_eq!(kept(&world).len(), 1);

    world.clock.advance(SignedDuration::from_hours(89 * 24));
    world.run_once().await;
    assert_eq!(kept(&world).len(), 1, "kept for 89 days");

    world.clock.advance(SignedDuration::from_hours(2 * 24));
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert!(kept(&world).is_empty(), "gone after 90 days");
    assert_eq!(replicated(&world), source(&world));
}

/// Turning kept tips off keeps no new ones, and deletes none already kept before they
/// would have expired: a configuration change never deletes a backup at once.
#[tokio::test(flavor = "multi_thread")]
async fn turning_kept_tips_off_lets_the_kept_ones_expire() {
    let mut world = World::new().await;
    world.run_once().await;
    world.drift("main", "native");
    world.commit_on_source("two");
    world.run_once().await;
    assert_eq!(kept(&world).len(), 1);

    for destination in world
        .config
        .syncs
        .values_mut()
        .flat_map(|sync| sync.destinations.values_mut())
    {
        destination.keep_overwritten_tips = KeepTips(None);
    }
    world.clock.advance(SignedDuration::from_hours(2 * 24));
    world.run_once().await;
    assert_eq!(kept(&world).len(), 1, "kept until it expires");

    world.clock.advance(SignedDuration::from_hours(89 * 24));
    world.run_once().await;
    assert!(kept(&world).is_empty(), "gone after 90 days");
}

/// With `keep_overwritten_tips = 0`, drift is corrected and logged, and no tip is kept.
#[tokio::test(flavor = "multi_thread")]
async fn no_overwritten_tip_is_kept_with_0() {
    let world = World::with("keep_overwritten_tips = 0").await;
    world.run_once().await;
    world.drift("main", "native");
    world.commit_on_source("two");
    let report = world.run_once().await;
    assert_eq!((report.corrections, report.failures), (1, 0));
    assert_eq!(replicated(&world), source(&world));
    assert!(kept(&world).is_empty());
    assert_eq!(world.log().len(), 1);
}

/// What a force push or a deletion at the source replaced is kept on the replica only when
/// the destination opts in, and expires like an overwritten tip (GIT-17, GIT-A6).
#[tokio::test(flavor = "multi_thread")]
async fn rewritten_tips_are_kept_only_when_opted_in() {
    for opted_in in [false, true] {
        let world = if opted_in {
            World::with("keep_rewritten_tips = true").await
        } else {
            World::new().await
        };
        world.run_once().await;
        let before = source(&world);

        world.push(&format!(
            "git checkout -q main && git commit -q --amend -m rewritten
             git push -q -f {widgets} main :feature",
            widgets = world.source.path("acme", "widgets").display()
        ));
        let report = world.run_once().await;
        assert_eq!(report.failures, 0, "{report:?}");
        assert_eq!(replicated(&world), source(&world));
        let kept = kept(&world);
        if !opted_in {
            assert!(kept.is_empty(), "{kept:?}");
            continue;
        }
        let tips: BTreeMap<&str, &String> = kept
            .iter()
            .map(|(name, value)| {
                let (prefix, _) = name.rsplit_once('/').unwrap();
                (prefix, value)
            })
            .collect();
        assert_eq!(
            tips,
            BTreeMap::from([
                (
                    "refs/strait/rewritten/heads/feature",
                    &before["refs/heads/feature"]
                ),
                (
                    "refs/strait/rewritten/heads/main",
                    &before["refs/heads/main"]
                ),
            ])
        );
        assert!(
            world.log().is_empty(),
            "replicating the source logs nothing"
        );

        world.clock.advance(SignedDuration::from_hours(91 * 24));
        world.run_once().await;
        assert!(self::kept(&world).is_empty());
    }
}

/// A forge that refuses pushes to `refs/strait/*` gets its overwritten tip kept in the cache
/// instead (GIT-13).
#[tokio::test(flavor = "multi_thread")]
async fn an_overwritten_tip_the_forge_refuses_is_kept_in_the_cache() {
    let world = World::new().await;
    world.run_once().await;
    refuse_overwritten_tips(&world);
    let drifted = world.drift("main", "native");
    world.commit_on_source("two");
    let report = world.run_once().await;
    assert_eq!((report.corrections, report.failures), (1, 0), "{report:?}");
    assert_eq!(replicated(&world), source(&world));
    assert!(kept(&world).is_empty());

    let cache = world.cache();
    let in_cache: Vec<String> = refs(&cache)
        .into_iter()
        .filter(|(name, _)| name.contains("/overwritten/"))
        .map(|(_, value)| value)
        .collect();
    assert_eq!(in_cache, std::slice::from_ref(&drifted));

    // Kept once: the same tip found again isn't kept a second time.
    world.work(&format!(
        "git push -q -f {replica} {drifted}:refs/heads/main",
        replica = world.replica().display()
    ));
    world.commit_on_source("three");
    world.clock.advance(SignedDuration::from_mins(10));
    let report = world.run_once().await;
    assert_eq!((report.corrections, report.failures), (1, 0), "{report:?}");
    let kept_in_cache = refs(&cache)
        .into_keys()
        .filter(|name| name.contains("/overwritten/"))
        .count();
    assert_eq!(kept_in_cache, 1);
}

/// Before a push would take a replica past the destination's size limit, the oldest kept
/// tips are pruned first (GIT-18, GIT-A6).
#[tokio::test(flavor = "multi_thread")]
async fn a_push_past_the_size_limit_prunes_the_oldest_kept_tips_first() {
    let world = World::new().await;
    world.run_once().await;

    // Two corrections, each keeping a tip that carries 200 KB nobody else references.
    let mut drifted = Vec::new();
    for name in ["first", "second"] {
        world.work(&format!(
            "git checkout -q --detach main && head -c 200000 /dev/urandom > {name}
             git add {name} && git commit -qm {name}
             git push -q -f {replica} HEAD:refs/heads/main",
            replica = world.replica().display()
        ));
        drifted.push(
            support::sh(&world.dir.join("work"), "git rev-parse HEAD")
                .trim()
                .to_string(),
        );
        world.work("git checkout -q main");
        world.commit_on_source(name);
        world.clock.advance(SignedDuration::from_mins(10));
        assert_eq!(world.run_once().await.corrections, 1);
    }
    assert_eq!(kept(&world).len(), 2);

    // Room for one kept tip, not two.
    world.destination.set_repository_size_limit(Some(300_000));
    world.commit_on_source("three");
    let report = world.run_once().await;
    assert_eq!((report.tips_pruned, report.failures), (1, 0), "{report:?}");
    assert_eq!(
        kept(&world).into_values().collect::<Vec<_>>(),
        [drifted[1].clone()]
    );
    assert_eq!(replicated(&world), source(&world));
}

/// `refs purge --ref` lists the kept tips of that branch on the replica, deletes only
/// those, never `refs/strait/replica`, and logs a `ref purge` entry for each (GIT-19,
/// GIT-A6).
#[tokio::test(flavor = "multi_thread")]
async fn a_purge_by_ref_deletes_that_refs_kept_tips_and_logs_it() {
    let world = World::with("keep_rewritten_tips = true").await;
    world.run_once().await;
    let drifted = world.drift("main", "native");
    world.commit_on_source("two");
    world.push(&format!(
        "git push -q {widgets} :feature",
        widgets = world.source.path("acme", "widgets").display()
    ));
    world.run_once().await;
    let before = kept(&world);
    assert_eq!(
        before.len(),
        2,
        "one overwritten main, one rewritten feature"
    );
    let marker = refs(&world.replica())["refs/strait/replica"].clone();

    let plan = world
        .plan_purge("acme/widgets", &Selector::Ref("main".into()))
        .await
        .unwrap();
    assert_eq!(plan.repository.origin, world.origin("widgets"));
    assert_eq!(plan.targets.len(), 1, "{plan:#?}");
    let target = &plan.targets[0];
    assert_eq!(
        target.place,
        Place::Replica {
            sync: "main".into(),
            destination: "home".into()
        }
    );
    assert!(
        target
            .name
            .starts_with("refs/strait/overwritten/heads/main/")
    );
    assert_eq!(target.value, drifted);
    assert_eq!(kept(&world), before, "a plan deletes nothing");

    let entries = world.log().len();
    let purged = world.purge(&plan).await;
    assert_eq!((purged.deleted, purged.kept.len()), (1, 0));
    let after = kept(&world);
    assert_eq!(after.len(), 1);
    assert!(
        after
            .keys()
            .all(|name| name.contains("/rewritten/heads/feature/"))
    );
    assert_eq!(refs(&world.replica())["refs/strait/replica"], marker);

    let log = world.log();
    assert_eq!(log.len(), entries + 1);
    let entry = &log.last().unwrap().entry;
    assert_eq!(entry.kind, Kind::RefPurge);
    assert_eq!(entry.r#ref.as_deref(), Some(target.name.as_str()));
    assert_eq!(entry.before.as_deref(), Some(drifted.as_str()));
    assert_eq!(entry.origin, Some(world.origin("widgets")));
}

/// `refs purge` on an archived replica unarchives it for the deletion and archives it
/// again (ENG-25).
#[tokio::test(flavor = "multi_thread")]
async fn a_purge_on_an_archived_replica_unarchives_it_and_archives_it_again() {
    let world = World::new().await;
    world.run_once().await;
    world.drift("main", "native");
    world.commit_on_source("two");
    world.run_once().await;
    assert_eq!(kept(&world).len(), 1);
    world
        .source
        .update_repository("acme", "widgets", |widgets| widgets.archived = true);
    world.clock.advance(SignedDuration::from_mins(5));
    world.run_once().await;
    let replica = || world.destination.get("replicas", "widgets").unwrap();
    assert!(replica().archived);

    let plan = world
        .plan_purge("acme/widgets", &Selector::Ref("main".into()))
        .await
        .unwrap();
    let purged = world.purge(&plan).await;
    assert_eq!((purged.deleted, purged.kept.len()), (1, 0));
    assert!(kept(&world).is_empty());
    assert!(replica().archived, "archived again after the purge");
}

/// `refs purge --commit` reaches a tip kept in the cache, never the marker, and takes the
/// repository by `id:<n>` (GIT-19, CLI-23).
#[tokio::test(flavor = "multi_thread")]
async fn a_purge_by_commit_reaches_the_cache() {
    let world = World::new().await;
    world.run_once().await;
    refuse_overwritten_tips(&world);
    let drifted = world.drift("main", "native");
    world.commit_on_source("two");
    world.run_once().await;

    let address = format!("id:{}", world.origin("widgets").key);
    // A tip that reaches the commit is kept with it: the commit's parent finds it too.
    let parent = support::sh(
        &world.dir.join("work"),
        &format!("git rev-parse {drifted}^"),
    );
    let plan = world
        .plan_purge(&address, &Selector::commit(parent.trim()).unwrap())
        .await
        .unwrap();
    assert_eq!(plan.targets.len(), 1, "{plan:#?}");
    assert_eq!(plan.targets[0].value, drifted);

    let plan = world
        .plan_purge(&address, &Selector::commit(&drifted[..10]).unwrap())
        .await
        .unwrap();
    assert_eq!(plan.targets.len(), 1, "{plan:#?}");
    assert_eq!(plan.targets[0].place, Place::Cache);
    let purged = world.purge(&plan).await;
    assert_eq!(purged.deleted, 1);
    assert!(
        !refs(&world.cache())
            .keys()
            .any(|name| name.contains("/overwritten/"))
    );

    // The marker's commit never matches.
    let marker = refs(&world.replica())["refs/strait/replica"].clone();
    let plan = world
        .plan_purge(&address, &Selector::commit(&marker).unwrap())
        .await
        .unwrap();
    assert!(plan.targets.is_empty(), "{plan:#?}");
}

/// A name no repository answers to, or a commit that isn't one, is a usage error.
#[tokio::test(flavor = "multi_thread")]
async fn a_purge_of_an_unknown_repository_is_refused() {
    let world = World::new().await;
    world.run_once().await;
    let error = world
        .plan_purge("acme/nothing", &Selector::Ref("main".into()))
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "no repository is known as acme/nothing");
    assert!(Selector::commit("abc").is_err());
    assert!(Selector::commit("not-a-commit").is_err());
}
