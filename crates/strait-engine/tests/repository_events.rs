// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Repository events reaching the replica within one cycle, from a fake-forge source to a
//! fake-forge destination: a source rename renames the replica by its id, and a taken new
//! path keeps the old one, degraded; a name the destination refuses is derived, never onto
//! another source repository's name, and an override wins; archiving finishes the pending
//! writes then archives, unarchiving goes first; a batch on an archived replica unarchives
//! once and archives once, and replays to an archived replica after a crash; a new default
//! branch is pushed before it becomes the default; description and topics are copied, a
//! refused topic degraded (ticket #15: ENG-25, ENG-62, ENG-66, GIT-15, FJ-16, FJ-17, FJ-19;
//! ENG-A7, ENG-A16, FJ-A3 and GIT-A4 in part).

#[allow(dead_code)]
mod support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use jiff::SignedDuration;
use strait_engine::sync_log::Kind;
use strait_fake_forge::{Forge, PushFault};
use support::{World, sh};

/// Each API request the destination received: its method and path, and whether the replica
/// of acme's widgets, wherever it is, was archived as it arrived.
type Seen = Arc<Mutex<Vec<(String, String, bool)>>>;

fn watch(forge: &Forge, replica: &'static str) -> Seen {
    let seen: Seen = Arc::default();
    let (watched, into) = (forge.clone(), seen.clone());
    forge.on_api_request(move |method, path| {
        let archived = watched
            .get("replicas", replica)
            .is_some_and(|replica| replica.archived);
        into.lock()
            .unwrap()
            .push((method.to_string(), path.to_string(), archived));
    });
    seen
}

/// The edits of the replica the destination received: whether it was archived before each.
fn edits(seen: &Seen, replica: &str) -> Vec<bool> {
    let path = format!("/api/repositories/replicas/{replica}");
    seen.lock()
        .unwrap()
        .iter()
        .filter(|(method, at, _)| method == "PATCH" && *at == path)
        .map(|(_, _, archived)| *archived)
        .collect()
}

/// The position of the first request `matches` picks.
fn first(seen: &Seen, matches: impl Fn(&str, &str) -> bool) -> usize {
    let seen = seen.lock().unwrap();
    seen.iter()
        .position(|(method, path, _)| matches(method, path))
        .unwrap_or_else(|| panic!("no such request in {seen:#?}"))
}

/// The sync-log entries that degraded a field of an object.
fn degraded(world: &World) -> Vec<(String, String)> {
    world
        .log()
        .into_iter()
        .filter(|logged| logged.entry.kind == Kind::Degraded)
        .map(|logged| {
            (
                logged.entry.origin.unwrap().key,
                logged.entry.field.unwrap_or_default(),
            )
        })
        .collect()
}

fn state(world: &World, origin: &str) -> String {
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row(
            "SELECT state FROM authority WHERE repository = ?1",
            [origin],
            |row| row.get(0),
        )
        .unwrap()
}

/// The source archives acme's widgets, or unarchives it.
fn archive_source(world: &World, archived: bool) {
    world
        .source
        .update_repository("acme", "widgets", |widgets| widgets.archived = archived);
}

/// The next cycle, five minutes on.
async fn next_cycle(world: &World) -> strait_engine::Report {
    world.clock.advance(SignedDuration::from_mins(5));
    world.run_once().await
}

/// ENG-62, FJ-A3 (part): a source rename renames the replica by its id, within the cycle
/// that saw it, and its signposting names the new source path; the next cycle renames
/// nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_source_rename_renames_the_replica_by_its_id() {
    let world = World::new().await;
    world.run_once().await;
    let id = world.destination.get("replicas", "widgets").unwrap().id;
    world.source.rename("acme", "widgets", "sprockets");

    let report = next_cycle(&world).await;
    assert_eq!((report.renamed, report.failures), (1, 0), "{report:?}");
    assert!(world.destination.get("replicas", "widgets").is_none());
    let replica = world.destination.get("replicas", "sprockets").unwrap();
    assert_eq!(replica.id, id, "the same repository, renamed");
    assert!(
        replica
            .website
            .as_deref()
            .is_some_and(|website| website.ends_with("/acme/sprockets")),
        "{:?}",
        replica.website
    );
    assert!(degraded(&world).is_empty(), "{:?}", degraded(&world));

    let seen = watch(&world.destination, "sprockets");
    let report = next_cycle(&world).await;
    assert_eq!((report.renamed, report.failures), (0, 0));
    assert!(edits(&seen, "sprockets").is_empty(), "{seen:#?}");
}

/// ENG-A16 (part): a rename whose new path is taken keeps the old path, degraded once, and
/// the replica stays `replicating`.
#[tokio::test(flavor = "multi_thread")]
async fn a_rename_onto_a_taken_path_keeps_the_old_one_degraded() {
    let world = World::new().await;
    world.run_once().await;
    let origin = world.origin("widgets").key;
    let id = world.destination.get("replicas", "widgets").unwrap().id;
    world.destination.repository("replicas", "sprockets");
    world.source.rename("acme", "widgets", "sprockets");

    let report = next_cycle(&world).await;
    assert_eq!(report.renamed, 0);
    assert_eq!(world.destination.get("replicas", "widgets").unwrap().id, id);
    assert_ne!(
        world.destination.get("replicas", "sprockets").unwrap().id,
        id
    );
    assert_eq!(degraded(&world), [(origin.clone(), "path".to_string())]);
    assert_eq!(state(&world, &origin), "replicating");

    // Derivation runs on a source rename only: the next cycle tries nothing again.
    let seen = watch(&world.destination, "widgets");
    let report = next_cycle(&world).await;
    assert_eq!(report.failures, 0);
    assert_eq!(degraded(&world).len(), 1);
    assert!(edits(&seen, "widgets").is_empty(), "{seen:#?}");
}

/// The destination goes down at the `n`th edit of `replicas/<name>`, before serving it.
fn down_at_edit(world: &World, name: &'static str, n: usize) {
    let count = Arc::new(Mutex::new(0));
    let forge = world.destination.clone();
    world.destination.on_api_request(move |method, path| {
        if method == "PATCH" && path == format!("/api/repositories/replicas/{name}") {
            let mut count = count.lock().unwrap();
            *count += 1;
            if *count == n {
                forge.set_down(true);
            }
        }
    });
}

/// The destination back up, and watched no more.
fn back_up(world: &World) {
    world.destination.on_api_request(|_, _| {});
    world.destination.set_down(false);
}

/// ENG-62: a rename whose signposting wasn't written, then the source renamed back: the
/// replica follows it back, and its signposting names the source's name all along.
#[tokio::test(flavor = "multi_thread")]
async fn a_rename_back_before_the_signposting_landed_is_followed() {
    let world = World::new().await;
    world.run_once().await;
    let id = world.destination.get("replicas", "widgets").unwrap().id;
    world.source.rename("acme", "widgets", "sprockets");
    // The rename is the first edit; the signposting, the next, fails.
    down_at_edit(&world, "sprockets", 1);
    let report = next_cycle(&world).await;
    assert_eq!(report.renamed, 1, "{report:?}");
    assert!(report.failures > 0, "{report:?}");
    back_up(&world);

    world.source.rename("acme", "sprockets", "widgets");
    let report = next_cycle(&world).await;
    assert_eq!((report.renamed, report.failures), (1, 0), "{report:?}");
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert_eq!(replica.id, id);
    assert!(
        replica
            .website
            .as_deref()
            .is_some_and(|website| website.ends_with("/acme/widgets")),
        "{:?}",
        replica.website
    );
}

/// ENG-A16 (part): a rename onto a taken path is degraded once, even when the
/// signposting after it fails and is written the next cycle.
#[tokio::test(flavor = "multi_thread")]
async fn a_kept_path_is_degraded_once_across_a_signposting_retry() {
    let world = World::new().await;
    world.run_once().await;
    world.destination.repository("replicas", "sprockets");
    world.source.rename("acme", "widgets", "sprockets");
    // The refused rename is the first edit; the signposting, the second, fails.
    down_at_edit(&world, "widgets", 2);
    let report = next_cycle(&world).await;
    assert!(report.failures > 0, "{report:?}");
    assert_eq!(degraded(&world).len(), 1);
    back_up(&world);

    let report = next_cycle(&world).await;
    assert_eq!((report.renamed, report.failures), (0, 0), "{report:?}");
    assert_eq!(degraded(&world).len(), 1, "{:?}", degraded(&world));
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert!(
        replica
            .website
            .as_deref()
            .is_some_and(|website| website.ends_with("/acme/sprockets")),
        "{:?}",
        replica.website
    );
}

/// ENG-66: an override whose path is taken is only warned of, a source rename with it
/// included: no `path` degraded.
#[tokio::test(flavor = "multi_thread")]
async fn a_taken_override_is_never_degraded() {
    let world = World::with(r#"paths = { "acme/sprockets" = "gizmos" }"#).await;
    world.run_once().await;
    world.destination.repository("replicas", "gizmos");
    world.source.rename("acme", "widgets", "sprockets");
    let report = next_cycle(&world).await;
    assert_eq!(report.renamed, 0, "{report:?}");
    assert!(world.destination.get("replicas", "widgets").is_some());
    assert!(degraded(&world).is_empty(), "{:?}", degraded(&world));
}

/// FJ-A3, ENG-66 (part): a name the destination refuses is provisioned at the path its
/// connector derives, degraded; a derived path never takes another source repository's
/// name, and that repository is then not provisioned.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_name_is_derived_and_never_onto_another_source_repositorys_name() {
    let world = World::new().await;
    world.source.repository("acme", "docs.git");
    world.source.repository("acme", "tools.git");
    world.source.repository("acme", "tools-git");
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(report.not_provisioned, 1);
    let docs = world.origin("docs.git").key;
    assert!(world.destination.get("replicas", "docs-git").is_some());
    assert!(
        degraded(&world).contains(&(docs.clone(), "path".to_string())),
        "{:?}",
        degraded(&world)
    );
    // An empty repository, its default branch never pushed, is provisioned all the same.
    assert_eq!(state(&world, &docs), "replicating");
    // `tools-git` keeps its own name, which `tools.git` doesn't take.
    let tools = world.destination.get("replicas", "tools-git").unwrap();
    assert_eq!(
        world.origin("tools-git").key,
        state_copy_key(&world, &tools.id.to_string())
    );
}

/// The source repository whose replica has the key `copy_key`.
fn state_copy_key(world: &World, copy_key: &str) -> String {
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row(
            "SELECT key FROM copies WHERE kind = 'repository' AND copy_key = ?1",
            [copy_key],
            |row| row.get(0),
        )
        .unwrap()
}

/// ENG-66: a per-repository override always wins, by full name, at provisioning and once
/// changed; it is no derived path, and isn't degraded.
#[tokio::test(flavor = "multi_thread")]
async fn a_path_override_wins() {
    let world = World::with(r#"paths = { "acme/widgets" = "gizmos" }"#).await;
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert!(world.destination.get("replicas", "widgets").is_none());
    assert!(world.destination.get("replicas", "gizmos").is_some());
    assert!(degraded(&world).is_empty(), "{:?}", degraded(&world));
}

/// ENG-62: an archived source has its pending writes finished, then its replica archived,
/// within one cycle; while it stays archived, nothing changes.
#[tokio::test(flavor = "multi_thread")]
async fn archiving_finishes_the_pending_writes_then_archives() {
    let world = World::new().await;
    world.run_once().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "Last", Some("before archiving"));
    archive_source(&world, true);
    let seen = watch(&world.destination, "widgets");

    let report = next_cycle(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!((report.issues_created, report.archived), (1, 1));
    assert!(
        world
            .destination
            .get("replicas", "widgets")
            .unwrap()
            .archived
    );
    let issue = first(&seen, |method, path| {
        method == "POST" && path.ends_with("/issues")
    });
    let archive = first(&seen, |method, path| {
        method == "PATCH" && path == "/api/repositories/replicas/widgets"
    });
    assert!(issue < archive, "{seen:#?}");
    assert_eq!(edits(&seen, "widgets"), [false]);
    let origin = world.origin("widgets").key;
    assert_eq!(state(&world, &origin), "replicating");

    let seen = watch(&world.destination, "widgets");
    let report = next_cycle(&world).await;
    assert_eq!((report.failures, report.archived), (0, 0));
    assert!(edits(&seen, "widgets").is_empty(), "{seen:#?}");
}

/// ENG-62, GIT-13: a branch someone moves again while Strait restores it is a pending write:
/// the replica is archived once the next cycle restored it.
#[tokio::test(flavor = "multi_thread")]
async fn archiving_waits_for_a_branch_moved_while_it_is_restored() {
    let world = World::new().await;
    world.run_once().await;
    world.drift("main", "native");
    sh(
        &world.replica(),
        "cat > hooks/post-receive <<'HOOK'
#!/bin/sh
grep -q refs/strait/overwritten/ || exit 0
git update-ref refs/heads/main refs/heads/feature
rm hooks/post-receive
HOOK
         chmod +x hooks/post-receive",
    );
    world.commit_on_source("last");
    archive_source(&world, true);
    let report = world.run_once().await;
    assert_eq!((report.failures, report.archived), (1, 0), "{report:?}");

    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.corrections, report.archived), (1, 1), "{report:?}");
}

/// ENG-62: a replica isn't archived while a write it is owed failed: the next cycle
/// finishes it, then archives.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_is_archived_only_once_nothing_is_pending() {
    let world = World::new().await;
    world.run_once().await;
    world.commit_on_source("last");
    archive_source(&world, true);
    world
        .destination
        .fail_pushes("replicas", "widgets", [PushFault::Before]);

    let report = next_cycle(&world).await;
    assert_eq!((report.failures, report.archived), (1, 0), "{report:?}");
    let replica = || world.destination.get("replicas", "widgets").unwrap();
    assert!(!replica().archived, "a push is still owed");

    let seen = watch(&world.destination, "widgets");
    let report = next_cycle(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!((report.refs_pushed, report.archived), (1, 1), "{report:?}");
    assert!(replica().archived);
    assert_eq!(
        edits(&seen, "widgets"),
        [false],
        "archived once, after the push"
    );
}

/// ENG-62: a ref push the destination refuses, by no hook, is tried again each cycle, and
/// the replica isn't archived before it lands.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_ref_push_keeps_the_replica_from_its_first_archive() {
    let world = World::new().await;
    let widgets = world.source.path("acme", "widgets").display().to_string();
    world.push(&format!("git push -q {widgets} main:old"));
    world.run_once().await;
    world.push(&format!("git push -q {widgets} :old"));
    archive_source(&world, true);
    support::sh(&world.replica(), "git config receive.denyDeletes true");

    let report = next_cycle(&world).await;
    assert_eq!((report.refs_refused, report.archived), (1, 0), "{report:?}");
    let replica = || world.destination.get("replicas", "widgets").unwrap();
    assert!(!replica().archived, "a refused push is still owed");

    support::sh(&world.replica(), "git config --unset receive.denyDeletes");
    let report = next_cycle(&world).await;
    assert_eq!((report.refs_deleted, report.archived), (1, 1), "{report:?}");
    assert!(replica().archived);
}

/// GIT-33, ENG-62: a ref a hook refuses waits for a trigger, and holds back no archive. The
/// push that tries it again unarchives the replica and archives it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_ref_a_hook_refuses_doesnt_keep_the_replica_from_its_first_archive() {
    use std::os::unix::fs::PermissionsExt;
    let world = World::new().await;
    world.run_once().await;
    let tip = world.commit_on_source("last");
    archive_source(&world, true);
    let hook = world.replica().join("hooks/pre-receive");
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

    let report = next_cycle(&world).await;
    assert_eq!((report.refs_refused, report.archived), (1, 1), "{report:?}");
    let replica = || world.destination.get("replicas", "widgets").unwrap();
    assert!(replica().archived);

    std::fs::remove_file(&hook).unwrap();
    let seen = watch(&world.destination, "widgets");
    world.clock.advance(jiff::SignedDuration::from_hours(24));
    let report = world.run_once().await;
    assert_eq!((report.refs_pushed, report.failures), (1, 0), "{report:?}");
    assert_eq!(support::refs(&world.replica())["refs/heads/main"], tip);
    assert!(replica().archived);
    assert_eq!(edits(&seen, "widgets"), [true, false]);
}

/// ENG-62: an unarchived source has its replica unarchived first, then the writes.
#[tokio::test(flavor = "multi_thread")]
async fn unarchiving_goes_first() {
    let world = World::new().await;
    archive_source(&world, true);
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert!(
        world
            .destination
            .get("replicas", "widgets")
            .unwrap()
            .archived
    );

    archive_source(&world, false);
    world
        .source
        .open_issue("acme", "widgets", "ada", "Back", Some("after unarchiving"));
    let seen = watch(&world.destination, "widgets");
    let report = next_cycle(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!((report.unarchived, report.issues_created), (1, 1));
    assert!(
        !world
            .destination
            .get("replicas", "widgets")
            .unwrap()
            .archived
    );
    assert_eq!(
        edits(&seen, "widgets"),
        [true],
        "one unarchive, and no archive"
    );
    let unarchive = first(&seen, |method, _| method == "PATCH");
    let issue = first(&seen, |method, path| {
        method == "POST" && path.ends_with("/issues")
    });
    assert!(unarchive < issue, "{seen:#?}");
}

/// ENG-A7 (part): changes that reach an archived source go to its archived replica as one
/// batch: unarchived once, written, archived once.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_on_an_archived_replica_unarchives_once_and_archives_once() {
    let world = World::new().await;
    archive_source(&world, true);
    world.run_once().await;
    assert!(
        world
            .destination
            .get("replicas", "widgets")
            .unwrap()
            .archived
    );

    for title in ["One", "Two"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, Some("late"));
    }
    let tip = world.commit_on_source("three");
    let seen = watch(&world.destination, "widgets");
    let report = next_cycle(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!((report.issues_created, report.refs_pushed), (2, 1));
    assert_eq!(edits(&seen, "widgets"), [true, false], "{seen:#?}");
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert!(replica.archived);
    assert_eq!(support::refs(&world.replica())["refs/heads/main"], tip);
    // Nothing more to write: the next cycle leaves the archive alone.
    let seen = watch(&world.destination, "widgets");
    next_cycle(&world).await;
    assert!(edits(&seen, "widgets").is_empty(), "{seen:#?}");
}

/// ENG-A7 (part): a crash after the unarchive leaves the replica unarchived; the next
/// cycle replays the batch to an archived replica.
#[tokio::test(flavor = "multi_thread")]
async fn a_crash_after_the_unarchive_replays_to_an_archived_replica() {
    let world = World::new().await;
    archive_source(&world, true);
    world.run_once().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "Late", Some("after archiving"));
    // The destination goes down once the unarchive landed: nothing after it does.
    let unarchived = Arc::new(AtomicBool::new(false));
    let (forge, flag) = (world.destination.clone(), unarchived.clone());
    world.destination.on_api_request(move |method, path| {
        if flag.load(Ordering::SeqCst) {
            forge.set_down(true);
        } else if method == "PATCH" && path == "/api/repositories/replicas/widgets" {
            flag.store(true, Ordering::SeqCst);
        }
    });
    let report = next_cycle(&world).await;
    assert!(report.failures > 0);
    assert!(unarchived.load(Ordering::SeqCst));
    assert!(
        !world
            .destination
            .get("replicas", "widgets")
            .unwrap()
            .archived
    );
    assert!(world.destination.issues("replicas", "widgets").is_empty());

    world.destination.on_api_request(|_, _| {});
    world.destination.set_down(false);
    let report = next_cycle(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert!(
        world
            .destination
            .get("replicas", "widgets")
            .unwrap()
            .archived
    );
    assert_eq!(world.destination.issues("replicas", "widgets").len(), 1);
}

/// ENG-25: a crash after the unarchive, then the source gone from the sweep: the next
/// cycle archives the replica again all the same.
#[tokio::test(flavor = "multi_thread")]
async fn an_archive_owed_is_restored_when_the_source_has_vanished() {
    let world = World::new().await;
    archive_source(&world, true);
    world.run_once().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "Late", Some("after archiving"));
    let unarchived = Arc::new(AtomicBool::new(false));
    let (forge, flag) = (world.destination.clone(), unarchived.clone());
    world.destination.on_api_request(move |method, path| {
        if flag.load(Ordering::SeqCst) {
            forge.set_down(true);
        } else if method == "PATCH" && path == "/api/repositories/replicas/widgets" {
            flag.store(true, Ordering::SeqCst);
        }
    });
    next_cycle(&world).await;
    let replica = || world.destination.get("replicas", "widgets").unwrap();
    assert!(!replica().archived);

    world.destination.on_api_request(|_, _| {});
    world.destination.set_down(false);
    world.source.delete("acme", "widgets");
    next_cycle(&world).await;
    assert!(replica().archived, "the archive the batch owed is restored");
}

/// GIT-A4 (part): a new default branch exists on the replica before it becomes the
/// replica's default, within one cycle.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_default_branch_is_pushed_before_it_becomes_the_default() {
    let world = World::new().await;
    world.run_once().await;
    world.push(&format!(
        "git checkout -qb trunk main && git push -q {widgets} trunk && git checkout -q main",
        widgets = world.source.path("acme", "widgets").display()
    ));
    world
        .source
        .update_repository("acme", "widgets", |widgets| {
            widgets.default_branch = Some("trunk".into());
        });
    let report = next_cycle(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert_eq!(replica.default_branch.as_deref(), Some("trunk"));
    assert!(support::refs(&world.replica()).contains_key("refs/heads/trunk"));
}

/// FJ-19 (part): the source's description and topics are copied; a topic the destination
/// refuses is degraded, once, and the others are written.
#[tokio::test(flavor = "multi_thread")]
async fn description_and_topics_are_copied_and_a_refused_topic_is_degraded() {
    let world = World::new().await;
    world
        .source
        .update_repository("acme", "widgets", |widgets| {
            widgets.description = Some("Widgets, synced.".into());
            widgets.topics = vec![
                "rust".into(),
                "a-topic-longer-than-the-destination-takes".into(),
                "sync".into(),
            ];
        });
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert_eq!(replica.description.as_deref(), Some("Widgets, synced."));
    assert_eq!(replica.topics, ["rust", "sync"]);
    let origin = world.origin("widgets").key;
    assert_eq!(degraded(&world), [(origin, "topics".to_string())]);

    // Unchanged, they aren't written again.
    let seen = watch(&world.destination, "widgets");
    next_cycle(&world).await;
    assert!(edits(&seen, "widgets").is_empty(), "{seen:#?}");
    assert_eq!(degraded(&world).len(), 1);

    world
        .source
        .update_repository("acme", "widgets", |widgets| {
            widgets.description = None;
        });
    next_cycle(&world).await;
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert_eq!(replica.description, None);
}
