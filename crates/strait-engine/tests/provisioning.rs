// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Provisioning and cursors from a fake-forge source to a fake-forge destination: writes in
//! the order of GIT-28, the replica `replicating` only once its issues are written, cursors
//! at the source's own time, and a cycle replayed after a crash at any point (ticket #21:
//! ENG-18, ENG-19, GIT-28, GH-27, GH-41; GIT-A10, GH-A10, ENG-A5 and ST-A4 in part). Refs
//! that haven't landed hold its end, and its widening (ticket #101: GIT-26 to GIT-28, GIT-32,
//! GIT-33).

#[allow(dead_code)]
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use http::Method;
use jiff::SignedDuration;
use strait_engine::Report;
use strait_fake_forge::{Answer, Forge};
use strait_sdk::model::Visibility;
use support::{T0, World, refs, sh};

fn titles(world: &World) -> Vec<String> {
    world
        .destination
        .issues("replicas", "widgets")
        .into_iter()
        .map(|issue| issue.title)
        .collect()
}

/// The replica's authority state, as the sync state records it.
fn authority(world: &World) -> Option<String> {
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row("SELECT state FROM authority", [], |row| row.get(0))
        .ok()
}

/// The destination's writes, each named by its GIT-28 step, consecutive repeats once.
fn steps(forge: &Forge) -> Vec<String> {
    let mut steps: Vec<String> = Vec::new();
    for request in forge.requests() {
        let path = request.path.split('?').next().unwrap().to_string();
        let step = match (request.method.as_str(), path.as_str()) {
            ("POST", "/api/namespaces/replicas/repositories") => "create the repository",
            ("PATCH", "/api/repositories/replicas/widgets") => "settings and signposting",
            ("POST", "/git/replicas/widgets.git/git-receive-pack") => "push",
            ("POST", "/api/repositories/replicas/widgets/issues") => "create an issue",
            ("PUT", lock) if lock.ends_with("/lock") => "lock an issue",
            _ => continue,
        };
        if steps.last().map(String::as_str) != Some(step) {
            steps.push(step.to_string());
        }
    }
    steps
}

/// GIT-A10 (part): the replica is created, marked, set up and signposted, its refs pushed,
/// then its issues written in source-number order; it is `replicating` only once they are.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_is_provisioned_in_order_and_replicating_once_its_issues_are_written() {
    let world = World::new().await;
    for title in ["One", "Two"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, Some("text"));
    }
    // The first create fails: provisioning stops short of its issues.
    fail_once(&world, |method, path| {
        method == Method::POST && path == "/api/repositories/replicas/widgets/issues"
    });
    let report = world.run_once().await;
    assert_eq!(report.issues_created, 0);
    assert_eq!(authority(&world).as_deref(), Some("provisioning"));

    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.issues_created, report.failures), (2, 0));
    assert_eq!(titles(&world), ["One", "Two"]);
    assert_eq!(authority(&world).as_deref(), Some("replicating"));
    assert_eq!(
        steps(&world.destination),
        [
            "create the repository",
            // refs/strait/replica, before anything else lands (GIT-20).
            "push",
            "settings and signposting",
            "push",
            "create an issue",
            // The second pass resumes provisioning: its settings again, then the issues.
            "settings and signposting",
            "create an issue",
            "lock an issue",
            "create an issue",
            "lock an issue",
        ]
    );
}

/// Makes the destination answer `503` to the first API request `matches` picks, once.
fn fail_once(world: &World, matches: impl Fn(&Method, &str) -> bool + Send + Sync + 'static) {
    let destination = world.destination.clone();
    let failed = AtomicBool::new(false);
    world.destination.on_api_request(move |method, path| {
        if matches(method, path) && !failed.swap(true, Ordering::SeqCst) {
            destination.answer_api([Answer::Unavailable(503)]);
        }
    });
}

/// The issue creates the destination served.
fn creates(world: &World) -> usize {
    world
        .destination
        .requests()
        .into_iter()
        .filter(|request| {
            request.method == Method::POST
                && request.path == "/api/repositories/replicas/widgets/issues"
        })
        .count()
}

/// GIT-28: when a step before the issues fails, such as the replica's settings and
/// signposting, no issue is written before it lands.
#[tokio::test(flavor = "multi_thread")]
async fn issues_wait_for_the_replicas_settings_and_signposting() {
    let world = World::new().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "One", Some("text"));
    world.clock.advance(SignedDuration::from_mins(1));
    fail_once(&world, |method, path| {
        method == Method::PATCH && path == "/api/repositories/replicas/widgets"
    });
    let report = world.run_once().await;
    assert_eq!(report.issues_created, 0);
    assert_eq!(creates(&world), 0);
    assert_eq!(authority(&world).as_deref(), Some("provisioning"));

    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.issues_created, report.failures), (1, 0));
    assert_eq!(authority(&world).as_deref(), Some("replicating"));
}

/// ENG-83 (part): a created issue whose lock call fails is recorded, never created again;
/// the next pass locks it.
#[tokio::test(flavor = "multi_thread")]
async fn a_created_issue_whose_lock_call_fails_is_locked_next_pass_never_created_again() {
    let world = World::new().await;
    for title in ["One", "Two"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, Some("text"));
    }
    world.clock.advance(SignedDuration::from_mins(1));
    fail_once(&world, |method, path| {
        method == Method::PUT && path == "/api/repositories/replicas/widgets/issues/1/lock"
    });
    let report = world.run_once().await;
    assert_eq!(report.failures, 1, "{report:?}");
    assert_eq!(titles(&world), ["One", "Two"]);
    assert!(!world.destination.issues("replicas", "widgets")[0].locked);
    assert_eq!(authority(&world).as_deref(), Some("provisioning"));

    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(titles(&world), ["One", "Two"]);
    assert_eq!(creates(&world), 2);
    assert!(
        world
            .destination
            .issues("replicas", "widgets")
            .iter()
            .all(|copy| copy.locked)
    );
    assert_eq!(authority(&world).as_deref(), Some("replicating"));

    // Then nothing is written.
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.issues_created, report.issues_updated), (0, 0));
}

/// ENG-83 (part): a created issue whose re-read fails is recorded, never created again; the
/// next pass writes it again as an update, which re-reads it.
#[tokio::test(flavor = "multi_thread")]
async fn a_created_issue_whose_re_read_fails_is_never_created_again() {
    let world = World::new().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "One", Some("text"));
    world.clock.advance(SignedDuration::from_mins(1));
    fail_once(&world, |method, path| {
        method == Method::GET && path == "/api/repositories/replicas/widgets/issues/1"
    });
    let report = world.run_once().await;
    assert_eq!(report.failures, 1, "{report:?}");
    assert_eq!(titles(&world), ["One"]);

    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(titles(&world), ["One"]);
    assert_eq!(creates(&world), 1);
    assert_eq!(authority(&world).as_deref(), Some("replicating"));

    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.issues_created, report.issues_updated), (0, 0));
}

/// GIT-A10 (part), GH-A10: an issue edited while its replica is provisioned, in the second
/// the pass started, reaches its copy on the next pass.
#[tokio::test(flavor = "multi_thread")]
async fn a_source_change_made_mid_provisioning_reaches_the_replica_afterwards() {
    let world = World::new().await;
    for title in ["One", "Two"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, Some("text"));
    }
    let source = world.source.clone();
    let edited = AtomicBool::new(false);
    world.destination.on_api_request(move |method, path| {
        if method == Method::POST
            && path == "/api/repositories/replicas/widgets/issues"
            && !edited.swap(true, Ordering::SeqCst)
        {
            source.edit_issue("acme", "widgets", 2, |issue| {
                issue.title = "Two, edited mid-provisioning".into();
            });
        }
    });
    world.run_once().await;
    assert_eq!(titles(&world), ["One", "Two"]);

    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.issues_updated, report.failures), (1, 0));
    assert_eq!(titles(&world), ["One", "Two, edited mid-provisioning"]);
}

/// GH-27: a repository's first read is preceded by `cursor_now`, and the window it gives is
/// the one the next read starts from, even when the listing was answered later.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_read_keeps_the_cursor_taken_before_it() {
    let world = World::new().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "One", Some("text"));
    let clock = world.clock.clone();
    let moved = AtomicBool::new(false);
    world.source.on_api_request(move |method, path| {
        if method == Method::GET
            && path == "/api/repositories/acme/widgets/issues"
            && !moved.swap(true, Ordering::SeqCst)
        {
            clock.advance(SignedDuration::from_mins(1));
        }
    });
    world.run_once().await;
    world.clock.advance(SignedDuration::from_mins(5));
    world.run_once().await;

    let listings: Vec<String> = world
        .source
        .requests()
        .into_iter()
        .map(|request| request.path)
        .filter(|path| path.starts_with("/api/repositories/acme/widgets/issues?"))
        .collect();
    assert_eq!(listings.len(), 2, "{listings:?}");
    assert!(!listings[0].contains("since="), "{}", listings[0]);
    let taken = T0.to_string().replace(':', "%3A");
    assert!(
        listings[1].contains(&format!("since={taken}")),
        "the window starts when `cursor_now` was answered, {taken}: {}",
        listings[1]
    );
}

/// The source holds three issues, updated a minute before the pass, so that a cursor kept
/// too early would skip them.
async fn three_issues() -> World {
    let world = World::new().await;
    for title in ["One", "Two", "Three"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, Some("text"));
    }
    world.clock.advance(SignedDuration::from_mins(1));
    world
}

/// Runs a pass whose `forge` never answers its `index`th API request (from 0), standing for
/// a crash then: the pass stops there. Returns whether it reached that request.
async fn crash_at(world: &World, forge: &Forge, index: usize) -> bool {
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = seen.clone();
    forge.on_api_request(move |_, _| {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    forge
        .answer_api(std::iter::repeat_n(Answer::Serve, index).chain(std::iter::once(Answer::Hang)));
    let reached = async {
        while seen.load(Ordering::SeqCst) <= index {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        _ = world.run_once() => false,
        () = reached => true,
    }
}

/// ENG-A5, ST-A4 (part): a pass that stops at any source or destination request, replayed,
/// leaves every issue copied once, nothing written twice: the cursors never passed an
/// issue whose fingerprint wasn't recorded. One inside an item's own calls, after the
/// destination took its create, finds the copy it made (ENG-83).
#[tokio::test(flavor = "multi_thread")]
async fn a_pass_replayed_after_a_crash_at_any_point_writes_nothing_twice() {
    // The requests of a pass that doesn't crash, to know where one can.
    let clean = three_issues().await;
    clean.run_once().await;
    let api = |requests: Vec<strait_fake_forge::Recorded>| {
        requests
            .into_iter()
            .filter(|request| request.path.starts_with("/api/"))
            .count()
    };
    let source_points = api(clean.source.requests());
    let destination_points = api(clean.destination.requests());

    let mut crashes = Vec::new();
    for index in 0..source_points {
        crashes.push(("source", index));
    }
    for index in 0..destination_points {
        crashes.push(("destination", index));
    }
    assert!(crashes.len() > 10, "{crashes:?}");

    for (side, index) in crashes {
        let world = three_issues().await;
        let forge = if side == "source" {
            &world.source
        } else {
            &world.destination
        };
        assert!(
            crash_at(&world, forge, index).await,
            "the pass reached {side} request {index}"
        );
        forge.on_api_request(|_, _| {});

        world.clock.advance(SignedDuration::from_mins(5));
        let report = world.run_once().await;
        assert_eq!(
            report.failures, 0,
            "after a crash at {side} request {index}"
        );
        assert_eq!(
            titles(&world),
            ["One", "Two", "Three"],
            "after a crash at {side} request {index}"
        );
        let creates = world
            .destination
            .requests()
            .into_iter()
            .filter(|request| {
                request.method == Method::POST && request.path.ends_with("/widgets/issues")
            })
            .count();
        // The hung request was never served; every other create once.
        assert!(
            creates <= 4,
            "{creates} creates after a crash at {side} request {index}"
        );

        // And a pass after that writes nothing.
        world.clock.advance(SignedDuration::from_mins(5));
        let report = world.run_once().await;
        assert_eq!(
            (report.issues_created, report.issues_updated),
            (0, 0),
            "after a crash at {side} request {index}"
        );
    }
}

/// A protection switched on reaches the replicas there already are, once: their settings
/// are written again when what they are to be changed (ENG-67).
#[tokio::test]
async fn a_protection_switched_on_reaches_an_existing_replica() {
    let mut world =
        World::with("[syncs.main.destinations.home.protections]\nfeatures_off = false").await;
    world.run_once().await;
    let features_off = |world: &World| {
        let replica = world.destination.get("replicas", "widgets").unwrap();
        replica.features_off
    };
    assert!(!features_off(&world));

    let sync = world.config.syncs.get_mut("main").unwrap();
    let home = sync.destinations.get_mut("home").unwrap();
    home.protections.features_off = true;
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert!(features_off(&world));

    let edits = |world: &World| {
        let requests = world.destination.requests();
        let edits = requests.iter().filter(|request| request.method == "PATCH");
        edits.count()
    };
    let before = edits(&world);
    world.run_once().await;
    assert_eq!(edits(&world), before, "written once");
}

/// A world under a `public` ceiling, its source with one issue, whose replica is created and
/// marked, and holds nothing else yet: its settings failed once.
async fn created_alone() -> World {
    let world = World::with("ceiling = \"public\"").await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "One", Some("text"));
    fail_once(&world, |method, path| {
        method == Method::PATCH && path == "/api/repositories/replicas/widgets"
    });
    let report = world.run_once().await;
    assert_eq!((report.provisioned, report.refs_pushed), (1, 0));
    world
}

/// Runs the next cycle, five minutes later.
async fn next(world: &World) -> Report {
    world.clock.advance(SignedDuration::from_mins(5));
    world.run_once().await
}

fn visibility(world: &World) -> Visibility {
    let replica = world.destination.get("replicas", "widgets").unwrap();
    replica.visibility
}

/// The replica waits for its refs: still `provisioning`, private as it was created, with its
/// issues written all the same.
fn assert_held(world: &World, report: &Report) {
    assert_eq!((report.failures, report.widened), (0, 0), "{report:?}");
    assert_eq!(authority(world).as_deref(), Some("provisioning"));
    assert_eq!(visibility(world), Visibility::Private);
    assert_eq!(titles(world), ["One"]);
}

/// The replica's provisioning is over: every step landed, its widening last.
fn assert_provisioned(world: &World, report: &Report) {
    assert_eq!((report.failures, report.widened), (0, 1), "{report:?}");
    assert_eq!(authority(world).as_deref(), Some("replicating"));
    assert_eq!(visibility(world), Visibility::Public);
}

/// GIT-26, GIT-28: a replica whose source outgrows the destination's size limit before its
/// refs are pushed stays `provisioning`, private, and is reported each cycle; its issues go
/// on. Once the destination has room, its refs land, and it is widened last.
#[tokio::test(flavor = "multi_thread")]
async fn refs_held_back_for_size_hold_the_end_of_provisioning() {
    let world = created_alone().await;
    world.push(&format!(
        "git checkout -q main && head -c 400000 /dev/urandom > big
         git add big && git commit -qm big
         git push -q {widgets} main",
        widgets = world.source.path("acme", "widgets").display()
    ));
    world.destination.set_repository_size_limit(Some(300_000));

    for _ in 0..2 {
        let report = next(&world).await;
        assert_eq!((report.refs_behind, report.refs_pushed), (1, 0));
        assert_held(&world, &report);
    }

    world.destination.set_repository_size_limit(Some(2_000_000));
    let report = next(&world).await;
    assert_eq!((report.refs_behind, report.refs_pushed), (0, 4));
    assert_provisioned(&world, &report);
    assert!(refs(&world.replica()).contains_key("refs/heads/main"));
}

/// GIT-27, GIT-28: a branch stopped at a commit too big for any push holds the end of
/// provisioning, whether or not the probe reports the limit, until the limit allows it.
#[tokio::test(flavor = "multi_thread")]
async fn a_branch_stopped_at_a_chunk_holds_the_end_of_provisioning() {
    for hidden in [false, true] {
        let world = World::with("ceiling = \"public\"").await;
        world
            .source
            .open_issue("acme", "widgets", "ada", "One", Some("text"));
        world.push(&format!(
            "git checkout -q main && head -c 400000 /dev/urandom > huge
             git add huge && git commit -qm huge
             git push -q {widgets} main",
            widgets = world.source.path("acme", "widgets").display()
        ));
        world.destination.set_push_size_limit(Some(250_000));
        world.destination.hide_push_size_limit(hidden);

        let report = world.run_once().await;
        assert_eq!((report.refs_refused, report.refs_pushed), (1, 3));
        assert_held(&world, &report);
        let report = next(&world).await;
        assert_eq!((report.refs_refused, report.refs_pushed), (1, 0));
        assert_held(&world, &report);

        world.destination.set_push_size_limit(Some(1_000_000));
        let report = next(&world).await;
        assert_eq!((report.refs_refused, report.refs_pushed), (0, 1));
        assert_provisioned(&world, &report);
    }
}

/// GIT-28, GIT-32: a ref the destination refuses for anything but its hook, here a name a
/// native branch of the replica holds, holds the end of provisioning until it lands.
#[tokio::test(flavor = "multi_thread")]
async fn a_ref_refused_for_its_name_holds_the_end_of_provisioning() {
    let world = created_alone().await;
    let native = "refs/heads/feature/native";
    sh(
        &world.replica(),
        &format!("git update-ref {native} $(git rev-parse refs/strait/replica)"),
    );
    let report = next(&world).await;
    assert_eq!((report.refs_refused, report.refs_pushed), (1, 3));
    assert_held(&world, &report);

    sh(&world.replica(), &format!("git update-ref -d {native}"));
    let report = next(&world).await;
    assert_eq!((report.refs_refused, report.refs_pushed), (0, 1));
    assert_provisioned(&world, &report);
}

/// GIT-33: a ref a hook of the destination refuses is remembered, and holds back neither the
/// widening nor the end of provisioning.
#[tokio::test(flavor = "multi_thread")]
async fn a_ref_a_hook_refuses_doesnt_hold_the_end_of_provisioning() {
    let world = created_alone().await;
    sh(
        &world.replica(),
        "printf '#!/bin/sh\\n[ \"$1\" != refs/heads/feature ]\\n' > hooks/update
         chmod +x hooks/update",
    );
    let report = next(&world).await;
    assert_eq!((report.refs_refused, report.refs_pushed), (1, 3));
    assert_provisioned(&world, &report);
    assert!(!refs(&world.replica()).contains_key("refs/heads/feature"));
}

/// GIT-13, GIT-28: a branch someone moves again while Strait restores it hasn't landed: it
/// holds the end of provisioning until the next cycle restores it.
#[tokio::test(flavor = "multi_thread")]
async fn a_branch_moved_while_it_is_restored_holds_the_end_of_provisioning() {
    let world = created_alone().await;
    // Someone made `main` on the replica, and moves it once more as its first tip is kept.
    sh(
        &world.replica(),
        "marker=$(git rev-parse refs/strait/replica)
         git update-ref refs/heads/main $marker
         git update-ref refs/native/other \
             $(git -c user.name=n -c user.email=n@n commit-tree -p $marker -m other $marker^{tree})
         cat > hooks/post-receive <<'HOOK'
#!/bin/sh
grep -q refs/strait/overwritten/ || exit 0
git update-ref refs/heads/main refs/native/other
rm hooks/post-receive
HOOK
         chmod +x hooks/post-receive",
    );
    let report = next(&world).await;
    assert_eq!((report.failures, report.widened), (1, 0), "{report:?}");
    assert_eq!(authority(&world).as_deref(), Some("provisioning"));
    assert_eq!(visibility(&world), Visibility::Private);

    let report = next(&world).await;
    assert_eq!(report.corrections, 1, "{report:?}");
    assert_provisioned(&world, &report);
    assert_eq!(
        refs(&world.replica())["refs/heads/main"],
        refs(&world.cache())["refs/heads/main"]
    );
}

/// GIT-33: nor does the deletion of the replica's default branch, which its hook refuses
/// until the new default lands, and the hook refuses that one too.
#[tokio::test(flavor = "multi_thread")]
async fn a_default_branch_a_hook_keeps_doesnt_hold_the_end_of_provisioning() {
    let world = created_alone().await;
    // Held once, by a name clash, with `main` on the replica.
    let native = "refs/heads/feature/native";
    sh(
        &world.replica(),
        &format!("git update-ref {native} $(git rev-parse refs/strait/replica)"),
    );
    let report = next(&world).await;
    assert_held(&world, &report);

    sh(
        &world.replica(),
        &format!(
            "git update-ref -d {native}
             cat > hooks/pre-receive <<'HOOK'
#!/bin/sh
while read -r old new name; do
    case \"$name\" in */main|*/trunk) exit 1;; esac
done
HOOK
             chmod +x hooks/pre-receive"
        ),
    );
    let widgets = world.source.path("acme", "widgets").display().to_string();
    world.push(&format!(
        "git branch -m main trunk && git push -q {widgets} trunk
         git -C {widgets} symbolic-ref HEAD refs/heads/trunk && git push -q {widgets} :main"
    ));
    world
        .source
        .update_repository("acme", "widgets", |widgets| {
            widgets.default_branch = Some("trunk".into());
        });
    let report = next(&world).await;
    assert_eq!((report.refs_refused, report.refs_pushed), (2, 1));
    assert_provisioned(&world, &report);
}
