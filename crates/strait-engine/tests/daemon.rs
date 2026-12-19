// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The daemon on a fake clock: cycles that keep their length under more change than the
//! budget holds, a backlog that coalesces repeated changes, and cadences that fire at
//! their defaults (ENG-6 to ENG-10, ticket #13).

#[allow(dead_code)]
mod support;

use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use strait_engine::Daemon;
use support::{T0, World, registry, sh};

const CYCLE: SignedDuration = SignedDuration::from_mins(5);

/// When the source forge was swept: each `detect` is one listing of the namespace.
fn sweeps(world: &World) -> Vec<Timestamp> {
    world
        .source
        .requests()
        .iter()
        .filter(|request| request.path.ends_with("/namespaces/acme/repositories"))
        .map(|request| request.at)
        .collect()
}

/// The listings of one repository's issues the source forge answered.
fn issue_listings(world: &World, name: &str) -> usize {
    world
        .source
        .requests()
        .iter()
        .filter(|request| {
            request
                .path
                .starts_with(&format!("/api/repositories/acme/{name}/issues?"))
        })
        .count()
}

/// Over 24 fake hours, each cadence fires at its default: the relation probe and the
/// collection listing hourly, Actor checks every 15 minutes, the reconciliation pass of
/// each repository once (ENG-A3); and the daily `ls-remote` catches a ref that changed
/// without moving `pushedAt` (GIT-A3).
#[tokio::test(flavor = "multi_thread")]
async fn over_24_hours_each_cadence_fires_at_its_default() {
    let world = World::new().await;
    let registry = registry();
    let mut daemon = Daemon::open(&world.config, &world.data, &registry, &world.pacing)
        .await
        .unwrap();

    let first = daemon.next_cycle().await.unwrap();
    assert_eq!(first.provisioned, 1, "{first:?}");
    // A commit pushed without the forge moving `pushedAt`: no sweep reports it.
    world.work(&format!(
        "git checkout -q main && echo quiet >> f && git commit -qam quiet
         git push -q {widgets} main",
        widgets = world.source.path("acme", "widgets").display()
    ));
    let commit = sh(&world.dir.join("work"), "git rev-parse main")
        .trim()
        .to_string();
    let replicated =
        |world: &World| support::refs(&world.replica()).get("refs/heads/main") == Some(&commit);

    let mut fired: BTreeMap<String, usize> = first.slots;
    while world.now() < T0 + SignedDuration::from_hours(24) - CYCLE {
        let report = daemon.next_cycle().await.unwrap();
        assert_eq!(report.failures, 0, "{report:?}");
        for (slot, count) in report.slots {
            *fired.entry(slot).or_default() += count;
        }
        assert!(
            !replicated(&world),
            "caught at {} before its day",
            world.now()
        );
    }
    assert_eq!(world.now(), T0 + SignedDuration::from_hours(24) - CYCLE);
    assert_eq!(
        fired,
        BTreeMap::from([
            ("relation_probe".into(), 24),
            ("collection_listing".into(), 24),
            ("actor_check".into(), 96),
            ("reconciliation.issue".into(), 1),
        ])
    );

    // A day after the refs were first read, they are listed again, and the change lands.
    let day = daemon.next_cycle().await.unwrap();
    assert_eq!(world.now(), T0 + SignedDuration::from_hours(24));
    assert_eq!(day.slots.get("ls_remote"), Some(&1), "{day:?}");
    assert!(replicated(&world));
    // Every cycle was a sweep, on time.
    let expected: Vec<_> = (0..=288).map(|n| T0 + CYCLE * n).collect();
    assert_eq!(sweeps(&world), expected);
}

/// `run --once` from cron runs a scheduled slot only once its next-due time, which the
/// state keeps, has passed (CLI-A8, ST-18).
#[tokio::test(flavor = "multi_thread")]
async fn run_once_runs_a_slot_only_when_it_is_due() {
    let world = World::new().await;
    let report = world.run_once().await;
    assert_eq!(report.slots.get("relation_probe"), Some(&1), "{report:?}");
    assert_eq!(report.slots.get("actor_check"), Some(&1));

    world.clock.advance(SignedDuration::from_mins(10));
    let report = world.run_once().await;
    assert_eq!(report.slots.get("relation_probe"), None, "{report:?}");
    assert_eq!(report.slots.get("actor_check"), None);

    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(report.slots.get("relation_probe"), None, "{report:?}");
    assert_eq!(report.slots.get("actor_check"), Some(&1));

    world.clock.advance(SignedDuration::from_mins(45));
    let report = world.run_once().await;
    assert_eq!(report.slots.get("relation_probe"), Some(&1), "{report:?}");
    assert_eq!(report.slots.get("collection_listing"), Some(&1));
}

/// Under more change than the budget holds, the cycle stays at its length and a backlog
/// builds; each pass is estimated before it runs and its cost recorded; and five edits to
/// an issue whose read waits in the backlog cause one read of it (ENG-A2).
#[tokio::test(flavor = "multi_thread")]
async fn under_more_change_than_the_budget_holds_the_cycle_keeps_its_length() {
    // 20 requests per 5 minutes on the source, 16 of them spendable.
    let world = World::configured(
        "",
        r#"budgets.api = { windows = [{ limit = 20, period = "5m" }] }"#,
        "",
    )
    .await;
    let names: Vec<String> = (1..=14).map(|n| format!("busy-{n:02}")).collect();
    for name in &names {
        let path = world.source.repository("acme", name);
        sh(
            &world.dir,
            &format!("cd work && git push -q {} main", path.display()),
        );
        world.source.pushed("acme", name);
        world
            .source
            .open_issue("acme", name, "ada", &format!("work on {name}"), None);
    }
    let last = names.last().unwrap();
    let registry = registry();
    let mut daemon = Daemon::open(&world.config, &world.data, &registry, &world.pacing)
        .await
        .unwrap();

    let mut edits = 0;
    let mut cycles = 0;
    let mut backlogged = false;
    loop {
        let report = daemon.next_cycle().await.unwrap();
        cycles += 1;
        assert_eq!(report.failures, 0, "{report:?}");
        backlogged |= report.backlog > 0;
        // Each pass was estimated before it ran, and its actual cost recorded.
        for pass in &report.passes {
            assert!(!pass.estimated.is_empty(), "{pass:?}");
        }
        assert!(report.passes.iter().any(|pass| pass.kind == "sweep"));
        let copied = !world.destination.issues("replicas", last).is_empty();
        if copied {
            break;
        }
        assert!(cycles < 20, "{last} never read");
        // The last repository's issue changes again while its read waits.
        world.source.edit_issue("acme", last, 1, |issue| {
            issue.title = format!("edit {}", edits + 1);
        });
        edits += 1;
    }
    assert!(backlogged, "the budget held every change");
    assert!(edits >= 5, "read after {edits} edits only");
    // One listing read every edit at once.
    assert_eq!(issue_listings(&world, last), 1);
    let copy = &world.destination.issues("replicas", last)[0];
    assert_eq!(copy.title, format!("edit {edits}"));

    // Every cycle was a sweep, on time: the cycle never stretched.
    let expected: Vec<_> = (0..cycles).map(|n| T0 + CYCLE * n).collect();
    assert_eq!(sweeps(&world), expected);
    assert_eq!(world.now(), T0 + CYCLE * (cycles - 1));
}
