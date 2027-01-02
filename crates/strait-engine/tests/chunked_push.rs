// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A first push bigger than the destination's push limit, cut into chunks of a branch's
//! successive commits (ticket #17: GIT-27; GIT-A9 in part): ahead of the rest when the
//! destination's probe reports its limit, and in a smaller step after a push it refused
//! for its size. A drift correction bigger than the limit is cut the same way (ticket #100:
//! GIT-13, GIT-27), and logged once where not one chunk of it can land (ticket #154: GIT-12,
//! GIT-13).

#[allow(dead_code)]
mod support;

use std::collections::BTreeMap;

use strait_engine::sync_log::Kind;
use strait_fake_forge::PushFault;
use support::{World, refs};

/// Six commits on the source's `main`, each adding 100 KB nobody can compress.
fn six_big_commits(world: &World) {
    world.push(&format!(
        "git checkout -q main
         for n in 1 2 3 4 5 6; do
             head -c 100000 /dev/urandom > big$n && git add big$n && git commit -qm big$n
         done
         git push -q {widgets} main",
        widgets = world.source.path("acme", "widgets").display()
    ));
}

/// The branches and tags of a repository.
fn tracked(repository: &std::path::Path) -> BTreeMap<String, String> {
    refs(repository)
        .into_iter()
        .filter(|(name, _)| name.starts_with("refs/heads/") || name.starts_with("refs/tags/"))
        .collect()
}

/// The pushes the destination received for the replica, refused ones included.
fn pushes(world: &World) -> usize {
    world
        .destination
        .requests()
        .iter()
        .filter(|request| request.path == "/git/replicas/widgets.git/git-receive-pack")
        .count()
}

/// Intents a push left unsettled.
fn unsettled(world: &World) -> i64 {
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM ref_pushes WHERE intending",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

/// GIT-A9 (part), GIT-27: a first push over the push limit the probe reports lands in
/// chunks, each within the limit, and nothing is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_push_over_the_push_limit_lands_in_chunks() {
    let world = World::new().await;
    six_big_commits(&world);
    world.destination.set_push_size_limit(Some(250_000));

    let report = world.run_once().await;
    assert_eq!(
        (report.failures, report.refs_refused, report.refs_pushed),
        (0, 0, 4),
        "{report:?}"
    );
    assert_eq!(tracked(&world.replica()), tracked(&world.cache()));
    // The marker, at least three chunks of `main`, and the rest.
    assert!(pushes(&world) >= 5, "{} pushes", pushes(&world));
    assert_eq!(unsettled(&world), 0);
}

/// GIT-27: a push the destination refuses for its size, with no limit its probe reports,
/// goes again in chunks, smaller after each refusal, until it lands.
#[tokio::test(flavor = "multi_thread")]
async fn a_push_refused_for_its_size_goes_again_in_smaller_chunks() {
    let world = World::new().await;
    six_big_commits(&world);
    world.destination.set_push_size_limit(Some(250_000));
    world.destination.hide_push_size_limit(true);

    let report = world.run_once().await;
    assert_eq!(
        (report.failures, report.refs_refused, report.refs_pushed),
        (0, 0, 4),
        "{report:?}"
    );
    assert_eq!(tracked(&world.replica()), tracked(&world.cache()));
    assert_eq!(unsettled(&world), 0);
}

/// GIT-27: a single commit bigger than the push limit can't be cut: its branch lands up to
/// the commit before it, is reported refused, and is tried again next cycle, while the
/// other refs land.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_bigger_than_the_push_limit_is_refused_on_its_own() {
    let world = World::new().await;
    a_commit_past_the_push_limit(&world, false);

    let report = world.run_once().await;
    assert_eq!(
        (report.failures, report.refs_refused, report.refs_pushed),
        (0, 1, 3),
        "{report:?}"
    );
    let replica = tracked(&world.replica());
    let before_huge = support::sh(&world.cache(), "git rev-parse main~1");
    assert_eq!(replica["refs/heads/main"], before_huge.trim());
    assert_eq!(
        replica["refs/heads/feature"],
        tracked(&world.cache())["refs/heads/feature"]
    );
    assert_eq!(unsettled(&world), 0);

    world.destination.set_push_size_limit(Some(1_000_000));
    world.clock.advance(jiff::SignedDuration::from_mins(10));
    // The state knows the chunk that landed: the push goes on from it, nothing to correct.
    let report = world.run_once().await;
    assert_eq!(
        (report.refs_refused, report.refs_pushed, report.corrections),
        (0, 1, 0),
        "{report:?}"
    );
    assert_eq!(tracked(&world.replica()), tracked(&world.cache()));
}

/// GIT-27, GIT-12: a branch whose chunks stop at a commit too big to push is refused once:
/// the chunks that landed are Strait's own, never corrected as drift nor kept as tips.
#[tokio::test(flavor = "multi_thread")]
async fn chunks_that_landed_before_a_commit_too_big_are_not_drift() {
    let world = World::new().await;
    world.push(&format!(
        "git checkout -q main
         for n in 1 2 3 4 5 6; do
             head -c 10000 /dev/urandom > small$n && git add small$n && git commit -qm small$n
         done
         head -c 400000 /dev/urandom > huge && git add huge && git commit -qm huge
         git push -q {widgets} main",
        widgets = world.source.path("acme", "widgets").display()
    ));
    world.destination.set_push_size_limit(Some(250_000));

    let report = world.run_once().await;
    assert_eq!(
        (report.failures, report.refs_refused, report.corrections),
        (0, 1, 0),
        "{report:?}"
    );
    let replica = refs(&world.replica());
    assert!(
        !replica
            .keys()
            .any(|name| name.starts_with("refs/strait/overwritten/")),
        "{replica:?}"
    );
    let before_huge = support::sh(&world.cache(), "git rev-parse main~1");
    assert_eq!(replica["refs/heads/main"], before_huge.trim());
    assert_eq!(unsettled(&world), 0);
}

/// Rewrites `main` at the source with six big commits on top, past a 250 KB push limit
/// the probe reports or leaves out, and returns the tip the rewrite replaced.
async fn rewrite_main_past_the_push_limit(world: &World, hidden: bool) -> String {
    world.run_once().await;
    let before = tracked(&world.replica())["refs/heads/main"].clone();
    world.push(&format!(
        "git checkout -q main && git commit -q --amend -m rewritten
         for n in 1 2 3 4 5 6; do
             head -c 100000 /dev/urandom > big$n && git add big$n && git commit -qm big$n
         done
         git push -q -f {widgets} main",
        widgets = world.source.path("acme", "widgets").display()
    ));
    world.destination.set_push_size_limit(Some(250_000));
    world.destination.hide_push_size_limit(hidden);
    before
}

/// The replica's rewritten tips of `main` that point at `tip`.
fn kept_rewritten_main(world: &World, tip: &str) -> Vec<String> {
    refs(&world.replica())
        .into_iter()
        .filter(|(name, value)| {
            name.starts_with("refs/strait/rewritten/heads/main/") && value == tip
        })
        .map(|(name, _)| name)
        .collect()
}

/// GIT-17, GIT-27, GIT-32: a source rewrite too big for one push keeps the tip it replaces
/// before its branch moves in chunks, whether the probe reports the limit or the
/// destination refuses the whole push, kept tip included, for its size.
#[tokio::test(flavor = "multi_thread")]
async fn a_rewrite_pushed_in_chunks_keeps_the_tip_it_replaces() {
    for hidden in [false, true] {
        let world = World::with("keep_rewritten_tips = true").await;
        let before = rewrite_main_past_the_push_limit(&world, hidden).await;

        let report = world.run_once().await;
        assert_eq!((report.failures, report.refs_refused), (0, 0), "{report:?}");
        assert_eq!(tracked(&world.replica()), tracked(&world.cache()));
        let kept = kept_rewritten_main(&world, &before);
        assert_eq!(kept.len(), 1, "hidden {hidden}: {kept:?}");
    }
}

/// GIT-17, GIT-27: a branch whose rewritten tip the destination refuses to keep isn't
/// moved in chunks without it: pushed whole, it is refused for its size, and stays.
#[tokio::test(flavor = "multi_thread")]
async fn a_rewrite_whose_tip_isnt_kept_isnt_pushed_in_chunks() {
    for hidden in [false, true] {
        let world = World::with("keep_rewritten_tips = true").await;
        let before = rewrite_main_past_the_push_limit(&world, hidden).await;
        support::sh(
            &world.replica(),
            "printf '#!/bin/sh\\ncase \"$1\" in refs/strait/rewritten/*) exit 1;; esac\\n' \
                 > hooks/update
             chmod +x hooks/update",
        );

        let report = world.run_once().await;
        assert_eq!(report.refs_refused, 1, "hidden {hidden}: {report:?}");
        assert_eq!(
            tracked(&world.replica())["refs/heads/main"],
            before,
            "hidden {hidden}"
        );
        assert!(kept_rewritten_main(&world, &before).is_empty());
    }
}

/// GIT-27: a branch moving forward moves only forward. `main` advances to a merge whose
/// first parent is another line, its old tip the second parent: no chunk short of the
/// merge holds the old tip, so none is pushed, and the merge, too big to push, leaves
/// `main` where it was rather than on the other line.
#[tokio::test(flavor = "multi_thread")]
async fn a_fast_forward_is_never_cut_into_chunks_that_arent() {
    for hidden in [false, true] {
        let world = World::new().await;
        world.run_once().await;
        let before = tracked(&world.replica())["refs/heads/main"].clone();
        world.push(&format!(
            "git checkout -q --orphan side && git rm -rqf .
             for n in 1 2 3; do
                 head -c 100000 /dev/urandom > big$n && git add big$n && git commit -qm big$n
             done
             git merge -q --no-commit --allow-unrelated-histories main
             head -c 400000 /dev/urandom > huge && git add huge && git commit -qm merge
             git push -q {widgets} side:main",
            widgets = world.source.path("acme", "widgets").display()
        ));
        world.destination.set_push_size_limit(Some(250_000));
        world.destination.hide_push_size_limit(hidden);

        let report = world.run_once().await;
        assert_eq!(report.refs_refused, 1, "hidden {hidden}: {report:?}");
        assert_eq!(
            tracked(&world.replica())["refs/heads/main"],
            before,
            "hidden {hidden}"
        );
    }
}

/// A replica whose `main` someone moved, while the source's advanced by six big commits, past
/// a 250 KB push limit the probe reports or leaves out. Returns the drifted tip.
async fn drift_main_past_the_push_limit(world: &World, hidden: bool) -> String {
    world.run_once().await;
    let drifted = world.drift("main", "native");
    six_big_commits(world);
    world.destination.set_push_size_limit(Some(250_000));
    world.destination.hide_push_size_limit(hidden);
    drifted
}

/// What the replica keeps of the tips corrections overwrote on `main`.
fn kept_overwritten_main(world: &World) -> Vec<String> {
    refs(&world.replica())
        .into_iter()
        .filter(|(name, _)| name.starts_with("refs/strait/overwritten/heads/main/"))
        .map(|(_, value)| value)
        .collect()
}

/// GIT-13, GIT-27: a drifted branch whose source tip is too big for one push is corrected in
/// chunks, whether the probe reports the limit or the destination refuses the whole restore:
/// the drifted tip is kept once, one correction is logged, and nothing is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_correction_over_the_push_limit_lands_in_chunks() {
    for hidden in [false, true] {
        let world = World::new().await;
        let drifted = drift_main_past_the_push_limit(&world, hidden).await;

        let report = world.run_once().await;
        assert_eq!(
            (report.failures, report.refs_refused, report.corrections),
            (0, 0, 1),
            "hidden {hidden}: {report:?}"
        );
        assert_eq!(
            tracked(&world.replica()),
            tracked(&world.source.path("acme", "widgets")),
            "hidden {hidden}"
        );
        assert_eq!(kept_overwritten_main(&world), [drifted.as_str()]);
        assert_eq!(unsettled(&world), 0);

        let log = world.log();
        assert_eq!(log.len(), 1, "hidden {hidden}: {log:#?}");
        let entry = &log[0].entry;
        assert_eq!(entry.kind, Kind::Correction);
        assert_eq!(entry.before.as_deref(), Some(drifted.as_str()));
        assert_eq!(
            entry.after.as_ref(),
            Some(&tracked(&world.replica())["refs/heads/main"]),
            "the source's tip, not a chunk's"
        );
        assert!(!entry.after_crash);
    }
}

/// GIT-12, GIT-13, GIT-27: a crash on either side of a correction's second chunk leaves the
/// branch at a value the state knows. The next run goes on from it as an update, with no
/// second correction nor second kept tip.
#[tokio::test(flavor = "multi_thread")]
async fn a_crash_between_two_chunks_of_a_correction_logs_no_second_one() {
    // The pushes before the second chunk: the kept tip and the first chunk; and with the
    // limit hidden, the whole restore and a first chunk refused for their size too.
    for (hidden, before) in [(false, 2), (true, 4)] {
        for fault in [PushFault::Before, PushFault::After] {
            let world = World::new().await;
            let at = format!("hidden {hidden}, {fault:?}");
            let drifted = drift_main_past_the_push_limit(&world, hidden).await;
            world.destination.fail_pushes(
                "replicas",
                "widgets",
                std::iter::repeat_n(PushFault::Pass, before).chain([fault]),
            );

            assert_eq!(world.run_once().await.failures, 1, "{at}");
            let source = tracked(&world.source.path("acme", "widgets"));
            // `main` is partway: on the source's line, past the drift and short of the tip.
            let left = support::sh(
                &world.cache(),
                &format!(
                    "git merge-base --is-ancestor {main} main
                     git rev-list --count {main}..main",
                    main = tracked(&world.replica())["refs/heads/main"]
                ),
            );
            assert!(
                (1..6).contains(&left.trim().parse().unwrap()),
                "{at}: {left}"
            );

            let report = world.run_once().await;
            assert_eq!(
                (report.failures, report.refs_refused, report.corrections),
                (0, 0, 0),
                "{at}: {report:?}"
            );
            assert_eq!(tracked(&world.replica()), source, "{at}");
            assert_eq!(kept_overwritten_main(&world), [drifted.as_str()], "{at}");
            assert_eq!(unsettled(&world), 0, "{at}");
            let log = world.log();
            assert_eq!(log.len(), 1, "{at}: {log:#?}");
            assert!(!log[0].entry.after_crash, "{at}");
        }
    }
}

/// GIT-13, GIT-27: a correction whose chunks stop at a commit too big to push leaves the
/// branch at the last that landed, refused as an update is. The drift is corrected all the
/// same, and counted once: the next runs only push on from there.
#[tokio::test(flavor = "multi_thread")]
async fn a_correction_stops_at_a_commit_bigger_than_the_push_limit() {
    for hidden in [false, true] {
        let world = World::new().await;
        world.run_once().await;
        let drifted = world.drift("main", "native");
        world.push(&format!(
            "git checkout -q main
             for n in 1 2 3; do
                 head -c 10000 /dev/urandom > small$n && git add small$n && git commit -qm small$n
             done
             head -c 400000 /dev/urandom > huge && git add huge && git commit -qm huge
             git push -q {widgets} main",
            widgets = world.source.path("acme", "widgets").display()
        ));
        world.destination.set_push_size_limit(Some(250_000));
        world.destination.hide_push_size_limit(hidden);

        for corrections in [1, 0] {
            let report = world.run_once().await;
            assert_eq!(
                (report.failures, report.refs_refused, report.corrections),
                (0, 1, corrections),
                "hidden {hidden}: {report:?}"
            );
            let before_huge = support::sh(&world.cache(), "git rev-parse main~1");
            assert_eq!(
                tracked(&world.replica())["refs/heads/main"],
                before_huge.trim(),
                "hidden {hidden}"
            );
            assert_eq!(kept_overwritten_main(&world), [drifted.as_str()]);
            assert_eq!(unsettled(&world), 0);
            assert_eq!(world.log().len(), 1, "hidden {hidden}");
        }

        world.destination.set_push_size_limit(Some(1_000_000));
        let report = world.run_once().await;
        assert_eq!(
            (report.refs_refused, report.refs_pushed, report.corrections),
            (0, 1, 0),
            "hidden {hidden}: {report:?}"
        );
        assert_eq!(tracked(&world.replica()), tracked(&world.cache()));
    }
}

/// GIT-13, GIT-27: a correction is measured by what the replica lacks, which its other refs
/// say where the cache doesn't hold the drifted tip, as with no tip kept. A small one goes in
/// one push, never cut from the branch's first commit on.
#[tokio::test(flavor = "multi_thread")]
async fn a_small_correction_of_a_big_branch_isnt_cut() {
    let world = World::with("keep_overwritten_tips = 0").await;
    six_big_commits(&world);
    world.push(&format!(
        "git push -q {widgets} main:release",
        widgets = world.source.path("acme", "widgets").display()
    ));
    world.run_once().await;
    world.drift("main", "native");
    world.commit_on_source("two");
    world.destination.set_push_size_limit(Some(250_000));
    let before = pushes(&world);

    let report = world.run_once().await;
    assert_eq!(
        (report.failures, report.refs_refused, report.corrections),
        (0, 0, 1),
        "{report:?}"
    );
    assert_eq!(pushes(&world) - before, 1);
    assert_eq!(tracked(&world.replica()), tracked(&world.cache()));
}

/// GIT-13, GIT-17, GIT-27: what a correction overwrites is the drifted tip, kept in the cache
/// where the destination refuses `refs/strait/*`. That it refused to keep the tip a source
/// rewrite replaced too doesn't leave the drift there: the restore goes in chunks.
#[tokio::test(flavor = "multi_thread")]
async fn a_correction_goes_in_chunks_with_its_rewritten_tip_refused() {
    for hidden in [false, true] {
        let world = World::with("keep_rewritten_tips = true").await;
        let before = rewrite_main_past_the_push_limit(&world, hidden).await;
        world.work(&format!(
            "git checkout -q --detach {before} && echo native >> f && git commit -qam native
             git push -q -f {replica} HEAD:refs/heads/main && git checkout -q main",
            replica = world.replica().display()
        ));
        let drifted = tracked(&world.replica())["refs/heads/main"].clone();
        assert_ne!(drifted, before);
        support::sh(
            &world.replica(),
            "printf '#!/bin/sh\\ncase \"$1\" in refs/strait/*) exit 1;; esac\\n' > hooks/update
             chmod +x hooks/update",
        );

        let report = world.run_once().await;
        assert_eq!(
            (report.failures, report.refs_refused, report.corrections),
            (0, 0, 1),
            "hidden {hidden}: {report:?}"
        );
        assert_eq!(tracked(&world.replica()), tracked(&world.cache()));
        assert!(
            refs(&world.cache())
                .iter()
                .any(|(name, tip)| name.contains("/overwritten/heads/main/") && *tip == drifted),
            "hidden {hidden}"
        );
        assert_eq!(world.log().len(), 1, "hidden {hidden}");
    }
}

/// GIT-13, GIT-27: each of several drifted branches is measured by what the replica holds
/// when it is restored. `feature`, moved to the source's new `main`, is restored first, and
/// takes the only ref to those commits with it: `main` then goes in chunks.
#[tokio::test(flavor = "multi_thread")]
async fn a_correction_counts_on_nothing_an_earlier_one_overwrote() {
    for hidden in [false, true] {
        let world = World::with("keep_overwritten_tips = 0").await;
        world.run_once().await;
        world.drift("main", "native");
        six_big_commits(&world);
        world.push(&format!(
            "git push -q -f {replica} main:refs/heads/feature
             git checkout -q feature && git commit -q --allow-empty -m more
             git push -q {widgets} feature && git checkout -q main",
            replica = world.replica().display(),
            widgets = world.source.path("acme", "widgets").display()
        ));
        world.destination.set_push_size_limit(Some(250_000));
        world.destination.hide_push_size_limit(hidden);

        let report = world.run_once().await;
        assert_eq!(
            (report.failures, report.refs_refused, report.corrections),
            (0, 0, 2),
            "hidden {hidden}: {report:?}"
        );
        assert_eq!(tracked(&world.replica()), tracked(&world.cache()));
        assert_eq!(world.log().len(), 2, "hidden {hidden}");
    }
}

/// GIT-13, GIT-27: a correction may leave the drifted tip, which is kept. The source merged
/// what someone pushed to the replica into a line too big for one push: the restore goes
/// along that line in chunks, though none short of the merge holds the drifted tip.
#[tokio::test(flavor = "multi_thread")]
async fn a_correction_to_a_merge_of_the_drifted_tip_goes_in_chunks() {
    for hidden in [false, true] {
        let world = World::new().await;
        let drifted = drift_main_past_the_push_limit(&world, hidden).await;
        world.push(&format!(
            "git checkout -q main && git merge -q --no-ff -m merge {drifted}
             git push -q {widgets} main",
            widgets = world.source.path("acme", "widgets").display()
        ));

        let report = world.run_once().await;
        assert_eq!(
            (report.failures, report.refs_refused, report.corrections),
            (0, 0, 1),
            "hidden {hidden}: {report:?}"
        );
        assert_eq!(tracked(&world.replica()), tracked(&world.cache()));
        assert_eq!(kept_overwritten_main(&world), [drifted.as_str()]);
        assert_eq!(world.log().len(), 1, "hidden {hidden}");
    }
}

/// One commit on the source's `main` that is more than a 250 KB push limit by itself, which
/// the probe reports or leaves out.
fn a_commit_past_the_push_limit(world: &World, hidden: bool) {
    world.push(&format!(
        "git checkout -q main && head -c 400000 /dev/urandom > huge
         git add huge && git commit -qm huge
         git push -q -f {widgets} main",
        widgets = world.source.path("acme", "widgets").display()
    ));
    world.destination.set_push_size_limit(Some(250_000));
    world.destination.hide_push_size_limit(hidden);
}

/// GIT-13, GIT-27: a correction none of which can land, the source's first new commit being
/// too big to push, puts the branch back to the value Strait last pushed there. The drift is
/// gone and logged once; the next runs are refused as an update is, until the limit allows it.
#[tokio::test(flavor = "multi_thread")]
async fn a_correction_too_big_to_push_is_logged_once() {
    for hidden in [false, true] {
        let world = World::new().await;
        world.run_once().await;
        let pushed = tracked(&world.replica())["refs/heads/main"].clone();
        let drifted = world.drift("main", "native");
        a_commit_past_the_push_limit(&world, hidden);

        for corrections in [1, 0, 0, 0] {
            let report = world.run_once().await;
            assert_eq!(
                (report.failures, report.refs_refused, report.corrections),
                (0, 1, corrections),
                "hidden {hidden}: {report:?}"
            );
            assert_eq!(
                tracked(&world.replica())["refs/heads/main"],
                pushed,
                "hidden {hidden}"
            );
            assert_eq!(kept_overwritten_main(&world), [drifted.as_str()]);
            assert_eq!(unsettled(&world), 0, "hidden {hidden}");
            assert_eq!(world.log().len(), 1, "hidden {hidden}");
        }

        world.destination.set_push_size_limit(Some(1_000_000));
        let report = world.run_once().await;
        assert_eq!(
            (report.refs_refused, report.refs_pushed, report.corrections),
            (0, 1, 0),
            "hidden {hidden}: {report:?}"
        );
        assert_eq!(tracked(&world.replica()), tracked(&world.cache()));
        assert_eq!(world.log().len(), 1, "hidden {hidden}");
    }
}

/// Runs once per value of `left`, which `name` is at after that run, with a correction of it
/// that can't land: the ref is refused each time, and the correction logged once. Once the
/// limit allows it, the source's lands with no second one.
async fn logged_once(world: &World, name: &str, left: &[&str], at: &str) {
    for (run, left) in left.iter().enumerate() {
        let report = world.run_once().await;
        assert_eq!(
            (report.failures, report.refs_refused, report.corrections),
            (0, 1, 0),
            "{at}, run {run}: {report:?}"
        );
        assert_eq!(&tracked(&world.replica())[name], left, "{at}, run {run}");
        assert_eq!(unsettled(world), 0, "{at}, run {run}");
        assert_eq!(world.log().len(), 1, "{at}, run {run}");
    }

    support::sh(&world.replica(), "rm -f hooks/update");
    world.destination.set_push_size_limit(Some(1_000_000));
    let report = world.run_once().await;
    assert_eq!(
        (report.failures, report.refs_refused, report.refs_pushed),
        (0, 0, 1),
        "{at}: {report:?}"
    );
    assert_eq!(tracked(&world.replica()), tracked(&world.cache()), "{at}");
    assert_eq!(world.log().len(), 1, "{at}");
}

/// GIT-13: a commit the source rewrote away, as to remove a secret, is never put back, whether
/// or not the cache holds it still: the branch stays on the drifted tip, logged once. Where
/// that tip isn't kept, the cache lacks it: the next run doesn't fail for it (GIT-17), and
/// pushes the source's commits before the big one over it, as an update.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_the_source_rewrote_away_isnt_put_back() {
    for hidden in [false, true] {
        for lost in [false, true] {
            for kept in [false, true] {
                let at = format!("hidden {hidden}, cache lost {lost}, tip kept {kept}");
                let world = World::with(&format!(
                    "keep_overwritten_tips = {kept}\nkeep_rewritten_tips = true"
                ))
                .await;
                world.commit_on_source("secret");
                world.run_once().await;
                let drifted = world.drift("main", "native");
                world.work("git checkout -q main && git reset -q --hard main~1");
                a_commit_past_the_push_limit(&world, hidden);
                if lost {
                    std::fs::remove_dir_all(world.cache()).unwrap();
                }
                let source = world.source.path("acme", "widgets");
                let before_huge = support::sh(&source, "git rev-parse main~1");
                let next = if kept { &drifted } else { before_huge.trim() };
                logged_once(&world, "refs/heads/main", &[&drifted, next, next], &at).await;
            }
        }
    }
}

/// GIT-13, GIT-33: a put-back the destination's hook refuses leaves the branch on the drifted
/// tip, logged once. The hook never saw the source's tip, which is tried every cycle. The
/// drifted tip is kept as the overwritten one it is, not as a rewritten one too (GIT-17).
#[tokio::test(flavor = "multi_thread")]
async fn a_put_back_a_hook_refuses_is_logged_once() {
    for hidden in [false, true] {
        let world = World::with("keep_rewritten_tips = true").await;
        world.run_once().await;
        let drifted = world.drift("main", "native");
        a_commit_past_the_push_limit(&world, hidden);
        support::sh(
            &world.replica(),
            "printf '#!/bin/sh\\n[ \"$1\" != refs/heads/main ]\\n' > hooks/update
             chmod +x hooks/update",
        );

        let at = format!("hidden {hidden}");
        logged_once(&world, "refs/heads/main", &[drifted.as_str(); 4], &at).await;
        assert_eq!(kept_overwritten_main(&world), [drifted.as_str()], "{at}");
        assert!(kept_rewritten_main(&world, &drifted).is_empty(), "{at}");
    }
}

/// GIT-13, GIT-17, GIT-27: a drifted tip left in place, and kept in the cache since the
/// destination refuses `refs/strait/*`, is kept already: that it can't be kept there as a
/// rewritten one doesn't stop its branch from going in chunks, once the limit allows each
/// commit but not all of them.
#[tokio::test(flavor = "multi_thread")]
async fn a_tip_kept_in_the_cache_doesnt_hold_back_the_chunks() {
    for hidden in [false, true] {
        let world = World::with("keep_rewritten_tips = true").await;
        world.commit_on_source("secret");
        world.run_once().await;
        let drifted = world.drift("main", "native");
        world.work("git checkout -q main && git reset -q --hard main~1");
        a_commit_past_the_push_limit(&world, hidden);
        six_big_commits(&world);
        support::sh(
            &world.replica(),
            "printf '#!/bin/sh\\ncase \"$1\" in refs/strait/*) exit 1;; esac\\n' > hooks/update
             chmod +x hooks/update",
        );
        world.run_once().await;
        assert_eq!(tracked(&world.replica())["refs/heads/main"], drifted);

        world.destination.set_push_size_limit(Some(500_000));
        let report = world.run_once().await;
        assert_eq!(
            (report.failures, report.refs_refused, report.refs_pushed),
            (0, 0, 1),
            "hidden {hidden}: {report:?}"
        );
        assert_eq!(tracked(&world.replica()), tracked(&world.cache()));
        assert_eq!(world.log().len(), 1, "hidden {hidden}");
    }
}

/// GIT-13: a tag has no value behind the source's to be put back to. Moved by someone on the
/// replica and then at the source, to a commit too big to push, it stays, logged once.
#[tokio::test(flavor = "multi_thread")]
async fn a_moved_tag_too_big_to_push_is_logged_once() {
    for hidden in [false, true] {
        let world = World::new().await;
        world.run_once().await;
        world.work(&format!(
            "git push -q -f {replica} feature:refs/tags/v1",
            replica = world.replica().display()
        ));
        let drifted = tracked(&world.replica())["refs/tags/v1"].clone();
        a_commit_past_the_push_limit(&world, hidden);
        world.push(&format!(
            "git push -q -f {widgets} main:refs/tags/v1 main~1:main",
            widgets = world.source.path("acme", "widgets").display()
        ));
        let at = format!("hidden {hidden}");
        logged_once(&world, "refs/tags/v1", &[drifted.as_str(); 4], &at).await;
    }
}

/// GIT-12, GIT-13: where Strait never pushed the branch, there is nothing to put back.
/// Someone made `topic` on the replica before the source did: it stays until the source's
/// next push, which goes over it as an update, up to the commit too big. It is logged once.
#[tokio::test(flavor = "multi_thread")]
async fn a_branch_strait_never_pushed_isnt_deleted() {
    for hidden in [false, true] {
        let world = World::with("keep_overwritten_tips = 0").await;
        world.run_once().await;
        let before_huge = tracked(&world.replica())["refs/heads/main"].clone();
        world.work("git branch topic main");
        let native = world.drift("topic", "native");
        a_commit_past_the_push_limit(&world, hidden);
        world.push(&format!(
            "git push -q {widgets} main:topic && git push -q -f {widgets} main~1:main",
            widgets = world.source.path("acme", "widgets").display()
        ));

        let at = format!("hidden {hidden}");
        let left = [&*native, &before_huge, &before_huge];
        logged_once(&world, "refs/heads/topic", &left, &at).await;
    }
}

/// GIT-13, GIT-27: a branch someone deleted on the replica is put back there too. `release`
/// holds its commits still, so the one commit to push is the one too big.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_branch_too_big_to_push_is_put_back() {
    for hidden in [false, true] {
        let world = World::new().await;
        world.push(&format!(
            "git push -q {widgets} main:release",
            widgets = world.source.path("acme", "widgets").display()
        ));
        world.run_once().await;
        let pushed = tracked(&world.replica())["refs/heads/main"].clone();
        support::sh(&world.replica(), "git update-ref -d refs/heads/main");
        a_commit_past_the_push_limit(&world, hidden);

        for corrections in [1, 0] {
            let report = world.run_once().await;
            assert_eq!(
                (report.failures, report.refs_refused, report.corrections),
                (0, 1, corrections),
                "hidden {hidden}: {report:?}"
            );
            assert_eq!(
                tracked(&world.replica()).get("refs/heads/main"),
                Some(&pushed),
                "hidden {hidden}"
            );
            assert_eq!(world.log().len(), 1, "hidden {hidden}");
        }
        assert_eq!(world.log()[0].entry.before, None);
    }
}

/// GIT-12, GIT-13: a put-back is the branch's intent before its push. One that landed before
/// a crash is Strait's own write, with no second correction; one that didn't is made by the
/// next run, whose correction is marked "after a crash". The drifted tip is kept once.
#[tokio::test(flavor = "multi_thread")]
async fn a_crash_around_a_put_back_leaves_no_drift_unmarked() {
    for hidden in [false, true] {
        for (fault, corrections, crashes) in [
            (PushFault::After, 0, vec![false]),
            (PushFault::Before, 1, vec![false, true]),
        ] {
            let world = World::new().await;
            let at = format!("hidden {hidden}, {fault:?}");
            world.run_once().await;
            let pushed = tracked(&world.replica())["refs/heads/main"].clone();
            let drifted = world.drift("main", "native");
            a_commit_past_the_push_limit(&world, hidden);
            // The kept tip and the refused restore go before the put-back.
            world.destination.fail_pushes(
                "replicas",
                "widgets",
                [PushFault::Pass, PushFault::Pass, fault],
            );
            assert_eq!(world.run_once().await.failures, 1, "{at}");

            let report = world.run_once().await;
            assert_eq!(
                (report.failures, report.refs_refused, report.corrections),
                (0, 1, corrections),
                "{at}: {report:?}"
            );
            assert_eq!(tracked(&world.replica())["refs/heads/main"], pushed, "{at}");
            assert_eq!(kept_overwritten_main(&world), [drifted.as_str()], "{at}");
            assert_eq!(unsettled(&world), 0, "{at}");
            let log = world.log();
            let marked: Vec<bool> = log.iter().map(|logged| logged.entry.after_crash).collect();
            assert_eq!(marked, crashes, "{at}: {log:#?}");
        }
    }
}
