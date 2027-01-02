// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A replica's visibility, from a fake-forge source to a fake-forge destination: the
//! source's, lowered to the destination's ceiling; created private and widened last, or at
//! its final visibility with signposting first; a narrowing written first, an archived
//! replica unarchived, narrowed and archived again; a failed narrowing halting the
//! repository; and an instance forcing private repositories downgrading the widening
//! capability once (ticket #14: ENG-60, ENG-61, GIT-30, FJ-18, ST-12; ENG-A16, CLI-A7,
//! FJ-A3, GIT-A10 and ST-A3 in part).

#[allow(dead_code)]
mod support;

use std::sync::{Arc, Mutex};

use jiff::SignedDuration;
use strait_engine::sync_log::{Kind, Logged};
use strait_fake_forge::Forge;
use strait_sdk::model::Visibility;
use support::World;

/// The replica's row in the sync state: its authority state, since when, why it is
/// stopped, the sync-log entry that halted it, and the visibility Strait gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    state: String,
    since: String,
    reason: Option<String>,
    halted_by: Option<i64>,
    visibility: String,
}

fn row(world: &World) -> Row {
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row(
            "SELECT state, since, reason, halted_by, visibility FROM authority
             WHERE repository = ?1",
            [world.origin("widgets").key],
            |row| {
                Ok(Row {
                    state: row.get(0)?,
                    since: row.get(1)?,
                    reason: row.get(2)?,
                    halted_by: row.get(3)?,
                    visibility: row.get(4)?,
                })
            },
        )
        .unwrap()
}

/// The capability rows the sync state holds: scope, capability, value, source and reason.
fn capabilities(world: &World) -> Vec<(String, String, String, String, String)> {
    let connection = rusqlite::Connection::open(world.dir.join("data/state.sqlite")).unwrap();
    let mut statement = connection
        .prepare("SELECT scope, capability, value, source, reason FROM capabilities")
        .unwrap();
    statement
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn replica_visibility(world: &World) -> Visibility {
    world
        .destination
        .get("replicas", "widgets")
        .unwrap()
        .visibility
}

/// The replica as the destination held it when each API request reached it, with the
/// request: its method and path, whether it was archived and its visibility.
type Seen = Arc<Mutex<Vec<(String, String, bool, Option<Visibility>)>>>;

fn watch(forge: &Forge) -> Seen {
    let seen: Seen = Arc::default();
    let (watched, into) = (forge.clone(), seen.clone());
    forge.on_api_request(move |method, path| {
        let replica = watched.get("replicas", "widgets");
        into.lock().unwrap().push((
            method.to_string(),
            path.to_string(),
            replica.as_ref().is_some_and(|replica| replica.archived),
            replica.map(|replica| replica.visibility),
        ));
    });
    seen
}

/// The edits of the replica the destination received, as the replica stood before each.
fn edits(seen: &Seen) -> Vec<(bool, Option<Visibility>)> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|(method, path, ..)| {
            method == "PATCH" && path == "/api/repositories/replicas/widgets"
        })
        .map(|(_, _, archived, visibility)| (*archived, *visibility))
        .collect()
}

/// The source makes acme's widgets private.
fn narrow_source(world: &World) {
    world
        .source
        .update_repository("acme", "widgets", |widgets| {
            widgets.visibility = Visibility::Private;
        });
}

/// GIT-28 step 7 (CLI-A7 part): under a `public` ceiling, a public source's replica is
/// created private, and widened only once everything else landed.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_is_created_private_and_widened_to_its_ceiling_last() {
    let world = World::with("ceiling = \"public\"").await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "One", Some("text"));
    let seen = watch(&world.destination);
    let report = world.run_once().await;
    assert_eq!(report.failures, 0);
    assert_eq!(report.widened, 1);
    assert_eq!(replica_visibility(&world), Visibility::Public);
    let row = row(&world);
    assert_eq!(
        (row.state.as_str(), row.visibility.as_str()),
        ("replicating", "public")
    );

    // Every request found the replica private, or not created yet: the widening was the
    // last one.
    let seen = seen.lock().unwrap().clone();
    assert!(
        seen.iter()
            .all(|(.., visibility)| *visibility != Some(Visibility::Public)),
        "{seen:#?}"
    );
    let (method, path, ..) = seen.last().unwrap();
    assert_eq!(
        (method.as_str(), path.as_str()),
        ("PATCH", "/api/repositories/replicas/widgets")
    );

    // Under the default ceiling, the same source's replica stays private, capped.
    let world = World::new().await;
    let report = world.run_once().await;
    assert_eq!((report.widened, report.capped), (0, 1));
    assert_eq!(replica_visibility(&world), Visibility::Private);
}

/// GIT-30, GIT-A10 and CLI-A7 (part): with `create_private` off, as on Codeberg, a public
/// replica is created public, and signposting is set before any of the source's refs is
/// pushed; nothing is widened.
#[tokio::test(flavor = "multi_thread")]
async fn without_create_private_a_replica_is_created_at_its_final_visibility_signposted_first() {
    let world = World::with(
        "ceiling = \"public\"\n[syncs.main.destinations.home.protections]\ncreate_private = false",
    )
    .await;
    let seen = watch(&world.destination);
    let report = world.run_once().await;
    assert_eq!((report.failures, report.widened), (0, 0));
    assert_eq!(replica_visibility(&world), Visibility::Public);

    // Created public: the settings found it so. Its source has no description and no
    // topics, and the create gave it its default branch: no other edit.
    assert_eq!(edits(&seen), [(false, Some(Visibility::Public))]);
    // The marker is pushed first, as ever (GIT-20), and carries none of the source's
    // content; the settings, the website among them, land before the refs.
    let requests: Vec<_> = world
        .destination
        .requests()
        .into_iter()
        .map(|request| (request.method.to_string(), request.path))
        .filter(|(method, path)| {
            method != "GET"
                && (path.contains("git-receive-pack")
                    || path == "/api/repositories/replicas/widgets"
                    || path.starts_with("/api/namespaces/replicas/repositories"))
        })
        .collect();
    let order: Vec<&str> = requests
        .iter()
        .map(|(method, path)| match (method.as_str(), path.as_str()) {
            ("POST", path) if path.starts_with("/api/namespaces") => "create",
            ("PATCH", _) => "settings",
            ("POST", path) if path.contains("git-receive-pack") => "push",
            _ => "other",
        })
        .collect();
    assert_eq!(order, ["create", "push", "settings", "push"]);
    let website = world
        .destination
        .get("replicas", "widgets")
        .unwrap()
        .website;
    assert!(website.is_some_and(|website| website.ends_with("/acme/widgets")));
}

/// The source archives acme's widgets, and the next cycle archives its replica (ENG-62).
async fn archive(world: &World) {
    world
        .source
        .update_repository("acme", "widgets", |widgets| widgets.archived = true);
    world.clock.advance(SignedDuration::from_mins(5));
    world.run_once().await;
    assert!(
        world
            .destination
            .get("replicas", "widgets")
            .unwrap()
            .archived
    );
}

/// ENG-A16 (part): the source goes private; the archived public replica is unarchived,
/// narrowed and archived again, before anything else is written to the destination.
#[tokio::test(flavor = "multi_thread")]
async fn an_archived_replica_is_unarchived_narrowed_and_archived_again_first() {
    let world = World::with("ceiling = \"public\"").await;
    world.run_once().await;
    assert_eq!(replica_visibility(&world), Visibility::Public);

    archive(&world).await;
    narrow_source(&world);
    world
        .source
        .open_issue("acme", "widgets", "ada", "After", Some("text"));
    world.clock.advance(SignedDuration::from_mins(5));
    let seen = watch(&world.destination);
    let report = world.run_once().await;
    assert_eq!(report.narrowed, 1);
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert!(replica.archived);
    assert_eq!(replica.visibility, Visibility::Private);
    assert_eq!(row(&world).visibility, "private");

    // Read, unarchived, narrowed, archived again, as the replica stood before each edit.
    assert_eq!(
        edits(&seen)[..3],
        [
            (true, Some(Visibility::Public)),
            (false, Some(Visibility::Public)),
            (false, Some(Visibility::Private)),
        ]
    );
    // Nothing reached the destination's API before the narrowing but its own reads.
    let seen = seen.lock().unwrap().clone();
    let first_edit = seen
        .iter()
        .position(|(method, ..)| method == "PATCH")
        .unwrap();
    assert!(
        seen[..first_edit]
            .iter()
            .all(|(method, ..)| method == "GET"),
        "{seen:#?}"
    );
}

/// ENG-A16 (part), ST-12: a narrowing the destination refuses halts the repository, with
/// the sync-log entry that caused it; nothing more is written to it, and its `since` stays.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_narrowing_halts_the_repository() {
    let world = World::with("ceiling = \"public\"").await;
    world.run_once().await;

    world.destination.refuse_visibility_changes(true);
    narrow_source(&world);
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(report.halted, 1);
    let halted = row(&world);
    assert_eq!(halted.state, "halted");
    let entry = world
        .log()
        .into_iter()
        .find(|logged| logged.entry.kind == Kind::Halted)
        .unwrap();
    assert_eq!(halted.halted_by, Some(entry.id));
    assert_eq!(entry.entry.origin, Some(world.origin("widgets")));
    assert_eq!(entry.entry.field.as_deref(), Some("visibility"));
    // The replica is looser than its source: only a person resolves it.
    assert_eq!(replica_visibility(&world), Visibility::Public);

    // Halted stays halted, from the same time, and nothing is written to it: the narrowing
    // it refused isn't asked for again.
    world
        .source
        .open_issue("acme", "widgets", "ada", "After", Some("text"));
    world.clock.advance(SignedDuration::from_mins(5));
    let seen = watch(&world.destination);
    let report = world.run_once().await;
    assert_eq!((report.halted, report.issues_created), (0, 0));
    assert_eq!(edits(&seen), []);
    assert_eq!(row(&world), halted);
    assert_eq!(
        world
            .log()
            .iter()
            .filter(|logged| logged.entry.kind == Kind::Halted)
            .count(),
        1
    );
}

/// A public replica whose repository a command GitLab ran halted (ENG-57), its row then.
async fn halted_by_a_command(selection: &str) -> (World, Row) {
    let world = World::with(&format!("ceiling = \"public\"\n{selection}")).await;
    world.run_once().await;
    assert_eq!(replica_visibility(&world), Visibility::Public);
    world.destination.set_commands(true);
    let source = &world.source;
    source.open_issue("acme", "widgets", "ada", "One", Some("/close"));
    world.clock.advance(SignedDuration::from_mins(5));
    assert_eq!(world.run_once().await.halted, 1);
    world.destination.set_commands(false);
    let halted = row(&world);
    assert_eq!(
        (halted.state.as_str(), halted.visibility.as_str()),
        ("halted", "public")
    );
    (world, halted)
}

/// ENG-61, ENG-27: a halted replica is made private as any other once its source is, whatever
/// the selection says of it now, and stays halted: nothing else is written to it, and it isn't
/// widened again.
#[tokio::test(flavor = "multi_thread")]
async fn a_halted_replica_is_narrowed_and_stays_halted() {
    for selection in ["", "include = [{ visibility = \"public\" }]"] {
        let (world, halted) = halted_by_a_command(selection).await;
        narrow_source(&world);
        world
            .source
            .open_issue("acme", "widgets", "ada", "Private now", Some("secret"));
        world.commit_on_source("private-now");
        let refs = support::refs(&world.replica());
        let seen = watch(&world.destination);
        world.clock.advance(SignedDuration::from_mins(5));
        let report = world.run_once().await;
        assert_eq!((report.narrowed, report.halted), (1, 0), "{report:?}");
        assert_eq!((report.stopped, report.failures), (0, 0), "{report:?}");
        assert_eq!(replica_visibility(&world), Visibility::Private);
        let written: Vec<_> = {
            let seen = seen.lock().unwrap();
            let written = seen.iter().filter(|(method, ..)| method != "GET");
            written.cloned().collect()
        };
        assert_eq!(written.len(), 1, "the narrowing alone: {written:?}");
        assert_eq!(support::refs(&world.replica()), refs);
        let narrowed = Row {
            visibility: "private".into(),
            ..halted.clone()
        };
        assert_eq!(row(&world), narrowed);

        world
            .source
            .update_repository("acme", "widgets", |widgets| {
                widgets.visibility = Visibility::Public;
            });
        let seen = watch(&world.destination);
        world.clock.advance(SignedDuration::from_mins(5));
        let report = world.run_once().await;
        assert_eq!((report.widened, edits(&seen)), (0, vec![]), "{report:?}");
        assert_eq!(row(&world), narrowed);
    }
}

/// ENG-61: a halted replica that is archived is unarchived, narrowed and archived again.
#[tokio::test(flavor = "multi_thread")]
async fn a_halted_archived_replica_is_narrowed_and_archived_again() {
    let (world, _) = halted_by_a_command("").await;
    // By hand: Strait writes no archive to a halted replica.
    world
        .destination
        .update_repository("replicas", "widgets", |widgets| widgets.archived = true);
    narrow_source(&world);
    let seen = watch(&world.destination);
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.narrowed, report.failures), (1, 0), "{report:?}");
    let public = Some(Visibility::Public);
    assert_eq!(
        edits(&seen),
        [
            (true, public),
            (false, public),
            (false, Some(Visibility::Private))
        ]
    );
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert!(replica.archived);
    assert_eq!(replica.visibility, Visibility::Private);
    assert_eq!(row(&world).state, "halted");
}

/// ENG-61: a halted replica's narrowing that failed for now is written again; one refused is
/// logged once and waits for a person, until the source narrows anew.
#[tokio::test(flavor = "multi_thread")]
async fn a_halted_replica_s_failed_narrowing_is_tried_again_and_a_refused_one_is_not() {
    let (world, halted) = halted_by_a_command("").await;
    narrow_source(&world);
    let failing = world.destination.clone();
    world.destination.on_api_request(move |method, path| {
        if method == "PATCH" && path == "/api/repositories/replicas/widgets" {
            failing.answer_api([strait_fake_forge::Answer::Unavailable(503)]);
        }
    });
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.narrowed, report.halted), (0, 0), "{report:?}");
    assert!(report.failures > 0, "{report:?}");

    world.destination.refuse_visibility_changes(true);
    for asked in [1, 0, 0] {
        let seen = watch(&world.destination);
        world.clock.advance(SignedDuration::from_mins(5));
        let report = world.run_once().await;
        assert_eq!((report.narrowed, report.halted), (0, 0), "{report:?}");
        assert_eq!(edits(&seen).len(), asked);
    }
    assert_eq!(row(&world), halted, "from what halted it first");
    let log = world.log();
    let looser = |logged: &&Logged| {
        logged.entry.kind == Kind::Halted && logged.entry.field.as_deref() == Some("visibility")
    };
    assert_eq!(log.iter().filter(looser).count(), 1);
    assert_eq!(replica_visibility(&world), Visibility::Public);

    // The source opens, then goes private again: another narrowing, which it takes.
    world
        .source
        .update_repository("acme", "widgets", |widgets| {
            widgets.visibility = Visibility::Public;
        });
    world.clock.advance(SignedDuration::from_mins(5));
    world.run_once().await;
    world.destination.refuse_visibility_changes(false);
    narrow_source(&world);
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(report.narrowed, 1, "{report:?}");
    assert_eq!(replica_visibility(&world), Visibility::Private);
    assert_eq!(row(&world).state, "halted");
}

/// FJ-A3 (part): an instance forcing private repositories keeps a widened replica private;
/// the widening capability is downgraded for the instance once, and never asked again.
#[tokio::test(flavor = "multi_thread")]
async fn a_widening_the_destination_drops_downgrades_the_capability_once() {
    let world = World::with("ceiling = \"public\"").await;
    world.destination.force_private(true);
    let report = world.run_once().await;
    assert_eq!((report.failures, report.widened, report.capped), (0, 0, 1));
    assert_eq!(replica_visibility(&world), Visibility::Private);
    let row_after = row(&world);
    assert_eq!(
        (row_after.state.as_str(), row_after.visibility.as_str()),
        ("replicating", "private")
    );
    let downgraded = vec![(
        "beta".to_string(),
        "repository.visibility".to_string(),
        "downgraded".to_string(),
        "outcome".to_string(),
        "dropped".to_string(),
    )];
    assert_eq!(capabilities(&world), downgraded);
    let entries = |world: &World| {
        world
            .log()
            .into_iter()
            .filter(|logged| logged.entry.kind == Kind::Capability)
            .map(|logged| (logged.entry.scope, logged.entry.field))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        entries(&world),
        [(Some("beta".into()), Some("repository.visibility".into()))]
    );

    // The next cycle asks for no widening, and records nothing again.
    world.clock.advance(SignedDuration::from_mins(5));
    let seen = watch(&world.destination);
    world.run_once().await;
    assert!(edits(&seen).is_empty(), "{:?}", edits(&seen));
    assert_eq!(capabilities(&world), downgraded);
    assert_eq!(entries(&world).len(), 1);
}

/// FJ-A3 (part): a public create the instance made private is the same downgrade.
#[tokio::test(flavor = "multi_thread")]
async fn a_public_create_the_destination_keeps_private_downgrades_the_capability() {
    let world = World::with(
        "ceiling = \"public\"\n[syncs.main.destinations.home.protections]\ncreate_private = false",
    )
    .await;
    world.destination.force_private(true);
    let report = world.run_once().await;
    assert_eq!((report.failures, report.capped), (0, 1));
    assert_eq!(replica_visibility(&world), Visibility::Private);
    assert_eq!(row(&world).visibility, "private");
    assert_eq!(capabilities(&world).len(), 1);
}

/// ENG-61, ENG-7: a narrowing the destination failed to take, here a `503`, is written
/// again next cycle, and until it lands nothing else of its repository reaches the replica,
/// which is looser than its source meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_reaches_a_replica_whose_narrowing_waits() {
    let world = World::with("ceiling = \"public\"").await;
    world.run_once().await;

    narrow_source(&world);
    world
        .source
        .open_issue("acme", "widgets", "ada", "Private now", Some("secret"));
    let before = world.commit_on_source("private-now");
    let failing = world.destination.clone();
    world.destination.on_api_request(move |method, path| {
        if method == "PATCH" && path == "/api/repositories/replicas/widgets" {
            failing.answer_api([strait_fake_forge::Answer::Unavailable(503)]);
        }
    });
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.narrowed, report.halted), (0, 0));
    assert!(report.failures > 0);
    assert_eq!(replica_visibility(&world), Visibility::Public);
    assert_eq!(
        report.issues_created, 0,
        "no issue reaches the public replica"
    );
    let main = support::refs(&world.replica())["refs/heads/main"].clone();
    assert_ne!(main, before, "no commit reaches the public replica");
    assert_eq!(row(&world).state, "replicating");

    world.destination.on_api_request(|_, _| {});
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.narrowed, report.issues_created), (1, 1));
    assert_eq!(replica_visibility(&world), Visibility::Private);
    assert_eq!(support::refs(&world.replica())["refs/heads/main"], before);
}

/// Every edit of the replica from the `n`th on, counted from one, meets a `503` instead of
/// being applied, after `before` ran on the destination: what a lost answer or a failed
/// edit looks like.
fn fail_edit(
    world: &World,
    n: usize,
    before: impl Fn(&Forge) + Send + Sync + 'static,
) -> Arc<std::sync::atomic::AtomicUsize> {
    let (forge, count) = (
        world.destination.clone(),
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    );
    let counted = count.clone();
    world.destination.on_api_request(move |method, path| {
        if method == "PATCH" && path == "/api/repositories/replicas/widgets" {
            let seen = counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            if seen >= n {
                before(&forge);
                forge.answer_api([strait_fake_forge::Answer::Unavailable(503)]);
            }
        }
    });
    count
}

/// A private create the destination made public gets nothing of its source's before a
/// narrowing makes it private (ENG-61, FJ-18).
#[tokio::test(flavor = "multi_thread")]
async fn a_private_create_made_public_gets_nothing_before_it_is_narrowed() {
    let world = World::new().await;
    world.destination.force_public(true);
    world
        .source
        .open_issue("acme", "widgets", "ada", "One", Some("text"));
    let report = world.run_once().await;
    assert_eq!(report.provisioned, 1);
    assert_eq!(replica_visibility(&world), Visibility::Public);
    let created = row(&world);
    assert_eq!(
        (created.state.as_str(), created.visibility.as_str()),
        ("provisioning", "public")
    );
    assert!(
        support::refs(&world.replica()).is_empty(),
        "nothing is pushed"
    );
    assert_eq!(report.issues_created, 0);

    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.narrowed, report.issues_created), (1, 1));
    assert_eq!(replica_visibility(&world), Visibility::Private);
    assert_eq!(row(&world).state, "replicating");
}

/// A widening whose answer was lost may have landed: the replica is taken as public until
/// a read says otherwise, so a source gone private meanwhile narrows it before anything
/// else reaches it (ENG-61).
#[tokio::test(flavor = "multi_thread")]
async fn a_widening_whose_answer_was_lost_is_narrowed_when_the_source_goes_private() {
    let world = World::with("ceiling = \"public\"").await;
    // The settings are the first edit, the widening the second: it lands, and its answer
    // is lost.
    fail_edit(&world, 2, |forge| {
        forge.update_repository("replicas", "widgets", |replica| {
            replica.visibility = Visibility::Public;
        });
    });
    let report = world.run_once().await;
    assert_eq!(report.widened, 0);
    assert!(report.failures > 0);
    assert_eq!(replica_visibility(&world), Visibility::Public);

    world.destination.on_api_request(|_, _| {});
    narrow_source(&world);
    world
        .source
        .open_issue("acme", "widgets", "ada", "Private now", Some("secret"));
    world.clock.advance(SignedDuration::from_mins(5));
    let seen = watch(&world.destination);
    let report = world.run_once().await;
    assert_eq!(report.narrowed, 1);
    assert_eq!(replica_visibility(&world), Visibility::Private);
    // The issue came after the narrowing.
    let seen = seen.lock().unwrap().clone();
    let narrowing = seen
        .iter()
        .position(|(method, ..)| method == "PATCH")
        .unwrap();
    assert!(
        seen[..narrowing]
            .iter()
            .all(|(_, path, ..)| !path.ends_with("/issues")),
        "{seen:#?}"
    );
    assert_eq!(report.issues_created, 1);
}

/// ENG-61: an archive the narrowing couldn't restore is restored on the next cycle, even
/// though the replica's visibility is right by then.
#[tokio::test(flavor = "multi_thread")]
async fn an_archive_the_narrowing_couldnt_restore_is_restored_next_cycle() {
    let world = World::with("ceiling = \"public\"").await;
    world.run_once().await;
    archive(&world).await;
    narrow_source(&world);
    world
        .source
        .open_issue("acme", "widgets", "ada", "Private now", Some("secret"));
    // Unarchived and narrowed; archiving it again fails, and nothing else reaches the
    // replica while it is unarchived.
    fail_edit(&world, 3, |_| {});
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.narrowed, report.issues_created), (1, 0));
    assert!(report.failures > 0);
    let replica = || world.destination.get("replicas", "widgets").unwrap();
    assert_eq!(
        (replica().archived, replica().visibility),
        (false, Visibility::Private)
    );

    world.destination.on_api_request(|_, _| {});
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(
        (replica().archived, replica().visibility),
        (true, Visibility::Private)
    );
    assert_eq!(report.issues_created, 1);
}

/// ENG-57, ENG-61: a narrowing under way when the replica's queue halts it leaves it halted,
/// whether it lands, is refused or finds the replica lost: only a person resumes it, from
/// what halted it first (ST-12).
#[tokio::test(flavor = "multi_thread")]
async fn a_narrowing_does_not_undo_a_halt_found_meanwhile() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Narrowing {
        Lands,
        Refused,
        Lost,
    }
    for narrowing in [Narrowing::Lands, Narrowing::Refused, Narrowing::Lost] {
        let world =
            World::with("ceiling = \"public\"\ninclude = [{ visibility = \"public\" }]").await;
        world.run_once().await;
        assert_eq!(replica_visibility(&world), Visibility::Public);
        let state = world.dir.join("data/state.sqlite");
        let destination = world.destination.clone();
        world.destination.on_api_request(move |method, _| {
            if *method == http::Method::PATCH {
                // What a queue that still runs does once a command ran in a copy.
                rusqlite::Connection::open(&state)
                    .unwrap()
                    .execute("UPDATE authority SET state = 'halted', halted_by = 41", [])
                    .unwrap();
                if narrowing == Narrowing::Lost {
                    destination.set_access("replicas", "widgets", false);
                }
            }
        });
        let refused = narrowing == Narrowing::Refused;
        world.destination.refuse_visibility_changes(refused);
        narrow_source(&world);
        world.clock.advance(SignedDuration::from_mins(5));
        let report = world.run_once().await;
        assert_eq!((report.stopped, report.disconnected), (0, 0), "{report:?}");
        assert_eq!(report.halted, 0, "its queue counted it: {report:?}");
        let halted = row(&world);
        assert_eq!(
            (halted.state.as_str(), halted.halted_by),
            ("halted", Some(41)),
            "{narrowing:?}"
        );
        // The log still says that the replica is looser than its source.
        let log = world.log();
        let looser = |logged: &&Logged| logged.entry.field.as_deref() == Some("visibility");
        assert_eq!(log.iter().filter(looser).count(), usize::from(refused));
    }
}

/// ENG-61: a replica Strait lost access to, whose source went private and left the
/// selection meanwhile, is narrowed once it can be read again, then stopped.
#[tokio::test(flavor = "multi_thread")]
async fn a_disconnected_replica_is_narrowed_once_readable_again() {
    let world = World::with("ceiling = \"public\"\ninclude = [{ visibility = \"public\" }]").await;
    world.run_once().await;
    assert_eq!(replica_visibility(&world), Visibility::Public);
    // Strait lost access to it: its state says so, as an access check left it (ENG-32).
    world.destination.set_access("replicas", "widgets", false);
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .execute("UPDATE authority SET state = 'disconnected'", [])
        .unwrap();
    world.clock.advance(SignedDuration::from_mins(5));
    world.run_once().await;
    assert_eq!(row(&world).state, "disconnected");

    narrow_source(&world);
    world.destination.set_access("replicas", "widgets", true);
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.narrowed, report.stopped), (1, 1));
    assert_eq!(replica_visibility(&world), Visibility::Private);
    assert_eq!(row(&world).state, "stopped");
}

/// GIT-28: a replica is widened only once its source's reads landed, its labels' among
/// them: one whose read failed holds the widening back.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_is_widened_only_once_its_sources_reads_landed() {
    let world = World::with("ceiling = \"public\"").await;
    world
        .source
        .create_label("acme", "widgets", "bug", "ff0000");
    let (source, failed) = (
        world.source.clone(),
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
    );
    world.source.on_api_request(move |method, path| {
        if method == "GET"
            && path == "/api/repositories/acme/widgets/labels"
            && !failed.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            source.answer_api([strait_fake_forge::Answer::Unavailable(503)]);
        }
    });
    let report = world.run_once().await;
    assert_eq!((report.widened, report.labels_created), (0, 0));
    assert_eq!(replica_visibility(&world), Visibility::Private);

    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.labels_created, report.widened), (1, 1));
    assert_eq!(replica_visibility(&world), Visibility::Public);
}

/// GIT-26: a `replicating` replica past the size limit falls behind, and is widened with its
/// source all the same: its refs hold back the widening of a provisioning one alone (GIT-28).
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_whose_refs_fall_behind_is_widened_with_its_source() {
    let world = World::with("ceiling = \"public\"").await;
    narrow_source(&world);
    world.run_once().await;
    let before = row(&world);
    assert_eq!(
        (before.state.as_str(), before.visibility.as_str()),
        ("replicating", "private")
    );

    world.commit_on_source("more");
    world.destination.set_repository_size_limit(Some(1));
    world
        .source
        .update_repository("acme", "widgets", |widgets| {
            widgets.visibility = Visibility::Public;
        });
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!((report.refs_behind, report.widened), (1, 1), "{report:?}");
    assert_eq!(replica_visibility(&world), Visibility::Public);
    assert_eq!(row(&world).state, "replicating");
}
