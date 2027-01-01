// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Two syncs of one source namespace, each with a position of its own: what one couldn't read
//! yet is found again, whatever the other read (ticket #113: ENG-10, ENG-19).

#[allow(dead_code)]
mod support;

use jiff::SignedDuration;
use strait_engine::{Daemon, Report, Stop};
use strait_sdk::model::RelationKind;
use support::{TO_VERSION_32, World, registry};

const CYCLE: SignedDuration = SignedDuration::from_mins(5);
const HOUR: SignedDuration = SignedDuration::from_hours(1);

/// The repository each sync of [`two_syncs`] copies, in the order the syncs run.
const COPIED: [&str; 2] = ["widgets", "gadgets"];

/// Two syncs of `acme`: the first copies `widgets` and the second `gadgets`, each of which has
/// issues `First` and `Second`, copied already.
async fn two_syncs() -> World {
    let world = World::with(
        r#"include = [{ name = "widgets" }]

        [syncs.second]
        source = { credential = "ada", org = "acme" }

        [syncs.second.destinations.home]
        credential = "bot"
        org = "replicas"
        include = [{ name = "gadgets" }]"#,
    )
    .await;
    world.source.repository("acme", "gadgets");
    for repository in COPIED {
        for title in ["First", "Second"] {
            world
                .source
                .open_issue("acme", repository, "ada", title, None);
        }
    }
    after(&world, CYCLE).await;
    for repository in COPIED {
        assert_eq!(world.destination.issues("replicas", repository).len(), 2);
    }
    world
}

async fn after(world: &World, time: SignedDuration) -> Report {
    world.clock.advance(time);
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    report
}

/// A change to a repository's first issue, and whether its copy shows it.
type Change = (fn(&World, &str), fn(&World, &str) -> bool);

/// An edit, which a sweep finds, and a relation, which the probe alone does.
const CHANGES: [Change; 2] = [(edit, edited), (relate, related)];

/// Each of the changes, to the repository of either sync.
fn cases() -> impl Iterator<Item = (&'static str, Change)> {
    COPIED
        .into_iter()
        .flat_map(|repository| CHANGES.map(|change| (repository, change)))
}

fn edit(world: &World, repository: &str) {
    let source = &world.source;
    source.edit_issue("acme", repository, 1, |issue| issue.title = "Edited".into());
}

fn edited(world: &World, repository: &str) -> bool {
    world.destination.issues("replicas", repository)[0].title == "Edited"
}

fn relate(world: &World, repository: &str) {
    let (first, second) = (("acme", repository, 1), ("acme", repository, 2));
    world.source.relate(RelationKind::Blocks, first, second);
}

fn related(world: &World, repository: &str) -> bool {
    let copies = world.destination.issues("replicas", repository);
    let body = copies[0].body.as_deref().unwrap();
    body.lines().any(|line| line == "Blocks #2")
}

/// Has the source unable to serve a repository's issues, or able again: both, since either end
/// of a relation shows it for the two.
fn set_unreadable(world: &World, repository: &str, unreadable: bool) {
    for number in [1, 2] {
        world
            .source
            .set_issue_unreadable("acme", repository, number, unreadable);
    }
}

/// ENG-10, ENG-19: what one sync couldn't read is read by its next run, which has nothing in
/// memory, though every read of the other landed.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_one_sync_could_not_read_is_copied_by_its_next_run() {
    for (repository, (change, shown)) in cases() {
        let world = two_syncs().await;
        change(&world, repository);
        set_unreadable(&world, repository, true);
        world.clock.advance(HOUR);
        world.run_once().await;
        assert!(!shown(&world, repository), "{repository}");

        set_unreadable(&world, repository, false);
        after(&world, CYCLE).await;
        assert!(shown(&world, repository), "{repository}");
    }
}

/// ENG-10, ENG-19: the same of a daemon that stops while the read waits.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_one_sync_could_not_read_is_copied_after_a_restart() {
    for (repository, (change, shown)) in cases() {
        let world = two_syncs().await;
        let registry = registry();
        let stop = Stop::default();
        let start = || Daemon::open(&world.config, &world.data, &registry, &world.pacing, &stop);
        change(&world, repository);
        set_unreadable(&world, repository, true);
        world.clock.advance(HOUR);
        let mut daemon = start().await.unwrap();
        for _ in 0..2 {
            daemon.next_cycle().await.unwrap();
        }
        assert!(!shown(&world, repository), "{repository}");
        drop(daemon);

        set_unreadable(&world, repository, false);
        let report = start().await.unwrap().next_cycle().await.unwrap();
        assert_eq!(report.failures, 0, "{report:?}");
        assert!(shown(&world, repository), "{repository}");
    }
}

/// ENG-10: a label past a repository's first 100, whose edit the hourly listing alone finds,
/// reaches its replica in the run that lists it, whichever sync copies the repository.
#[tokio::test(flavor = "multi_thread")]
async fn a_label_past_the_first_100_reaches_the_replica_of_either_sync() {
    let world = two_syncs().await;
    let source = &world.source;
    let last = COPIED.map(|repository| {
        let create = |n| source.create_label("acme", repository, &format!("l{n}"), "#d73a4a");
        (1..=101).map(create).max().unwrap()
    });
    after(&world, CYCLE).await;
    for (repository, label) in COPIED.into_iter().zip(last) {
        source.edit_label("acme", repository, label, |label| {
            label.color = "#000000".into()
        });
    }
    let recoloured = |world: &World| {
        COPIED.map(|repository| {
            let copies = world.destination.labels("replicas", repository);
            let copy = copies.into_iter().find(|copy| copy.name == "l101");
            copy.unwrap().color == "#000000"
        })
    };
    after(&world, CYCLE).await;
    assert_eq!(recoloured(&world), [false, false]);

    after(&world, HOUR).await;
    assert_eq!(recoloured(&world), [true, true]);
}

/// ENG-19, ST-14: after an upgrade, each sync goes on from where an earlier release had read the
/// namespace they shared: nothing is read again, and no probe nor listing is made early.
#[tokio::test(flavor = "multi_thread")]
async fn an_earlier_releases_state_keeps_its_position() {
    let world = two_syncs().await;
    after(&world, CYCLE).await;
    let state = rusqlite::Connection::open(world.dir.join("data/state.sqlite")).unwrap();
    state.execute_batch(TO_VERSION_32).unwrap();
    drop(state);

    let report = after(&world, CYCLE).await;
    let passes: Vec<_> = report.passes.iter().map(|pass| &pass.kind).collect();
    assert_eq!(passes, ["sweep", "sweep"]);
    assert!(report.slots.is_empty(), "{:?}", report.slots);

    edit(&world, "gadgets");
    after(&world, CYCLE).await;
    assert!(edited(&world, "gadgets"));
}
