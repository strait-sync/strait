// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The daemon on a fake clock: cycles that keep their length under more change than the
//! budget holds, a backlog that coalesces repeated changes, and cadences that fire at
//! their defaults (ENG-6 to ENG-10, ticket #13).

#[allow(dead_code)]
mod support;

use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use rusqlite::Connection;
use strait_engine::{Daemon, Report, Stop};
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

/// The source's detection cursor as the state holds it.
fn detection_cursor(world: &World) -> Option<Vec<u8>> {
    Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row(
            "SELECT blob FROM cursors WHERE scope = 'acme' AND kind = 'repository'",
            [],
            |row| row.get(0),
        )
        .ok()
}

/// A world whose source budget holds `limit` requests per 5 minutes, with `busy-01` to
/// `busy-14` beside `widgets`, each with a commit and an issue. `extra` ends its configuration.
async fn overloaded(limit: u64, extra: &str) -> (World, Vec<String>) {
    let world = World::configured(
        "",
        &format!(r#"budgets.api = {{ windows = [{{ limit = {limit}, period = "5m" }}] }}"#),
        extra,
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
    (world, names)
}

/// Runs cycles until the backlog is empty, at most `cycles` of them, and returns what they
/// did.
async fn drain(daemon: &mut Daemon<'_>, cycles: usize) -> Vec<Report> {
    let mut reports = Vec::new();
    loop {
        let report = daemon.next_cycle().await.unwrap();
        assert_eq!(report.failures, 0, "{report:?}");
        let empty = report.backlog == 0;
        reports.push(report);
        if empty {
            return reports;
        }
        assert!(reports.len() < cycles, "the backlog never emptied");
    }
}

/// Over 24 fake hours, each cadence fires at its default: the relation probe and the
/// collection listing hourly, Actor checks every 15 minutes, the reconciliation pass of
/// each repository once (ENG-A3); and the daily `ls-remote` catches a ref that changed
/// without moving `pushedAt` (GIT-A3).
#[tokio::test(flavor = "multi_thread")]
async fn over_24_hours_each_cadence_fires_at_its_default() {
    let world = World::new().await;
    let registry = registry();
    let mut daemon = Daemon::open(
        &world.config,
        &world.data,
        &registry,
        &world.pacing,
        &Stop::default(),
    )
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
    assert_eq!(report.slots.get("reconciliation.issue"), None);

    // The reconciliation pass runs once its next-due time, spread across the day, passed.
    let due: String = Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row(
            "SELECT due FROM schedule WHERE slot = 'reconciliation.issue'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let due: Timestamp = due.parse().unwrap();
    assert!(due > world.now() && due <= T0 + SignedDuration::from_hours(24));
    world
        .clock
        .advance(due.duration_since(world.now()) - SignedDuration::from_secs(1));
    let report = world.run_once().await;
    assert_eq!(report.slots.get("reconciliation.issue"), None, "{report:?}");
    world.clock.advance(SignedDuration::from_secs(1));
    let report = world.run_once().await;
    assert_eq!(
        report.slots.get("reconciliation.issue"),
        Some(&1),
        "{report:?}"
    );
    let report = world.run_once().await;
    assert_eq!(report.slots.get("reconciliation.issue"), None, "{report:?}");
}

/// Under more change than the budget holds, the cycle stays at its length and a backlog
/// builds; each pass is estimated before it runs and its cost recorded; and five edits to
/// an issue whose read waits in the backlog cause one read of it (ENG-A2).
#[tokio::test(flavor = "multi_thread")]
async fn under_more_change_than_the_budget_holds_the_cycle_keeps_its_length() {
    let (world, names) = overloaded(20, "").await;
    let last = names.last().unwrap();
    let registry = registry();
    let mut daemon = Daemon::open(
        &world.config,
        &world.data,
        &registry,
        &world.pacing,
        &Stop::default(),
    )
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

/// A backlog larger than a cycle's budget drains, and the detection cursor then advances:
/// what was read while it held isn't read again. A burst of changes, one push and one
/// issue edit in every repository, causes one `ls-remote` and one issue listing each
/// (ENG-9, ENG-19, GIT-A3).
#[tokio::test(flavor = "multi_thread")]
async fn a_backlog_larger_than_a_cycle_drains_and_reads_each_change_once() {
    let (world, names) = overloaded(20, "").await;
    let registry = registry();
    let mut daemon = Daemon::open(
        &world.config,
        &world.data,
        &registry,
        &world.pacing,
        &Stop::default(),
    )
    .await
    .unwrap();

    let import = drain(&mut daemon, 12).await;
    assert!(import.len() > 1, "the import fit one cycle");
    let imported = detection_cursor(&world).expect("the cursor never advanced");

    let listed: Vec<usize> = names
        .iter()
        .map(|name| issue_listings(&world, name))
        .collect();
    for name in &names {
        world.source.pushed("acme", name);
        world.source.edit_issue("acme", name, 1, |issue| {
            issue.title = format!("edited {name}");
        });
    }
    let burst = drain(&mut daemon, 12).await;
    assert!(burst.len() > 1, "the burst fit one cycle");
    let refs: usize = burst
        .iter()
        .flat_map(|report| &report.passes)
        .filter(|pass| pass.kind == "refs")
        .count();
    assert_eq!(refs, names.len(), "one ls-remote per moved pushedAt");
    for (name, before) in names.iter().zip(listed) {
        assert_eq!(issue_listings(&world, name), before + 1, "{name}");
        let copy = &world.destination.issues("replicas", name)[0];
        assert_eq!(copy.title, format!("edited {name}"));
    }
    assert_ne!(detection_cursor(&world), Some(imported));
}

/// ENG-7: a copy that only renders otherwise reads its source again only once no source change
/// waits for the budget they share.
#[tokio::test(flavor = "multi_thread")]
async fn the_gradual_queue_spends_nothing_while_a_source_change_waits_for_the_budget() {
    let (world, names) = overloaded(20, "").await;
    gradual_work_waits_for(&world, &names, "acme").await;
}

/// The same where the change is another sync's, whose source is read as the same account.
#[tokio::test(flavor = "multi_thread")]
async fn the_gradual_queue_waits_for_the_changes_of_every_sync_on_its_budget() {
    let (world, names) = overloaded(
        32,
        r#"
        [syncs.second]
        source = { credential = "ada", org = "globex" }

        [syncs.second.destinations.home]
        credential = "bot"
        org = "replicas""#,
    )
    .await;
    world.source.organization("globex");
    world.source.repository("globex", "gadgets");
    gradual_work_waits_for(&world, &names, "globex").await;
}

/// Cycles a burst takes at most: each keeps what the next sweeps and Actor check cost.
const CYCLES: usize = 36;

/// Checks that three copies of `owner`'s, which only render otherwise, are read again only
/// once the changes of acme's `names` all were.
async fn gradual_work_waits_for(world: &World, names: &[String], owner: &str) {
    let name = if owner == "acme" {
        "widgets"
    } else {
        "gadgets"
    };
    for title in ["One", "Two", "Three"] {
        world.source.open_issue(owner, name, "ada", title, None);
    }
    let registry = registry();
    let mut daemon = Daemon::open(
        &world.config,
        &world.data,
        &registry,
        &world.pacing,
        &Stop::default(),
    )
    .await
    .unwrap();
    drain(&mut daemon, CYCLES).await;

    Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .execute("UPDATE copies SET rendering_version = 0", [])
        .unwrap();
    for name in names {
        world.source.edit_issue("acme", name, 1, |issue| {
            issue.title = format!("edited {name}");
        });
    }
    // The untouched issues, read again one by one to be rendered.
    let untouched = format!("/api/repositories/{owner}/{name}/issues/");
    let reads = || {
        let requests = world.source.requests();
        requests
            .iter()
            .filter(|request| request.path.starts_with(&untouched))
            .count()
    };
    let before = reads();
    let mut waited = 0;
    loop {
        let report = daemon.next_cycle().await.unwrap();
        assert_eq!(report.failures, 0, "{report:?}");
        if report.backlog == 0 {
            break;
        }
        waited += 1;
        assert!(waited < CYCLES, "the backlog never emptied");
        assert_eq!(reads(), before, "{waited}: {report:?}");
    }
    assert!(waited > 0, "the burst fit one cycle");
    for _ in 0..3 {
        daemon.next_cycle().await.unwrap();
    }
    assert_eq!(reads(), before + 3);
}

/// One sync's writes don't hold another's reads: every sync is swept and its changes read
/// before any destination is drained, and a drain whose budget would hold it past the
/// cycle's end leaves the rest to the next (ENG-7, ENG-23).
#[tokio::test(flavor = "multi_thread")]
async fn a_sync_s_drain_never_holds_another_sync_s_reads() {
    let world = World::configured(
        r#"[instances.beta.budgets]
        api = { windows = [{ limit = 18, period = "5m" }] }"#,
        "",
        r#"
        [syncs.second]
        source = { credential = "ada", org = "globex" }

        [syncs.second.destinations.home]
        credential = "bot"
        org = "replicas""#,
    )
    .await;
    world.source.organization("globex");
    world.source.repository("globex", "gadgets");
    world
        .source
        .open_issue("globex", "gadgets", "ada", "a gadget", None);
    let registry = registry();
    let mut daemon = Daemon::open(
        &world.config,
        &world.data,
        &registry,
        &world.pacing,
        &Stop::default(),
    )
    .await
    .unwrap();

    let report = daemon.next_cycle().await.unwrap();
    assert_eq!(report.failures, 0, "{report:?}");
    assert!(world.now() < T0 + CYCLE, "the drain stretched the cycle");
    let copied = |world: &World| {
        world.destination.get("replicas", "gadgets").is_some()
            && !world.destination.issues("replicas", "gadgets").is_empty()
    };
    assert!(!copied(&world), "the drain fit the cycle");
    let read: Vec<Timestamp> = world
        .source
        .requests()
        .iter()
        .filter(|request| {
            request
                .path
                .starts_with("/api/repositories/globex/gadgets/issues?")
        })
        .map(|request| request.at)
        .collect();
    assert_eq!(read, [T0]);
    let mut cycles = 1;
    while !copied(&world) {
        let report = daemon.next_cycle().await.unwrap();
        assert_eq!(report.failures, 0, "{report:?}");
        cycles += 1;
        assert!(cycles < 12, "the drain never got to the second sync");
    }
}

/// A collection listing whose reads wait in the backlog stays due in the state until they
/// landed, so that a restart lists again what the backlog lost; then its cadence moves on
/// once (ENG-10).
#[tokio::test(flavor = "multi_thread")]
async fn a_collection_listing_stays_due_until_its_reads_land() {
    let (world, names) = overloaded(20, "").await;
    let last = names.last().unwrap();
    world.source.create_label("acme", last, "bug", "#d73a4a");
    let registry = registry();
    let mut daemon = Daemon::open(
        &world.config,
        &world.data,
        &registry,
        &world.pacing,
        &Stop::default(),
    )
    .await
    .unwrap();
    let due = || -> Option<Timestamp> {
        Connection::open(world.dir.join("data/state.sqlite"))
            .unwrap()
            .query_row(
                "SELECT due FROM schedule WHERE slot = 'collection_listing'",
                [],
                |row| row.get::<_, String>(0),
            )
            .ok()
            .map(|due| due.parse().unwrap())
    };
    let key = world.origin(last).key;
    let mut cycles = 0;
    loop {
        let report = daemon.next_cycle().await.unwrap();
        cycles += 1;
        assert_eq!(report.failures, 0, "{report:?}");
        let read = report
            .passes
            .iter()
            .any(|pass| pass.kind == "list label" && pass.scope == key);
        if read {
            break;
        }
        assert_eq!(due(), None, "the listing moved on before its reads landed");
        assert!(cycles < 12, "the labels were never read");
    }
    assert!(cycles > 1, "the labels' read never waited");
    assert_eq!(due(), Some(T0 + SignedDuration::from_hours(1)));
    assert_eq!(world.destination.labels("replicas", last).len(), 1);
}

/// A stop ends the cycle between two writes: the create under way lands and is recorded,
/// so that the next start creates no copy twice.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_lets_the_write_under_way_land_and_the_next_start_resumes() {
    let world = World::new().await;
    for n in 1..=3 {
        world
            .source
            .open_issue("acme", "widgets", "ada", &format!("issue {n}"), None);
    }
    let stop = Stop::default();
    let stopper = stop.clone();
    world.destination.on_api_request(move |method, path| {
        if method == "POST" && path.ends_with("/replicas/widgets/issues") {
            stopper.stop();
        }
    });
    let registry = registry();
    let mut daemon = Daemon::open(&world.config, &world.data, &registry, &world.pacing, &stop)
        .await
        .unwrap();
    daemon.run().await.unwrap();
    assert_eq!(world.destination.issues("replicas", "widgets").len(), 1);
    drop(daemon);

    world.destination.on_api_request(|_, _| {});
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    let titles: Vec<String> = world
        .destination
        .issues("replicas", "widgets")
        .into_iter()
        .map(|issue| issue.title)
        .collect();
    assert_eq!(titles, ["issue 1", "issue 2", "issue 3"]);
}

/// A destination the cycle's end left undrained goes first in the next cycle, so that
/// writes to another destination that fill every cycle never starve it.
#[tokio::test(flavor = "multi_thread")]
async fn the_drain_resumes_with_the_destination_the_cycle_s_end_left() {
    let world = World::with(
        r#"
        [syncs.main.destinations.backup]
        credential = "bot"
        org = "backups""#,
    )
    .await;
    world.destination.organization("backups");
    world.destination.set_owner("backups", "strait-bot", true);
    let number = world
        .source
        .open_issue("acme", "widgets", "ada", "busy", None);
    // Every write to `backups`, drained first, is slow: it takes the rest of the cycle.
    let clock = world.clock.clone();
    world.destination.on_api_request(move |method, path| {
        if method != "GET" && path.contains("/backups") {
            clock.advance(CYCLE);
        }
    });
    let registry = registry();
    let mut daemon = Daemon::open(
        &world.config,
        &world.data,
        &registry,
        &world.pacing,
        &Stop::default(),
    )
    .await
    .unwrap();
    for cycle in 1..=3 {
        let report = daemon.next_cycle().await.unwrap();
        assert_eq!(report.failures, 0, "{report:?}");
        // `backups` has a write to make every cycle.
        world.source.edit_issue("acme", "widgets", number, |issue| {
            issue.title = format!("busy {cycle}");
        });
    }
    assert!(world.destination.get("backups", "widgets").is_some());
    assert!(
        world.destination.get("replicas", "widgets").is_some(),
        "home was never drained"
    );
}
