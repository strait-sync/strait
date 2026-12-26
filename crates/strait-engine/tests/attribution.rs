// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The pace of the re-renders a renamed Actor leads to (ticket #41: ENG-7, ENG-8, ENG-56;
//! ENG-A14): within the attribution bound, from a budget they share, before source changes only
//! once their deadline comes close.

#[allow(dead_code)]
mod support;

use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use strait_engine::{Daemon, Registry, Report, Stop};
use strait_fake_forge::{Forge, Recorded};
use support::{World, registry};

const fn minutes(minutes: i64) -> SignedDuration {
    SignedDuration::from_mins(minutes)
}

async fn daemon<'a>(world: &'a World, registry: &'a Registry) -> Daemon<'a> {
    let stop = Stop::default();
    Daemon::open(&world.config, &world.data, registry, &world.pacing, &stop)
        .await
        .unwrap()
}

async fn cycle(daemon: &mut Daemon<'_>) -> Report {
    let report = daemon.next_cycle().await.unwrap();
    assert_eq!(report.failures, 0, "{report:?}");
    report
}

/// Runs cycles until `copies` are on the destination and `quiet` has passed since, then up to
/// the next Actor check: a login that changes now is found by the one after it.
async fn copied(world: &World, daemon: &mut Daemon<'_>, copies: usize, quiet: SignedDuration) {
    cycle(daemon).await;
    while world.destination.issues("replicas", "widgets").len() < copies {
        cycle(daemon).await;
    }
    let end = world.now() + quiet;
    while world.now() < end || !cycle(daemon).await.slots.contains_key("actor_check") {
        if world.now() < end {
            cycle(daemon).await;
        }
    }
}

/// The issues of `widgets` whose copies credit `login`, by number.
fn crediting(world: &World, login: &str) -> Vec<u64> {
    let line = format!("\n{login} on ");
    let copies = world.destination.issues("replicas", "widgets");
    let credits = copies
        .iter()
        .filter(|copy| copy.body.as_ref().is_some_and(|body| body.contains(&line)));
    credits.map(|copy| copy.number).collect()
}

/// The requests of a forge for single issues since the first `seen`, by the issue's number.
fn by_issue(forge: &Forge, seen: usize) -> BTreeMap<u64, Vec<String>> {
    let mut requests: BTreeMap<u64, Vec<String>> = BTreeMap::new();
    for Recorded { method, path, .. } in &forge.requests()[seen..] {
        let number = path.split_once("/widgets/issues/");
        if let Some(number) = number.and_then(|(_, number)| number.parse().ok()) {
            requests.entry(number).or_default().push(method.to_string());
        }
    }
    requests
}

/// ENG-A14 (ENG-55, ENG-56): of 600 objects crediting an Actor renamed at T0, at least 500 are
/// rewritten by T0+60m, header-only, each with one read of the copy and one write; the drifted
/// one is rendered whole from one read of the source. What the source changed waits for no more
/// than the 500 an hour that go first.
#[tokio::test(flavor = "multi_thread")]
async fn six_hundred_objects_of_a_renamed_actor_are_rewritten_within_the_hour() {
    // 2,000 requests an hour, past the reserve.
    let budget = r#"budgets.api = { windows = [{ limit = 2500, period = "1h" }] }"#;
    let world = World::between("", ("", budget), "").await;
    world.source.user("bea", "bea-token");
    for n in 1..=600 {
        let title = format!("Issue {n}");
        world
            .source
            .open_issue("acme", "widgets", "bea", &title, Some("Text."));
    }
    let registry = registry();
    let mut daemon = daemon(&world, &registry).await;
    copied(&world, &mut daemon, 600, minutes(65)).await;

    world.source.rename_user("bea", "beatrix");
    let renamed: Timestamp = world.now();
    world
        .destination
        .edit_issue("replicas", "widgets", 7, |issue| {
            issue.body = Some("Edited on the replica.".into());
        });
    let (source, destination) = (
        world.source.requests().len(),
        world.destination.requests().len(),
    );
    for _ in 0..2 {
        cycle(&mut daemon).await;
    }
    assert!(crediting(&world, "beatrix").is_empty());
    world
        .source
        .open_issue("acme", "widgets", "ada", "New", None);
    let report = cycle(&mut daemon).await;
    assert_eq!(world.now(), renamed + minutes(15));
    assert_eq!(report.actors_renamed, 1, "{report:?}");
    while world.now() < renamed + minutes(60) {
        cycle(&mut daemon).await;
    }

    let rewritten = crediting(&world, "beatrix");
    assert!(rewritten.len() >= 500, "{}", rewritten.len());
    assert!(rewritten.contains(&7));
    let written = by_issue(&world.destination, destination);
    let read = by_issue(&world.source, source);
    for number in &rewritten {
        // The read before the write, the write, and the write's own read back.
        assert_eq!(written[number], ["GET", "PATCH", "GET"], "{number}");
        let expected = if *number == 7 { 1 } else { 0 };
        assert_eq!(read.get(number).map_or(0, Vec::len), expected, "{number}");
    }

    // The new issue went after the hour's share, and before the others.
    let requests = &world.destination.requests()[destination..];
    let created = requests
        .iter()
        .position(|request| request.method == "POST" && request.path.ends_with("/widgets/issues"));
    let before = requests[..created.expect("the new issue is copied")]
        .iter()
        .filter(|request| request.method == "PATCH")
        .count();
    assert_eq!(before, 500);
}

/// ENG-7, ENG-8: while their deadline is far, re-renders wait for source changes, which here
/// never leave the destination's budget anything; as it comes close, they go first.
#[tokio::test(flavor = "multi_thread")]
async fn re_renders_go_before_source_changes_once_their_deadline_is_close() {
    let budget = r#"budgets.api = { windows = [{ limit = 60, period = "5m" }] }"#;
    let world = World::between("", ("", budget), "").await;
    world.source.user("bea", "bea-token");
    for n in 1..=8 {
        let title = format!("Issue {n}");
        world
            .source
            .open_issue("acme", "widgets", "bea", &title, None);
    }
    for n in 9..=40 {
        let title = format!("Issue {n}");
        world
            .source
            .open_issue("acme", "widgets", "ada", &title, None);
    }
    let registry = registry();
    let mut daemon = daemon(&world, &registry).await;
    copied(&world, &mut daemon, 40, minutes(10)).await;

    world.source.rename_user("bea", "beatrix");
    let renamed = world.now();
    let mut first = None;
    while world.now() < renamed + minutes(60) {
        for number in 9..=40 {
            let title = format!("Edited at {}", world.now());
            world
                .source
                .edit_issue("acme", "widgets", number, |issue| issue.title = title);
        }
        cycle(&mut daemon).await;
        if first.is_none() && !crediting(&world, "beatrix").is_empty() {
            first = Some(world.now().duration_since(renamed));
        }
    }

    let first = first.expect("they were written");
    assert!(first >= minutes(45), "too early: {first:#}");
    assert_eq!(crediting(&world, "beatrix"), Vec::from_iter(1..=8));
}

/// ENG-56: the 500 an hour are shared by every queue of an instance, and so is the time they
/// take: 300 objects in each of two namespaces are late together, where either alone wouldn't be.
#[tokio::test(flavor = "multi_thread")]
async fn two_namespaces_of_an_instance_share_the_five_hundred_an_hour() {
    let second = r#"
        [syncs.second]
        source = { credential = "ada", org = "globex" }

        [syncs.second.destinations.home]
        credential = "bot"
        org = "mirrors"
    "#;
    let world = World::with(second).await;
    world.source.user("bea", "bea-token");
    world.source.organization("globex");
    world.source.repository("globex", "widgets");
    world.destination.organization("mirrors");
    world.destination.set_owner("mirrors", "strait-bot", true);
    for organization in ["acme", "globex"] {
        for n in 1..=300 {
            let title = format!("Issue {n}");
            world
                .source
                .open_issue(organization, "widgets", "bea", &title, None);
        }
    }
    let registry = registry();
    let mut daemon = daemon(&world, &registry).await;
    let mirrored = || world.destination.issues("mirrors", "widgets").len();
    copied(&world, &mut daemon, 300, minutes(65)).await;
    assert_eq!(mirrored(), 300);

    world.source.rename_user("bea", "beatrix");
    for organization in ["acme", "globex"] {
        world
            .source
            .open_issue(organization, "widgets", "ada", "New", None);
    }
    let destination = world.destination.requests().len();
    while !cycle(&mut daemon).await.slots.contains_key("actor_check") {
        for organization in ["acme", "globex"] {
            world
                .source
                .open_issue(organization, "widgets", "ada", "New", None);
        }
    }

    let requests = &world.destination.requests()[destination..];
    let first = requests
        .iter()
        .position(|request| request.method == "PATCH");
    let requests = &requests[first.expect("headers were rewritten")..];
    let created = requests
        .iter()
        .position(|request| request.method == "POST" && request.path.ends_with("/widgets/issues"));
    let before = requests[..created.expect("the new issues are copied")]
        .iter()
        .filter(|request| request.method == "PATCH")
        .count();
    // The last write of either queue may be under way as the other finds the hour spent.
    assert!((500..=501).contains(&before), "{before}");
}
