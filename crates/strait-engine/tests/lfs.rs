// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Git LFS: objects downloaded once into the cache within the allowance and uploaded
//! before the refs that need them, refs waiting when the allowance is spent, `lfs = false`,
//! and a destination without an LFS server (GIT-5, GIT-21 to GIT-24, GIT-29).

#[allow(dead_code)]
mod support;

use http::Method;
use jiff::SignedDuration;
use strait_engine::sync_log::Kind;
use support::{World, refs, sh};

const MODEL: &[u8] = b"the weights of a model, which Git LFS keeps out of the history\n";

/// Commits `content` to the source's `branch` as an LFS object at `file`, pushed a minute
/// later, its object uploaded to the source's LFS server. Returns its oid.
fn commit_lfs(world: &World, branch: &str, file: &str, content: &[u8]) -> String {
    let pointer = world.source.lfs_object("acme", "widgets", content);
    std::fs::write(world.dir.join("work").join(file), &pointer).unwrap();
    world.push(&format!(
        "git checkout -q {branch} 2>/dev/null || git checkout -qb {branch}
         git add {file} && git commit -qm {file}
         git push -q {widgets} {branch}
         git checkout -q main",
        widgets = world.source.path("acme", "widgets").display()
    ));
    oid(&pointer)
}

/// Commits a pointer to an object the source doesn't hold to its `branch`.
fn commit_dangling_pointer(world: &World, branch: &str) {
    let pointer = format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 12\n",
        "e".repeat(64)
    );
    std::fs::write(world.dir.join("work/gone.bin"), pointer).unwrap();
    world.push(&format!(
        "git checkout -qb {branch}
         git add gone.bin && git commit -qm gone
         git push -q {widgets} {branch}
         git checkout -q main",
        widgets = world.source.path("acme", "widgets").display()
    ));
}

fn oid(pointer: &str) -> String {
    pointer
        .lines()
        .find_map(|line| line.strip_prefix("oid sha256:"))
        .unwrap()
        .to_string()
}

fn in_cache(world: &World, oid: &str) -> bool {
    world
        .cache()
        .join("lfs/objects")
        .join(&oid[..2])
        .join(&oid[2..4])
        .join(oid)
        .is_file()
}

/// The LFS objects the source forge served, and the uploads the destination took.
fn lfs_requests(forge: &strait_fake_forge::Forge, method: Method) -> usize {
    forge
        .requests()
        .iter()
        .filter(|request| request.method == method && request.path.contains("/info/lfs/objects/"))
        .filter(|request| !request.path.ends_with("/batch"))
        .count()
}

async fn next_cycle(world: &World) -> strait_engine::Report {
    world.clock.advance(SignedDuration::from_mins(10));
    world.run_once().await
}

/// Into the next billing month, which starts on the 1st, in UTC.
async fn next_month(world: &World) -> strait_engine::Report {
    world.clock.advance(SignedDuration::from_hours(5 * 24));
    world.run_once().await
}

fn state(world: &World, query: &str) -> Option<String> {
    let key = world.origin("widgets").key;
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row(query, [key], |row| row.get(0))
        .ok()
}

fn authority(world: &World) -> Option<String> {
    state(world, "SELECT state FROM authority WHERE repository = ?1")
}

fn lfs_spent(world: &World) -> i64 {
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row(
            "SELECT coalesce(sum(spent), 0) FROM lfs_allowance WHERE instance = 'alpha'",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

/// GIT-A8 (part), GIT-21, GIT-22: an LFS object reaches the destination before the ref
/// that needs it, downloaded once into the cache and counted against the allowance by its
/// pointer's size; the next cycle downloads nothing again.
#[tokio::test(flavor = "multi_thread")]
async fn lfs_objects_reach_the_replica_before_the_ref_that_needs_them() {
    let world = World::new().await;
    let oid = commit_lfs(&world, "main", "model.bin", MODEL);

    let report = world.run_once().await;
    assert_eq!(
        (report.provisioned, report.lfs_waiting, report.failures),
        (1, 0, 0),
        "{report:?}"
    );
    assert_eq!(report.lfs_downloaded, MODEL.len() as u64);
    assert_eq!(lfs_spent(&world), MODEL.len() as i64);
    assert!(in_cache(&world, &oid));
    assert_eq!(
        world.destination.lfs_objects("replicas", "widgets"),
        [oid.clone()].into()
    );
    assert_eq!(refs(&world.replica())["refs/heads/main"], {
        sh(&world.dir.join("work"), "git rev-parse main")
            .trim()
            .to_string()
    });
    // The upload came before the push that moved main.
    let requests = world.destination.requests();
    let upload = requests
        .iter()
        .position(|request| request.method == Method::PUT && request.path.ends_with(&oid))
        .expect("the object was uploaded");
    let last_push = requests
        .iter()
        .rposition(|request| request.path.ends_with("/git-receive-pack"))
        .unwrap();
    assert!(upload < last_push, "uploaded after the push");
    assert_eq!(lfs_requests(&world.source, Method::GET), 1);

    // A new commit without LFS objects downloads and uploads nothing.
    world.commit_on_source("three");
    let report = next_cycle(&world).await;
    assert_eq!(
        (report.refs_pushed, report.lfs_downloaded),
        (1, 0),
        "{report:?}"
    );
    assert_eq!(lfs_requests(&world.source, Method::GET), 1);
    assert_eq!(lfs_requests(&world.destination, Method::PUT), 1);
    assert_eq!(lfs_spent(&world), MODEL.len() as i64);
}

/// GIT-A8 (part), GIT-23: with an allowance smaller than what a branch's LFS objects take,
/// that branch waits, reported, and is never pushed as pointers alone; every other ref and
/// the issues keep syncing. The next month, it lands.
#[tokio::test(flavor = "multi_thread")]
async fn with_the_allowance_spent_the_refs_that_need_lfs_objects_wait_for_next_month() {
    let mut world = World::new().await;
    world.config.syncs.get_mut("main").unwrap().lfs_allowance = 100;
    let small = commit_lfs(&world, "main", "model.bin", MODEL);
    world.run_once().await;
    assert_eq!(authority(&world).as_deref(), Some("replicating"));
    // Over what is left this month, within a whole month's allowance.
    let big = commit_lfs(&world, "assets", "big.bin", &[b'x'; 80]);
    world.commit_on_source("three");
    world
        .source
        .open_issue("acme", "widgets", "ada", "An issue", Some("text"));

    let report = next_cycle(&world).await;
    assert_eq!((report.lfs_waiting, report.failures), (1, 0), "{report:?}");
    let replica = refs(&world.replica());
    assert!(!replica.contains_key("refs/heads/assets"), "{replica:?}");
    let main = sh(&world.dir.join("work"), "git rev-parse main");
    assert_eq!(
        replica["refs/heads/main"],
        main.trim(),
        "main keeps syncing"
    );
    assert_eq!(
        world.destination.lfs_objects("replicas", "widgets"),
        [small.clone()].into()
    );
    assert!(
        !in_cache(&world, &big),
        "nothing over the allowance is downloaded"
    );
    assert_eq!(world.destination.issues("replicas", "widgets").len(), 1);
    assert_eq!(authority(&world).as_deref(), Some("replicating"));

    // Reported every cycle of the month, never downloaded.
    let report = next_cycle(&world).await;
    assert_eq!(report.lfs_waiting, 1, "{report:?}");
    assert!(!in_cache(&world, &big));

    let report = next_month(&world).await;
    assert_eq!(
        (report.lfs_waiting, report.refs_pushed),
        (0, 1),
        "{report:?}"
    );
    assert!(refs(&world.replica()).contains_key("refs/heads/assets"));
    assert_eq!(
        world.destination.lfs_objects("replicas", "widgets"),
        [small, big].into()
    );
}

/// GIT-23: a branch whose pointer names an object its source can't serve waits, reported,
/// and is never pushed as pointers alone; what it was counted is given back.
#[tokio::test(flavor = "multi_thread")]
async fn a_ref_whose_lfs_object_the_source_lacks_waits() {
    let world = World::new().await;
    world.run_once().await;
    commit_dangling_pointer(&world, "broken");

    let report = next_cycle(&world).await;
    assert_eq!(
        (
            report.lfs_missing,
            report.lfs_waiting,
            report.lfs_downloaded
        ),
        (1, 0, 0),
        "{report:?}"
    );
    assert!(!refs(&world.replica()).contains_key("refs/heads/broken"));
    assert_eq!(lfs_spent(&world), 0);
    let report = next_cycle(&world).await;
    assert_eq!(report.lfs_missing, 1, "{report:?}");
}

/// GIT-A10 (part), GIT-29: with the allowance spent during provisioning, the labels and
/// issues land while the refs that need LFS objects and the final widening wait: the
/// replica stays `provisioning`, private as it was created under a public ceiling. The
/// next month it completes, widened last.
#[tokio::test(flavor = "multi_thread")]
async fn with_the_allowance_spent_during_provisioning_the_replica_stays_provisioning() {
    let mut world = World::with("ceiling = \"public\"").await;
    world.config.syncs.get_mut("main").unwrap().lfs_allowance = 0;
    commit_lfs(&world, "main", "model.bin", MODEL);
    world
        .source
        .create_label("acme", "widgets", "bug", "#d73a4a");
    world
        .source
        .open_issue("acme", "widgets", "ada", "An issue", Some("text"));

    let report = world.run_once().await;
    assert_eq!(
        (report.provisioned, report.lfs_waiting),
        (1, 1),
        "{report:?}"
    );
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert_eq!(authority(&world).as_deref(), Some("provisioning"));
    assert_eq!(replica.visibility, strait_sdk::model::Visibility::Private);
    assert_eq!(world.destination.labels("replicas", "widgets").len(), 1);
    assert_eq!(world.destination.issues("replicas", "widgets").len(), 1);
    let held = refs(&world.replica());
    assert!(!held.contains_key("refs/heads/main"), "{held:?}");
    assert!(held.contains_key("refs/heads/feature"), "other refs sync");
    assert!(held.contains_key("refs/strait/replica"));

    // Copies already written keep receiving source changes.
    world
        .source
        .open_issue("acme", "widgets", "ada", "Another", Some("text"));
    let report = next_cycle(&world).await;
    assert_eq!(report.lfs_waiting, 1, "{report:?}");
    assert_eq!(world.destination.issues("replicas", "widgets").len(), 2);
    assert_eq!(authority(&world).as_deref(), Some("provisioning"));

    world.config.syncs.get_mut("main").unwrap().lfs_allowance = 1 << 30;
    let report = next_month(&world).await;
    assert_eq!((report.lfs_waiting, report.widened), (0, 1), "{report:?}");
    assert_eq!(authority(&world).as_deref(), Some("replicating"));
    assert!(refs(&world.replica()).contains_key("refs/heads/main"));
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert_eq!(replica.visibility, strait_sdk::model::Visibility::Public);
}

/// GIT-A8 (part), GIT-24, ENG-67: `lfs = false` copies no LFS object, turns LFS off on the
/// replica, and pushes the pointers as plain files, a degradation logged once.
#[tokio::test(flavor = "multi_thread")]
async fn lfs_off_pushes_pointers_as_plain_files_and_logs_a_degradation() {
    let world = World::with("lfs = false").await;
    let oid = commit_lfs(&world, "main", "model.bin", MODEL);

    let report = world.run_once().await;
    assert_eq!((report.provisioned, report.failures), (1, 0), "{report:?}");
    assert_eq!(report.lfs_downloaded, 0);
    let main = sh(&world.dir.join("work"), "git rev-parse main");
    assert_eq!(refs(&world.replica())["refs/heads/main"], main.trim());
    let pointer = sh(&world.replica(), "git show main:model.bin");
    assert!(pointer.contains(&oid), "the pointer, as a plain file");
    assert!(
        world
            .destination
            .lfs_objects("replicas", "widgets")
            .is_empty()
    );
    assert!(!world.cache().join("lfs/objects").exists());
    assert_eq!(lfs_requests(&world.source, Method::GET), 0);
    assert!(
        world
            .destination
            .get("replicas", "widgets")
            .unwrap()
            .lfs_off
    );
    assert_eq!(lfs_degraded(&world), 1);

    commit_lfs(&world, "main", "other.bin", b"other\n");
    let report = next_cycle(&world).await;
    assert_eq!(report.refs_pushed, 1, "{report:?}");
    assert_eq!(
        lfs_degraded(&world),
        1,
        "logged once, as the replica was created"
    );
}

/// The `degraded` entries the sync log holds for replicas' LFS pointers.
fn lfs_degraded(world: &World) -> usize {
    world
        .log()
        .into_iter()
        .filter(|logged| {
            logged.entry.kind == Kind::Degraded && logged.entry.field.as_deref() == Some("lfs")
        })
        .count()
}

/// ADR 0010, GIT-24: a replica an earlier release created took no LFS objects, and keeps
/// its pointers as plain files: that is logged as a degradation, once, and nothing is
/// downloaded for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_an_earlier_release_created_reports_its_pointers_once() {
    let world = World::new().await;
    world.run_once().await;
    // As the migration leaves a replica an earlier release created.
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .execute("UPDATE authority SET lfs = 2", [])
        .unwrap();
    let oid = commit_lfs(&world, "main", "model.bin", MODEL);

    let report = next_cycle(&world).await;
    assert_eq!(
        (report.refs_pushed, report.lfs_downloaded),
        (1, 0),
        "{report:?}"
    );
    assert_eq!(lfs_degraded(&world), 1);
    let pointer = sh(&world.replica(), "git show main:model.bin");
    assert!(pointer.contains(&oid), "the pointer, as a plain file");
    assert_eq!(lfs_requests(&world.source, Method::GET), 0);
    next_cycle(&world).await;
    assert_eq!(lfs_degraded(&world), 1, "once");
}

/// GIT-22, GIT-23: a branch whose history takes more than a whole month's allowance lands
/// over several months: each downloads as much of its history as fits, oldest first.
#[tokio::test(flavor = "multi_thread")]
async fn a_ref_over_a_whole_months_allowance_lands_over_several() {
    let mut world = World::new().await;
    world.config.syncs.get_mut("main").unwrap().lfs_allowance = 100;
    let older = commit_lfs(&world, "main", "one.bin", &[b'1'; 60]);
    let newer = commit_lfs(&world, "main", "two.bin", &[b'2'; 60]);

    let report = world.run_once().await;
    assert_eq!(report.lfs_waiting, 1, "{report:?}");
    assert_eq!(
        (in_cache(&world, &older), in_cache(&world, &newer)),
        (true, false)
    );
    assert_eq!(lfs_spent(&world), 60);
    assert!(!refs(&world.replica()).contains_key("refs/heads/main"));

    let report = next_month(&world).await;
    assert_eq!(
        (report.lfs_waiting, report.lfs_downloaded),
        (0, 60),
        "{report:?}"
    );
    let main = sh(&world.dir.join("work"), "git rev-parse main");
    assert_eq!(refs(&world.replica())["refs/heads/main"], main.trim());
    assert_eq!(
        world.destination.lfs_objects("replicas", "widgets"),
        [older, newer].into()
    );
}

/// GIT-23: when the replica doesn't take the LFS objects a ref needs, that ref waits,
/// reported, and the refs that need none still go.
#[tokio::test(flavor = "multi_thread")]
async fn a_ref_whose_lfs_objects_the_replica_refuses_waits_and_the_others_go() {
    let world = World::new().await;
    world.run_once().await;
    world.destination.set_lfs_server(false);
    commit_lfs(&world, "assets", "big.bin", MODEL);
    let main = world.commit_on_source("three");

    let report = next_cycle(&world).await;
    assert_eq!(
        (report.lfs_missing, report.refs_pushed),
        (1, 1),
        "{report:?}"
    );
    let replica = refs(&world.replica());
    assert_eq!(replica["refs/heads/main"], main);
    assert!(!replica.contains_key("refs/heads/assets"), "{replica:?}");
}

/// GIT-A8 (part), GIT-24: a destination whose instance runs no LFS server doesn't
/// provision a repository with LFS objects, which it reports, unless the destination has
/// `lfs = false`.
#[tokio::test(flavor = "multi_thread")]
async fn a_destination_without_an_lfs_server_provisions_no_lfs_repository() {
    let world = World::new().await;
    world.destination.set_lfs_server(false);
    commit_lfs(&world, "main", "model.bin", MODEL);

    let report = world.run_once().await;
    assert_eq!(
        (report.provisioned, report.not_provisioned, report.failures),
        (0, 1, 0),
        "{report:?}"
    );
    assert!(world.destination.get("replicas", "widgets").is_none());
    assert_eq!(
        state(
            &world,
            "SELECT reason FROM not_provisioned WHERE repository = ?1"
        )
        .as_deref(),
        Some("no_lfs_server")
    );
    assert_eq!(
        lfs_requests(&world.source, Method::GET),
        0,
        "nothing downloaded"
    );

    let world = World::with("lfs = false").await;
    world.destination.set_lfs_server(false);
    commit_lfs(&world, "main", "model.bin", MODEL);
    let report = world.run_once().await;
    assert_eq!(
        (report.provisioned, report.not_provisioned),
        (1, 0),
        "{report:?}"
    );

    // A repository without LFS objects needs no LFS server.
    let world = World::new().await;
    world.destination.set_lfs_server(false);
    let report = world.run_once().await;
    assert_eq!(
        (report.provisioned, report.not_provisioned),
        (1, 0),
        "{report:?}"
    );
}

/// GIT-A2, GIT-5: with the cache deleted, the next pass refetches it and downloads every
/// LFS object again, against the allowance.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_cache_is_refetched_and_its_lfs_objects_counted_again() {
    let world = World::new().await;
    let oid = commit_lfs(&world, "main", "model.bin", MODEL);
    world.run_once().await;
    assert_eq!(lfs_spent(&world), MODEL.len() as i64);

    std::fs::remove_dir_all(world.cache()).unwrap();
    let report = next_cycle(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(report.lfs_downloaded, MODEL.len() as u64);
    assert!(in_cache(&world, &oid));
    assert_eq!(lfs_spent(&world), 2 * MODEL.len() as i64);
    assert_eq!(lfs_requests(&world.source, Method::GET), 2);
}
