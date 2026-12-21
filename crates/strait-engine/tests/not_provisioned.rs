// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Repositories a destination can't host (ticket #17: ENG-65, ST-13, GIT-25, GIT-26;
//! GIT-A9 and ENG-A16 in part): not provisioned, with their reason and first-seen time,
//! which a restart keeps, and checked again every cycle until the reason clears.

#[allow(dead_code)]
mod support;

use jiff::{SignedDuration, Timestamp};
use strait_engine::config::Rule;
use strait_sdk::model::ObjectFormat;
use support::{T0, World, refs, sh};

/// Why `acme/<name>` isn't provisioned on `home`, and since when, as the state records it.
fn not_provisioned(world: &World, name: &str) -> Option<(String, Timestamp)> {
    let key = world.origin(name).key;
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row(
            "SELECT reason, since FROM not_provisioned
             WHERE repository = ?1 AND sync = 'main' AND destination = 'home'",
            [key],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .ok()
        .map(|(reason, since)| (reason, since.parse().unwrap()))
}

/// The replica's authority state on `home`, as the sync state records it.
fn authority(world: &World, name: &str) -> Option<String> {
    let key = world.origin(name).key;
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row(
            "SELECT state FROM authority WHERE repository = ?1",
            [key],
            |row| row.get(0),
        )
        .ok()
}

/// Whether the source forge served any Git request for `acme/<name>` since `seen`.
fn fetched(world: &World, name: &str, seen: &mut usize) -> bool {
    let requests = world.source.requests();
    let prefix = format!("/git/acme/{name}.git");
    let fetched = requests[*seen..]
        .iter()
        .any(|request| request.path.starts_with(&prefix));
    *seen = requests.len();
    fetched
}

/// The next cycle, ten minutes on: each run opens the state again, as a restart does.
async fn next_cycle(world: &World) -> strait_engine::Report {
    world.clock.advance(SignedDuration::from_mins(10));
    world.run_once().await
}

/// GIT-A9 (part), GIT-25: a SHA-256 source on a destination that creates SHA-1 only isn't
/// provisioned, never converted and never fetched for it; once the destination can host
/// it, it is provisioned with the source's commit ids.
#[tokio::test(flavor = "multi_thread")]
async fn a_sha256_source_on_a_destination_without_sha256_is_not_provisioned() {
    let world = World::new().await;
    let hashed = world
        .source
        .repository_in("acme", "hashed", ObjectFormat::Sha256);
    sh(
        &world.dir,
        &format!(
            "git init -q -b main --object-format=sha256 hashed-work
             cd hashed-work && echo one > f && git add f && git commit -qm one
             git push -q {hashed} main",
            hashed = hashed.display()
        ),
    );
    world.source.pushed("acme", "hashed");
    world.destination.set_sha1_only(true);

    let mut seen = 0;
    let report = world.run_once().await;
    assert_eq!(
        (report.not_provisioned, report.failures),
        (1, 0),
        "{report:?}"
    );
    assert_eq!(report.provisioned, 1, "widgets is: {report:?}");
    assert!(world.destination.get("replicas", "hashed").is_none());
    assert!(!fetched(&world, "hashed", &mut seen));
    assert_eq!(
        not_provisioned(&world, "hashed"),
        Some(("object_format".into(), T0))
    );
    assert_eq!(not_provisioned(&world, "widgets"), None);

    // Checked again each cycle, its first-seen time kept across the restart.
    let report = next_cycle(&world).await;
    assert_eq!(report.not_provisioned, 1, "{report:?}");
    assert_eq!(
        not_provisioned(&world, "hashed"),
        Some(("object_format".into(), T0))
    );

    world.destination.set_sha1_only(false);
    let report = next_cycle(&world).await;
    assert_eq!(
        (report.not_provisioned, report.failures),
        (0, 0),
        "{report:?}"
    );
    assert_eq!(not_provisioned(&world, "hashed"), None);
    let replica = world.destination.path("replicas", "hashed");
    assert_eq!(
        sh(&replica, "git rev-parse --show-object-format").trim(),
        "sha256"
    );
    assert_eq!(
        refs(&replica)["refs/heads/main"],
        refs(&hashed)["refs/heads/main"]
    );
}

/// ENG-A16 (part), GIT-26: a repository the source reports bigger than the destination's
/// limit isn't provisioned and isn't fetched; checked again every cycle, it is
/// provisioned once the destination has room.
#[tokio::test(flavor = "multi_thread")]
async fn a_repository_over_the_size_limit_by_its_reported_size_is_never_fetched() {
    let world = World::new().await;
    world.source.set_size("acme", "widgets", Some(5_000_000));
    world.destination.set_repository_size_limit(Some(1_000_000));

    let mut seen = 0;
    let report = world.run_once().await;
    assert_eq!(
        (report.not_provisioned, report.provisioned, report.failures),
        (1, 0, 0),
        "{report:?}"
    );
    assert!(!fetched(&world, "widgets", &mut seen));
    assert!(!world.cache().exists());
    assert_eq!(
        not_provisioned(&world, "widgets"),
        Some(("size".into(), T0))
    );

    let report = next_cycle(&world).await;
    assert_eq!(report.not_provisioned, 1, "{report:?}");
    assert!(!fetched(&world, "widgets", &mut seen));
    assert_eq!(
        not_provisioned(&world, "widgets"),
        Some(("size".into(), T0))
    );

    world
        .destination
        .set_repository_size_limit(Some(10_000_000));
    let report = next_cycle(&world).await;
    assert_eq!(
        (report.not_provisioned, report.provisioned, report.failures),
        (0, 1, 0),
        "{report:?}"
    );
    assert_eq!(not_provisioned(&world, "widgets"), None);
    assert_eq!(refs(&world.replica()), refs(&world.cache()));
}

/// GIT-A9 (part), GIT-26: after fetching and before any push, the size is the Git objects
/// plus the LFS objects the refs reach, read from their pointers: over the limit with
/// them, the repository isn't provisioned, nothing is pushed, and it is checked again
/// every cycle.
#[tokio::test(flavor = "multi_thread")]
async fn a_repository_over_the_size_limit_with_its_lfs_objects_is_not_provisioned() {
    let world = World::new().await;
    let oid = "4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393";
    world.push(&format!(
        "git checkout -q main
         printf 'version https://git-lfs.github.com/spec/v1\\noid sha256:{oid}\\nsize 5000000\\n' > model.bin
         git add model.bin && git commit -qm model
         git push -q {widgets} main",
        widgets = world.source.path("acme", "widgets").display()
    ));
    world.destination.set_repository_size_limit(Some(1_000_000));

    let first = world.now();
    let report = world.run_once().await;
    assert_eq!(
        (report.not_provisioned, report.provisioned, report.failures),
        (1, 0, 0),
        "{report:?}"
    );
    assert!(world.cache().exists(), "fetched: its size wasn't known");
    assert!(world.destination.get("replicas", "widgets").is_none());
    assert_eq!(
        not_provisioned(&world, "widgets"),
        Some(("size".into(), first))
    );
    let report = next_cycle(&world).await;
    assert_eq!(report.not_provisioned, 1, "{report:?}");
    assert_eq!(
        not_provisioned(&world, "widgets"),
        Some(("size".into(), first))
    );

    // Without the LFS objects the repository would fit: they are what is counted.
    world.destination.set_repository_size_limit(Some(6_000_000));
    let report = next_cycle(&world).await;
    assert_eq!(
        (report.not_provisioned, report.provisioned),
        (0, 1),
        "{report:?}"
    );
    assert_eq!(not_provisioned(&world, "widgets"), None);
}

/// GIT-26: a replica that grows past the limit stays `replicating`, its refs fall behind,
/// and this is reported each cycle; with room again, they catch up.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_that_grows_past_the_size_limit_stays_replicating_with_its_refs_behind() {
    let world = World::new().await;
    world.run_once().await;
    assert_eq!(authority(&world, "widgets").as_deref(), Some("replicating"));
    let before = refs(&world.replica());

    world.destination.set_repository_size_limit(Some(300_000));
    world.push(&format!(
        "git checkout -q main && head -c 400000 /dev/urandom > big
         git add big && git commit -qm big
         git push -q {widgets} main",
        widgets = world.source.path("acme", "widgets").display()
    ));
    let report = next_cycle(&world).await;
    assert_eq!(
        (report.refs_behind, report.refs_pushed, report.failures),
        (1, 0, 0),
        "{report:?}"
    );
    assert_eq!(refs(&world.replica()), before);
    assert_eq!(authority(&world, "widgets").as_deref(), Some("replicating"));
    assert_eq!(not_provisioned(&world, "widgets"), None);

    world.clock.advance(SignedDuration::from_mins(10));
    let report = next_cycle(&world).await;
    assert_eq!(report.refs_behind, 1, "reported again: {report:?}");

    world.destination.set_repository_size_limit(Some(2_000_000));
    let report = next_cycle(&world).await;
    assert_eq!(
        (report.refs_behind, report.refs_pushed),
        (0, 1),
        "{report:?}"
    );
    assert_eq!(
        refs(&world.replica())["refs/heads/main"],
        refs(&world.cache())["refs/heads/main"]
    );
}

/// ENG-65: a record left beside a replica that exists, as a stop between creating the
/// replica and forgetting the record leaves one, is forgotten the next cycle.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_that_exists_is_never_left_not_provisioned() {
    let world = World::new().await;
    world.run_once().await;
    let key = world.origin("widgets").key;
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .execute(
            "INSERT INTO not_provisioned (instance, repository, sync, destination, reason, since)
             SELECT instance, repository, 'main', 'home', 'path_taken', ?2
             FROM authority WHERE repository = ?1",
            rusqlite::params![key, T0.to_string()],
        )
        .unwrap();
    assert!(not_provisioned(&world, "widgets").is_some());

    world.commit_on_source("two");
    next_cycle(&world).await;
    assert_eq!(not_provisioned(&world, "widgets"), None);
}

/// GIT-26: past the limit, a cycle that only deletes a branch pushes the deletion, and
/// leaves no ref behind.
#[tokio::test(flavor = "multi_thread")]
async fn past_the_size_limit_a_deletion_alone_leaves_no_ref_behind() {
    let world = World::new().await;
    world.run_once().await;
    world.destination.set_repository_size_limit(Some(1));
    world.push(&format!(
        "git push -q {widgets} :feature",
        widgets = world.source.path("acme", "widgets").display()
    ));

    let report = next_cycle(&world).await;
    assert_eq!(
        (report.refs_behind, report.refs_deleted, report.failures),
        (0, 1, 0),
        "{report:?}"
    );
    assert!(!refs(&world.replica()).contains_key("refs/heads/feature"));
}

/// ENG-65, ST-13: a path a native repository holds is recorded as the reason, and a
/// repository the selection leaves out is no longer one a destination can't host.
#[tokio::test(flavor = "multi_thread")]
async fn a_taken_path_is_recorded_and_forgotten_once_the_repository_leaves_the_selection() {
    let mut world = World::new().await;
    world.destination.repository("replicas", "widgets");
    let report = world.run_once().await;
    assert_eq!(report.not_provisioned, 1, "{report:?}");
    assert_eq!(
        not_provisioned(&world, "widgets"),
        Some(("path_taken".into(), T0))
    );
    let report = next_cycle(&world).await;
    assert_eq!(report.not_provisioned, 1, "{report:?}");
    assert_eq!(
        not_provisioned(&world, "widgets"),
        Some(("path_taken".into(), T0))
    );

    let home = world
        .config
        .syncs
        .get_mut("main")
        .unwrap()
        .destinations
        .get_mut("home")
        .unwrap();
    home.exclude = Some(vec![Rule {
        name: Some("widgets".into()),
        ..Rule::default()
    }]);
    let report = next_cycle(&world).await;
    assert_eq!(report.not_provisioned, 0, "{report:?}");
    assert_eq!(not_provisioned(&world, "widgets"), None);
}

/// ENG-65, ST-13: a repository with no path of its own, its derived path another source
/// repository's name, is recorded `path_colliding` and keeps its first-seen time across
/// restarts; a path the configuration names provisions it and clears the reason.
#[tokio::test(flavor = "multi_thread")]
async fn a_colliding_path_is_recorded_until_a_path_is_named() {
    let mut world = World::new().await;
    world.source.repository("acme", "tools.git");
    world.source.repository("acme", "tools-git");
    let report = world.run_once().await;
    assert_eq!(
        (report.not_provisioned, report.failures),
        (1, 0),
        "{report:?}"
    );
    assert_eq!(
        not_provisioned(&world, "tools.git"),
        Some(("path_colliding".into(), T0))
    );
    assert_eq!(not_provisioned(&world, "tools-git"), None);
    let report = next_cycle(&world).await;
    assert_eq!(report.not_provisioned, 1, "{report:?}");
    assert_eq!(
        not_provisioned(&world, "tools.git"),
        Some(("path_colliding".into(), T0))
    );

    let home = world
        .config
        .syncs
        .get_mut("main")
        .unwrap()
        .destinations
        .get_mut("home")
        .unwrap();
    home.paths.insert("acme/tools.git".into(), "tools".into());
    let report = next_cycle(&world).await;
    assert_eq!(
        (report.not_provisioned, report.failures),
        (0, 0),
        "{report:?}"
    );
    assert_eq!(not_provisioned(&world, "tools.git"), None);
    assert!(world.destination.get("replicas", "tools").is_some());
}

/// The creates the destination received, refused ones included.
fn creates(world: &World) -> usize {
    world
        .destination
        .requests()
        .iter()
        .filter(|request| {
            request.method == http::Method::POST
                && request.path == "/api/namespaces/replicas/repositories"
        })
        .count()
}

/// FJ-A11 (part), FJ-42, ENG-65: a create refused because the namespace is at its
/// repository limit is not provisioned as `namespace_full`, action needed, and no other
/// create is tried there that sweep; each sweep tries again, and one with room provisions
/// what waited.
#[tokio::test(flavor = "multi_thread")]
async fn a_full_namespace_holds_new_repositories_until_it_has_room() {
    let world = World::new().await;
    world.source.repository("acme", "gadgets");
    world.source.repository("acme", "sprockets");
    world.destination.set_namespace_repository_limit(Some(1));

    let report = world.run_once().await;
    assert_eq!(
        (report.provisioned, report.not_provisioned, report.failures),
        (1, 2, 0),
        "{report:?}"
    );
    assert_eq!(creates(&world), 2, "the third isn't tried that sweep");
    let full: Vec<&str> = ["widgets", "gadgets", "sprockets"]
        .into_iter()
        .filter(|name| not_provisioned(&world, name) == Some(("namespace_full".into(), T0)))
        .collect();
    assert_eq!(full.len(), 2, "{full:?}");

    // Checked again every sweep, the first-seen time kept across the restart.
    let report = next_cycle(&world).await;
    assert_eq!(
        (report.not_provisioned, report.failures),
        (2, 0),
        "{report:?}"
    );
    assert_eq!(creates(&world), 3);
    for name in &full {
        assert_eq!(
            not_provisioned(&world, name),
            Some(("namespace_full".into(), T0))
        );
    }

    world.destination.set_namespace_repository_limit(Some(3));
    let report = next_cycle(&world).await;
    assert_eq!(
        (report.provisioned, report.not_provisioned, report.failures),
        (2, 0, 0),
        "{report:?}"
    );
    for name in &full {
        assert_eq!(not_provisioned(&world, name), None);
        assert!(world.destination.get("replicas", name).is_some());
    }
}
