// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A first push bigger than the destination's push limit, cut into chunks of a branch's
//! successive commits (ticket #17: GIT-27; GIT-A9 in part): ahead of the rest when the
//! destination's probe reports its limit, and in a smaller step after a push it refused
//! for its size.

#[allow(dead_code)]
mod support;

use std::collections::BTreeMap;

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
    world.push(&format!(
        "git checkout -q main && head -c 400000 /dev/urandom > huge
         git add huge && git commit -qm huge
         git push -q {widgets} main",
        widgets = world.source.path("acme", "widgets").display()
    ));
    world.destination.set_push_size_limit(Some(250_000));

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
