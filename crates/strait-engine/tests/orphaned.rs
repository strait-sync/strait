// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Orphaned replicas, from a fake-forge source to a fake-forge destination: a source
//! repository deleted or transferred out, confirmed by a read of it, makes its replica
//! `orphaned`, and nothing more is written to it but signposting, archiving on entry an
//! opt-in; the same id coming back within 90 days recovers it from its cursors, and a
//! repository that comes back with another id is a creation; after 90 days the replica is
//! narrowed to private, the visibility its source last had recorded, and it waits for
//! `replica keep` or `replica delete`, which nothing else takes (ticket #16: ENG-63, ENG-64,
//! CLI-22; ENG-A16, CLI-A6 and CLI-A9 in part).

#[allow(dead_code)]
mod support;

use jiff::SignedDuration;
use strait_engine::Error;
use strait_engine::address::AddressError;
use strait_engine::purge::Selector;
use strait_sdk::model::Visibility;
use support::World;

/// A replica's authority state, the reason recorded with it, its location and the
/// visibility its source last had, as the state holds them.
#[derive(Debug, PartialEq, Eq)]
struct Held {
    state: String,
    reason: Option<String>,
    location: Option<String>,
    source_visibility: Option<String>,
}

fn held(world: &World, origin: &str) -> Held {
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row(
            "SELECT state, reason, location, source_visibility FROM authority
             WHERE repository = ?1",
            [origin],
            |row| {
                Ok(Held {
                    state: row.get(0)?,
                    reason: row.get(1)?,
                    location: row.get(2)?,
                    source_visibility: row.get(3)?,
                })
            },
        )
        .unwrap()
}

/// The next cycle, `after` on.
async fn cycle_after(world: &World, after: SignedDuration) -> strait_engine::Report {
    world.clock.advance(after);
    world.run_once().await
}

async fn next_cycle(world: &World) -> strait_engine::Report {
    cycle_after(world, SignedDuration::from_mins(5)).await
}

const DAY: SignedDuration = SignedDuration::from_hours(24);

/// How many requests the destination received that change something.
fn writes(world: &World) -> usize {
    world
        .destination
        .requests()
        .iter()
        .filter(|request| request.method != http::Method::GET)
        .count()
}

/// ENG-A16 (part): a deleted source goes `orphaned` within the cycle that sees it, its
/// replica kept as it is, and nothing more is written to it.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_source_goes_orphaned_and_its_replica_is_kept_as_it_is() {
    let world = World::new().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "First", Some("body"));
    world.run_once().await;
    let origin = world.origin("widgets").key;
    let before = world.destination.get("replicas", "widgets").unwrap();
    world.source.delete("acme", "widgets");

    let written = writes(&world);
    let report = next_cycle(&world).await;
    assert_eq!((report.orphaned, report.failures), (1, 0), "{report:?}");
    let state = held(&world, &origin);
    assert_eq!(
        (
            state.state.as_str(),
            state.reason.as_deref(),
            state.location
        ),
        ("orphaned", Some("deleted"), None)
    );
    // Signposting stays at the source's old address: a deletion has no new one.
    assert_eq!(world.destination.get("replicas", "widgets"), Some(before));
    assert_eq!(writes(&world), written, "nothing is written to it");

    let report = next_cycle(&world).await;
    assert_eq!((report.orphaned, report.failures), (0, 0), "{report:?}");
    assert_eq!(writes(&world), written);
}

/// ENG-63: a transfer out goes `orphaned` with its new location, which signposting names.
#[tokio::test(flavor = "multi_thread")]
async fn a_transfer_out_goes_orphaned_and_signposting_names_its_new_location() {
    let world = World::new().await;
    world.source.organization("elsewhere");
    world.run_once().await;
    let origin = world.origin("widgets").key;
    world.source.transfer("acme", "widgets", "elsewhere");

    let report = next_cycle(&world).await;
    assert_eq!((report.orphaned, report.failures), (1, 0), "{report:?}");
    let state = held(&world, &origin);
    assert_eq!(
        (
            state.state.as_str(),
            state.reason.as_deref(),
            state.location.as_deref()
        ),
        ("orphaned", Some("transferred"), Some("elsewhere/widgets"))
    );
    let website = world
        .destination
        .get("replicas", "widgets")
        .unwrap()
        .website
        .unwrap();
    assert!(website.ends_with("/elsewhere/widgets"), "{website}");

    // Written once.
    let written = writes(&world);
    next_cycle(&world).await;
    assert_eq!(writes(&world), written);
}

/// ENG-63, ENG-67: an orphan's signposting lands on its replica where someone renamed it on
/// the destination, and never on the repository that took the path it was recorded at.
#[tokio::test(flavor = "multi_thread")]
async fn an_orphans_signposting_finds_its_replica_renamed_on_the_destination() {
    let world = World::new().await;
    world.source.organization("elsewhere");
    world.run_once().await;
    world.destination.rename("replicas", "widgets", "gears");
    world.destination.repository("replicas", "widgets");
    let other = world.destination.get("replicas", "widgets").unwrap();
    world.source.transfer("acme", "widgets", "elsewhere");

    let report = next_cycle(&world).await;
    assert_eq!((report.orphaned, report.failures), (1, 0), "{report:?}");
    let website = world
        .destination
        .get("replicas", "gears")
        .unwrap()
        .website
        .unwrap();
    assert!(website.ends_with("/elsewhere/widgets"), "{website}");
    assert_eq!(world.destination.get("replicas", "widgets"), Some(other));

    // Written once.
    let written = writes(&world);
    next_cycle(&world).await;
    assert_eq!(writes(&world), written);
}

/// ENG-63: so do the unarchiving an archived orphan's signposting needs, and its archiving
/// again.
#[tokio::test(flavor = "multi_thread")]
async fn an_archived_orphan_renamed_on_the_destination_is_signposted_there() {
    let world = World::new().await;
    world.source.organization("elsewhere");
    world.run_once().await;
    world
        .source
        .update_repository("acme", "widgets", |widgets| widgets.archived = true);
    next_cycle(&world).await;
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert!(replica.archived);
    world.destination.rename("replicas", "widgets", "gears");
    world.destination.repository("replicas", "widgets");
    let other = world.destination.get("replicas", "widgets").unwrap();
    world.source.transfer("acme", "widgets", "elsewhere");

    let report = next_cycle(&world).await;
    let gears = world.destination.get("replicas", "gears").unwrap();
    let website = gears.website.unwrap();
    assert!(website.ends_with("/elsewhere/widgets"), "{website}");
    assert!(gears.archived);
    assert_eq!(world.destination.get("replicas", "widgets"), Some(other));
    assert_eq!((report.orphaned, report.failures), (1, 0), "{report:?}");
}

/// ENG-A16 (part): the same id coming back within 90 days recovers the replica by itself,
/// its reads resuming from its own cursors, and signposting points back at the source.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_within_90_days_recovers_the_replica_from_its_cursors() {
    let world = World::new().await;
    world.source.organization("elsewhere");
    world
        .source
        .open_issue("acme", "widgets", "ada", "First", Some("body"));
    world.run_once().await;
    let origin = world.origin("widgets").key;
    world.source.transfer("acme", "widgets", "elsewhere");
    next_cycle(&world).await;
    assert_eq!(held(&world, &origin).state, "orphaned");

    // Out for 60 days, edited meanwhile, then back in.
    world.clock.advance(DAY * 60);
    world.source.edit_issue("elsewhere", "widgets", 1, |issue| {
        issue.title = "Edited".into()
    });
    world.source.transfer("elsewhere", "widgets", "acme");
    let seen = world.source.requests().len();
    world.push(&format!(
        "git checkout -q main && echo three > f && git commit -qam three && git push -q {} main",
        world.source.path("acme", "widgets").display()
    ));

    let report = next_cycle(&world).await;
    assert_eq!((report.recovered, report.failures), (1, 0), "{report:?}");
    assert_eq!(held(&world, &origin).state, "replicating");
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert!(
        replica
            .website
            .as_deref()
            .is_some_and(|website| website.ends_with("/acme/widgets")),
        "{:?}",
        replica.website
    );
    let issues = world.destination.issues("replicas", "widgets");
    assert_eq!(issues[0].title, "Edited");
    let source = support::refs(&world.source.path("acme", "widgets"));
    let replicated = support::refs(&world.replica());
    assert_eq!(
        replicated.get("refs/heads/main"),
        source.get("refs/heads/main")
    );
    // The issues were read from the cursor the state kept, never from scratch.
    let listings: Vec<String> = world.source.requests()[seen..]
        .iter()
        .map(|request| request.path.clone())
        .filter(|path| path.starts_with("/api/repositories/acme/widgets/issues?"))
        .collect();
    assert!(!listings.is_empty());
    assert!(
        listings.iter().all(|path| path.contains("since=")),
        "{listings:?}"
    );
}

/// GIT-28: a recovered replica is provisioned again, and none of its copies is rendered again
/// before its settings and its signposting landed.
#[tokio::test(flavor = "multi_thread")]
async fn a_recovered_replica_s_copies_wait_for_its_settings() {
    let world = World::new().await;
    world.source.organization("elsewhere");
    world
        .source
        .open_issue("acme", "widgets", "ada", "First", None);
    world.run_once().await;
    let origin = world.origin("widgets").key;
    world.source.transfer("acme", "widgets", "elsewhere");
    next_cycle(&world).await;
    world.source.transfer("elsewhere", "widgets", "acme");
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .execute(
            "UPDATE copies SET rendering_version = 0, written_fingerprint = 'older'",
            [],
        )
        .unwrap();
    world
        .destination
        .edit_issue("replicas", "widgets", 1, |issue| {
            issue.body = Some("Older".into());
        });
    let body = |world: &World| {
        world.destination.issues("replicas", "widgets")[0]
            .body
            .clone()
    };

    world.destination.refuse_writes(503, |method, path, _| {
        method == http::Method::PATCH && path == "/api/repositories/replicas/widgets"
    });
    next_cycle(&world).await;
    assert_eq!(held(&world, &origin).state, "provisioning");
    assert_eq!(body(&world).as_deref(), Some("Older"));

    world.destination.accept_writes();
    let report = next_cycle(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(held(&world, &origin).state, "replicating");
    assert_ne!(body(&world).as_deref(), Some("Older"));
}

/// ENG-63: archiving on entry is an opt-in, and a recovery unarchives.
#[tokio::test(flavor = "multi_thread")]
async fn archive_orphaned_archives_on_entry_and_a_recovery_unarchives() {
    let world = World::with("archive_orphaned = true").await;
    world.run_once().await;
    world.source.delete("acme", "widgets");
    let report = next_cycle(&world).await;
    assert_eq!((report.orphaned, report.failures), (1, 0), "{report:?}");
    assert!(
        world
            .destination
            .get("replicas", "widgets")
            .unwrap()
            .archived
    );

    world.source.restore("acme", "widgets");
    let report = cycle_after(&world, DAY).await;
    assert_eq!((report.recovered, report.failures), (1, 0), "{report:?}");
    assert!(
        !world
            .destination
            .get("replicas", "widgets")
            .unwrap()
            .archived
    );
}

/// ENG-63: with signposting off, an orphaned replica takes no write at all, a transfer's
/// included: its other settings stay as they are.
#[tokio::test(flavor = "multi_thread")]
async fn with_signposting_off_a_transfer_out_writes_nothing() {
    let world = World::with("protections = { signposting = false }").await;
    world.source.organization("elsewhere");
    world.run_once().await;
    let origin = world.origin("widgets").key;
    let written = writes(&world);
    world.source.transfer("acme", "widgets", "elsewhere");

    let report = next_cycle(&world).await;
    assert_eq!((report.orphaned, report.failures), (1, 0), "{report:?}");
    assert_eq!(held(&world, &origin).state, "orphaned");
    assert_eq!(writes(&world), written, "nothing is written to it");
    next_cycle(&world).await;
    assert_eq!(writes(&world), written);
}

/// ENG-61: a narrowing goes before any other write of its cycle, an orphan's signposting
/// included; and a transfer out with `archive_orphaned` on still signposts its archived
/// replica, which stays archived.
#[tokio::test(flavor = "multi_thread")]
async fn a_narrowing_goes_before_an_orphans_signposting() {
    let world = World::with("ceiling = \"public\"\narchive_orphaned = true").await;
    world.source.organization("elsewhere");
    world.source.repository("acme", "gadgets");
    world.run_once().await;
    let asked = world.destination.requests().len();
    world.source.transfer("acme", "widgets", "elsewhere");
    world
        .source
        .update_repository("acme", "gadgets", |repository| {
            repository.visibility = Visibility::Private
        });

    let report = next_cycle(&world).await;
    assert_eq!((report.orphaned, report.failures), (1, 0), "{report:?}");
    let first_write = |path: &str| {
        world.destination.requests()[asked..]
            .iter()
            .position(|request| request.method != http::Method::GET && request.path == path)
            .unwrap_or_else(|| panic!("no write to {path}"))
    };
    assert!(
        first_write("/api/repositories/replicas/gadgets")
            < first_write("/api/repositories/replicas/widgets"),
        "the narrowing first"
    );
    let widgets = world.destination.get("replicas", "widgets").unwrap();
    assert!(widgets.archived);
    let website = widgets.website.unwrap();
    assert!(website.ends_with("/elsewhere/widgets"), "{website}");
}

/// ENG-63: an archive an orphaned replica still owes is restored, its source back in the
/// sweep past the window included.
#[tokio::test(flavor = "multi_thread")]
async fn an_owed_archive_is_restored_with_the_source_back_past_the_window() {
    let world = World::new().await;
    world.run_once().await;
    let origin = world.origin("widgets").key;
    world.source.delete("acme", "widgets");
    next_cycle(&world).await;
    cycle_after(&world, DAY * 91).await;
    world.source.restore("acme", "widgets");
    next_cycle(&world).await;
    assert_eq!(held(&world, &origin).state, "orphaned");

    // A stop between an unarchive and the archive after it left the archive owed.
    world
        .destination
        .update_repository("replicas", "widgets", |repository| {
            repository.archived = false
        });
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .execute(
            "UPDATE authority SET rearchive = 1, archived = 0 WHERE repository = ?1",
            [&origin],
        )
        .unwrap();
    let report = next_cycle(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert!(
        world
            .destination
            .get("replicas", "widgets")
            .unwrap()
            .archived
    );
}

/// ENG-A16 (part): after 90 days an orphaned replica is narrowed to private, the visibility
/// its source last had recorded; it waits for a person, and the same id coming back no
/// longer recovers it.
#[tokio::test(flavor = "multi_thread")]
async fn after_90_days_an_orphaned_replica_is_narrowed_and_waits_for_a_person() {
    let world = World::with("ceiling = \"public\"").await;
    world.run_once().await;
    let origin = world.origin("widgets").key;
    let visibility = || {
        world
            .destination
            .get("replicas", "widgets")
            .unwrap()
            .visibility
    };
    assert_eq!(visibility(), Visibility::Public);
    world.source.delete("acme", "widgets");
    next_cycle(&world).await;

    let report = cycle_after(&world, DAY * 89).await;
    assert_eq!(report.narrowed, 0, "{report:?}");
    assert_eq!(visibility(), Visibility::Public);

    let report = cycle_after(&world, DAY * 2).await;
    assert_eq!((report.narrowed, report.failures), (1, 0), "{report:?}");
    assert_eq!(visibility(), Visibility::Private);
    let state = held(&world, &origin);
    assert_eq!(
        (state.state.as_str(), state.source_visibility.as_deref()),
        ("orphaned", Some("public"))
    );

    // Past the window, a restore waits for the person too, and nothing is read for it.
    world.source.restore("acme", "widgets");
    let asked = world.source.requests().len();
    let report = next_cycle(&world).await;
    assert_eq!((report.recovered, report.narrowed), (0, 0), "{report:?}");
    assert_eq!(held(&world, &origin).state, "orphaned");
    assert_eq!(visibility(), Visibility::Private);
    let read: Vec<String> = world.source.requests()[asked..]
        .iter()
        .map(|request| request.path.clone())
        .filter(|path| path.contains("/acme/widgets/"))
        .collect();
    assert!(read.is_empty(), "{read:?}");
}

/// ENG-A16 (part): a narrowing the destination refuses is reported, and tried again.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_narrowing_of_an_orphaned_replica_is_reported_and_tried_again() {
    let world = World::with("ceiling = \"public\"").await;
    world.run_once().await;
    let origin = world.origin("widgets").key;
    world.source.delete("acme", "widgets");
    next_cycle(&world).await;
    world.destination.refuse_visibility_changes(true);

    let report = cycle_after(&world, DAY * 91).await;
    assert_eq!((report.narrowed, report.failures), (0, 1), "{report:?}");
    assert_eq!(held(&world, &origin).state, "orphaned");

    world.destination.refuse_visibility_changes(false);
    let report = next_cycle(&world).await;
    assert_eq!((report.narrowed, report.failures), (1, 0), "{report:?}");
}

/// CLI-A9 (part): `replica keep` on a replicating repository is refused, naming why, and
/// so is `replica delete`; neither changes anything.
#[tokio::test(flavor = "multi_thread")]
async fn a_decision_on_a_replicating_repository_is_refused_naming_why() {
    let world = World::new().await;
    world.run_once().await;
    let origin = world.origin("widgets").key;
    for refused in [
        world.keep("acme/widgets", "home").await.map(|_| ()),
        world.plan_delete("acme/widgets", "home").await.map(|_| ()),
    ] {
        match refused {
            Err(Error::Usage(why)) => assert!(why.contains("replicating"), "{why}"),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(held(&world, &origin).state, "replicating");
    // A destination the configuration doesn't have is a usage error too.
    assert!(matches!(
        world.keep("acme/widgets", "elsewhere").await,
        Err(Error::Usage(_))
    ));
}

/// ENG-63: `replica keep` moves an orphaned replica to `stopped`; nothing is written to it
/// after, and it isn't widened again.
#[tokio::test(flavor = "multi_thread")]
async fn replica_keep_moves_an_orphaned_replica_to_stopped() {
    let world = World::with("ceiling = \"public\"").await;
    world.run_once().await;
    let origin = world.origin("widgets").key;
    world.source.delete("acme", "widgets");
    next_cycle(&world).await;
    cycle_after(&world, DAY * 91).await;

    let kept = world.keep("acme/widgets", "home").await.unwrap();
    assert_eq!(kept.replica, "replicas/widgets");
    assert_eq!(kept.state, "orphaned");
    assert_eq!(kept.source_visibility, Some(Visibility::Public));
    let state = held(&world, &origin);
    assert_eq!(
        (state.state.as_str(), state.reason.as_deref()),
        ("stopped", Some("kept"))
    );
    let written = writes(&world);
    next_cycle(&world).await;
    assert_eq!(writes(&world), written);
    assert_eq!(
        world
            .destination
            .get("replicas", "widgets")
            .unwrap()
            .visibility,
        Visibility::Private
    );
    // Kept already: nobody waits for a decision any more, a deletion included.
    for refused in [
        world.keep("acme/widgets", "home").await.map(|_| ()),
        world.plan_delete("acme/widgets", "home").await.map(|_| ()),
    ] {
        match refused {
            Err(Error::Usage(why)) => assert!(why.contains("kept"), "{why}"),
            other => panic!("{other:?}"),
        }
    }
}

/// A replica's key is a key on the instance it was created on: a destination the
/// configuration now points at another instance is refused a delete, and nothing is
/// deleted there.
#[tokio::test(flavor = "multi_thread")]
async fn a_delete_on_another_instance_than_the_replicas_is_refused() {
    let world = World::new().await;
    world.run_once().await;
    world.source.delete("acme", "widgets");
    next_cycle(&world).await;
    let plan = world.plan_delete("acme/widgets", "home").await.unwrap();
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .execute(
            "UPDATE copies SET copy_instance = 'gamma' WHERE kind = 'repository'",
            [],
        )
        .unwrap();

    for refused in [
        world.plan_delete("acme/widgets", "home").await.map(|_| ()),
        world.delete(&plan).await,
    ] {
        match refused {
            Err(Error::Usage(why)) => assert!(why.contains("gamma"), "{why}"),
            other => panic!("{other:?}"),
        }
    }
    assert!(world.destination.get("replicas", "widgets").is_some());
}

/// CLI-A9 (part): `replica delete` lists what it would delete and deletes nothing by
/// itself; deleting deletes the replica and forgets its state.
#[tokio::test(flavor = "multi_thread")]
async fn replica_delete_lists_the_replica_then_deletes_it_and_forgets_it() {
    let world = World::new().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "First", Some("body"));
    world.run_once().await;
    world.source.delete("acme", "widgets");
    next_cycle(&world).await;

    let plan = world.plan_delete("acme/widgets", "home").await.unwrap();
    assert_eq!(plan.replica, "replicas/widgets");
    assert!(plan.url.ends_with("/replicas/widgets"), "{}", plan.url);
    assert_eq!(plan.state, "orphaned");
    assert_eq!(plan.issues, 1);
    assert_eq!(plan.source_visibility, Some(Visibility::Public)); // the source's, not the replica's
    assert!(world.destination.get("replicas", "widgets").is_some());

    world.delete(&plan).await.unwrap();
    assert!(world.destination.get("replicas", "widgets").is_none());
    // Forgotten: the name resolves no more, and the next cycle writes nothing.
    assert!(matches!(
        world.plan_delete("acme/widgets", "home").await,
        Err(Error::Address(AddressError::Unknown(_)))
    ));
    let written = writes(&world);
    let report = next_cycle(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(writes(&world), written);
}

/// FJ-6: a destination that refuses the delete keeps the replica and its state, and says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_delete_keeps_the_replica_and_its_state() {
    let world = World::new().await;
    world.run_once().await;
    let origin = world.origin("widgets").key;
    world.source.delete("acme", "widgets");
    next_cycle(&world).await;
    world.destination.set_owner("replicas", "strait-bot", false);

    let plan = world.plan_delete("acme/widgets", "home").await.unwrap();
    assert!(matches!(
        world.delete(&plan).await,
        Err(Error::Connector(_))
    ));
    assert!(world.destination.get("replicas", "widgets").is_some());
    assert_eq!(held(&world, &origin).state, "orphaned");
}

/// ENG-64, CLI-A6 (part): a repository created under the name of its orphaned predecessor is
/// a creation, the old replica staying `orphaned`; a command naming it is refused with both
/// listed, `id:<n>` reaches each, and once the old replica is deleted the new one takes its
/// path.
#[tokio::test(flavor = "multi_thread")]
async fn a_repository_recreated_under_an_orphaned_name_is_a_creation_and_ambiguous() {
    let world = World::new().await;
    world.run_once().await;
    let old = world.origin("widgets").key;
    world.source.delete("acme", "widgets");
    next_cycle(&world).await;
    world.source.repository("acme", "widgets");
    let new = world.origin("widgets").key;
    assert_ne!(old, new);

    // The replica's path is the predecessor's: the new one waits for the decision.
    let report = next_cycle(&world).await;
    assert_eq!(report.not_provisioned, 1, "{report:?}");
    assert_eq!(held(&world, &old).state, "orphaned");

    match world.plan_delete("acme/widgets", "home").await {
        Err(Error::Address(AddressError::Ambiguous { candidates, .. })) => {
            let mut ids: Vec<String> = candidates.into_iter().map(|c| c.origin.key).collect();
            ids.sort();
            let mut expected = vec![old.clone(), new.clone()];
            expected.sort();
            assert_eq!(ids, expected);
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        world
            .plan_purge("acme/widgets", &Selector::Ref("main".into()))
            .await,
        Err(Error::Address(AddressError::Ambiguous { .. }))
    ));
    let purge = world
        .plan_purge(&format!("id:{new}"), &Selector::Ref("main".into()))
        .await
        .unwrap();
    assert_eq!(purge.repository.origin.key, new);

    let plan = world
        .plan_delete(&format!("id:{old}"), "home")
        .await
        .unwrap();
    assert_eq!(plan.repository.origin.key, old);
    world.delete(&plan).await.unwrap();
    let report = next_cycle(&world).await;
    assert_eq!((report.provisioned, report.failures), (1, 0), "{report:?}");
    assert!(world.destination.get("replicas", "widgets").is_some());
    assert_eq!(held(&world, &new).state, "replicating");
}
