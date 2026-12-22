// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Refs a destination's hook refuses, remembered with their source value, and pushed again
//! in a push of their own when something changes or a day has passed (ticket #28: GIT-32,
//! GIT-33, ST-15; GIT-A4 in part).

#[allow(dead_code)]
mod support;

use jiff::SignedDuration;
use strait_engine::Report;
use strait_engine::retry::Within;
use support::{World, refs, sh};

/// Protects the replica's branches `locked-*`, as Forgejo does, with one hook that sees the
/// whole push and refuses it for one ref. It notes each push it gets, one line each.
fn protect(world: &World) {
    let pushes = world.dir.join("pushes");
    sh(
        &world.replica(),
        &format!(
            "cat > hooks/pre-receive <<'HOOK'
#!/bin/sh
refused=0; names=
while read -r old new name; do
    names=\"$names $name\"
    case \"$name\" in refs/heads/locked-*) refused=1;; esac
done
echo $names >> '{}'
exit $refused
HOOK
             chmod +x hooks/pre-receive",
            pushes.display()
        ),
    );
}

/// Lifts the protection, the hook still noting the pushes.
fn unprotect(world: &World) {
    sh(
        &world.replica(),
        "sed -i 's/refused=1/refused=0/' hooks/pre-receive",
    );
}

/// The refs of each push the replica got since the last call, in order of name.
fn pushes(world: &World) -> Vec<String> {
    let file = world.dir.join("pushes");
    let noted = std::fs::read_to_string(&file).unwrap_or_default();
    let _ = std::fs::remove_file(&file);
    noted
        .lines()
        .map(|line| {
            let mut names: Vec<&str> = line
                .split(' ')
                .map(|name| name.trim_start_matches("refs/heads/"))
                .collect();
            names.sort_unstable();
            names.join(" ")
        })
        .collect()
}

/// Commits to each of `branches` on the source and pushes them.
fn commit(world: &World, branches: &[&str]) {
    let widgets = world.source.path("acme", "widgets");
    let script: String = branches
        .iter()
        .map(|branch| {
            format!(
                "git checkout -q {branch} 2>/dev/null || git checkout -q -b {branch} main
                 echo more >> f && git commit -qam 'more on {branch}'
                 git push -q {} {branch}\n",
                widgets.display()
            )
        })
        .collect();
    world.push(&script);
}

/// Runs the next cycle, five minutes later.
async fn next(world: &World) -> Report {
    world.clock.advance(SignedDuration::from_mins(5));
    world.run_once().await
}

/// A world whose replica has refused the new branches `locked-a` and `locked-b`.
async fn refused() -> World {
    let world = World::new().await;
    world.run_once().await;
    protect(&world);
    commit(&world, &["main", "locked-a", "locked-b"]);
    let report = next(&world).await;
    assert_eq!(
        (report.refs_refused, report.refs_pushed, report.failures),
        (2, 1, 0),
        "{report:?}"
    );
    pushes(&world);
    world
}

/// GIT-A4 (part), GIT-33: on the runs after a refusal the replica's other refs go in one
/// push, and the refused refs in none until their source value changes, then in a push of
/// their own.
#[tokio::test(flavor = "multi_thread")]
async fn refused_refs_are_left_out_until_their_source_moves() {
    let world = refused().await;
    let report = next(&world).await;
    assert_eq!((report.refs_refused, report.refs_pushed), (0, 0));
    assert_eq!(pushes(&world), Vec::<String>::new());

    commit(&world, &["main", "feature-x"]);
    let report = next(&world).await;
    assert_eq!((report.refs_refused, report.refs_pushed), (0, 2));
    assert_eq!(pushes(&world), ["feature-x main"]);

    commit(&world, &["main", "locked-a"]);
    let report = next(&world).await;
    assert_eq!((report.refs_refused, report.refs_pushed), (1, 1));
    assert_eq!(pushes(&world), ["main", "locked-a"]);
    assert_eq!(world.log(), [], "a refused ref writes no entry");
}

/// GIT-33: a refused ref is tried again a day after its last refusal, still apart while it
/// is refused. One that lands is remembered no more.
#[tokio::test(flavor = "multi_thread")]
async fn refused_refs_are_tried_again_once_a_day_until_they_land() {
    let world = refused().await;
    world.clock.advance(SignedDuration::from_hours(24));
    commit(&world, &["main"]);
    let report = world.run_once().await;
    assert_eq!((report.refs_refused, report.refs_pushed), (2, 1));
    assert_eq!(pushes(&world), ["main", "locked-a", "locked-b"]);
    next(&world).await;
    assert_eq!(pushes(&world), Vec::<String>::new());

    unprotect(&world);
    world.clock.advance(SignedDuration::from_hours(24));
    let report = world.run_once().await;
    assert_eq!((report.refs_refused, report.refs_pushed), (0, 2));
    assert_eq!(pushes(&world), ["locked-a", "locked-b"]);

    commit(&world, &["main", "locked-a"]);
    next(&world).await;
    assert_eq!(pushes(&world), ["locked-a main"], "with the others again");
}

/// GIT-33: a change to the destination's section of the configuration tries it again.
#[tokio::test(flavor = "multi_thread")]
async fn refused_refs_are_tried_again_when_the_configuration_changes() {
    let mut world = refused().await;
    unprotect(&world);
    let main = world.config.syncs.get_mut("main").unwrap();
    main.destinations.get_mut("home").unwrap().archive_orphaned = true;
    let report = next(&world).await;
    assert_eq!((report.refs_refused, report.refs_pushed), (0, 2));
}

/// GIT-33: a refused deletion is remembered as one, and a branch that comes back at the
/// value the replica holds is refused nothing any more.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_deletion_is_remembered_until_the_branch_is_back() {
    let world = World::new().await;
    commit(&world, &["locked-a"]);
    world.run_once().await;
    protect(&world);
    let widgets = world.source.path("acme", "widgets").display().to_string();
    world.push(&format!("git push -q {widgets} :locked-a"));
    assert_eq!(next(&world).await.refs_refused, 1);
    assert_eq!(pushes(&world), ["locked-a"]);
    assert_eq!(next(&world).await.refs_refused, 0);
    assert_eq!(pushes(&world), Vec::<String>::new());

    world.push(&format!("git push -q {widgets} locked-a"));
    next(&world).await;
    assert_eq!(pushes(&world), Vec::<String>::new(), "nothing differs");
    world.push(&format!("git push -q {widgets} :locked-a"));
    assert_eq!(next(&world).await.refs_refused, 1, "refused anew");
    assert!(refs(&world.replica()).contains_key("refs/heads/locked-a"));
}

/// GIT-33, GIT-13: drift the hook keeps Strait from correcting is logged once, not every
/// cycle.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_restore_is_remembered() {
    let world = World::new().await;
    commit(&world, &["locked-a"]);
    world.run_once().await;
    world.drift("locked-a", "theirs");
    protect(&world);
    commit(&world, &["locked-a"]);
    assert_eq!(next(&world).await.refs_refused, 1);
    let logged = world.log().len();
    pushes(&world);
    assert_eq!(next(&world).await.refs_refused, 0);
    assert_eq!(world.log().len(), logged);
    assert_eq!(pushes(&world), Vec::<String>::new());
}

/// GIT-33: `strait retry` has the refused refs in its scope pushed again, still apart until
/// they land. `--object` names no ref.
#[tokio::test(flavor = "multi_thread")]
async fn strait_retry_has_refused_refs_pushed_again() {
    let world = refused().await;
    let object = Within {
        object: Some("alpha:issue:1"),
        ..Within::default()
    };
    assert!(world.retry_within(object).await.unwrap().refs.is_empty());

    let widgets = Within {
        repository: Some("acme/widgets"),
        ..Within::default()
    };
    let freed = world.retry_within(widgets).await.unwrap().refs;
    let names: Vec<&str> = freed.iter().map(|freed| freed.name.as_str()).collect();
    assert_eq!(names, ["refs/heads/locked-a", "refs/heads/locked-b"]);
    commit(&world, &["main"]);
    let report = next(&world).await;
    assert_eq!((report.refs_refused, report.refs_pushed), (2, 1));
    assert_eq!(pushes(&world), ["main", "locked-a", "locked-b"]);
    next(&world).await;
    assert_eq!(pushes(&world), Vec::<String>::new());
}

/// GIT-33, GIT-15: a forge's hook refuses to delete a repository's default branch, which
/// Strait changes once the new one is pushed. That refusal lasts no longer than the old
/// default: the next cycle deletes the branch.
#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_default_branch_is_deleted_on_the_next_cycle() {
    let world = World::new().await;
    world.run_once().await;
    sh(
        &world.replica(),
        "cat > hooks/pre-receive <<'HOOK'
#!/bin/sh
default=$(git symbolic-ref HEAD)
while read -r old new name; do
    case \"$new\" in *[!0]*) ;; *) [ \"$name\" = \"$default\" ] && exit 1;; esac
done
exit 0
HOOK
         chmod +x hooks/pre-receive",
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
    assert_eq!((report.refs_pushed, report.refs_refused), (1, 1));
    let report = next(&world).await;
    assert_eq!((report.refs_deleted, report.refs_refused), (1, 0));
    assert!(!refs(&world.replica()).contains_key("refs/heads/main"));
}
