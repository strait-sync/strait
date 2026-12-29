// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Writes a destination fails on with a `500` while it answers everything else (ticket #133:
//! PROTO-25, ENG-13, ENG-14, ENG-80, ENG-83, FJ-37, FJ-42). The object is at fault, and its
//! instance doesn't back off: a namespace is taken as full, any other object is set aside at
//! the first, and what comes after it goes on.

#[allow(dead_code)]
mod support;

use http::Method;
use jiff::SignedDuration;
use strait_engine::Report;
use strait_engine::sync_log::Kind;
use strait_fake_forge::Answer;
use strait_sdk::model::Visibility;
use support::World;

/// What PostgreSQL holds in one of Forgejo's `varchar(255)` columns, and one more.
fn too_long() -> String {
    "é".repeat(256)
}

/// Runs the next cycle, an hour later, when labels and milestones are listed again.
async fn next(world: &World) -> Report {
    world.clock.advance(SignedDuration::from_hours(1));
    world.run_once().await
}

/// How many origins the state says are in a run of failures: those that back off.
fn failing(world: &World) -> i64 {
    let state = rusqlite::Connection::open(world.dir.join("data/state.sqlite")).unwrap();
    let count = "SELECT count(*) FROM origin_failures";
    state.query_row(count, [], |row| row.get(0)).unwrap()
}

/// How many creates the state says are still to be looked for on the destination.
fn pending(world: &World) -> i64 {
    let state = rusqlite::Connection::open(world.dir.join("data/state.sqlite")).unwrap();
    let count = "SELECT (SELECT count(*) FROM pending_creates)
                      + (SELECT count(*) FROM copies WHERE status = 'writing')";
    state.query_row(count, [], |row| row.get(0)).unwrap()
}

/// Every API request the destination got since `seen`, which moves to now.
fn asked(world: &World, seen: &mut usize) -> Vec<String> {
    let requests = world.destination.requests();
    let asked = requests[*seen..]
        .iter()
        .filter(|request| request.path.starts_with("/api/"))
        .map(|request| format!("{} {}", request.method, request.path))
        .collect();
    *seen = requests.len();
    asked
}

/// The requests after each of those that is `write`.
fn after(asked: &[String], write: &str) -> Vec<String> {
    let pairs = asked.windows(2).filter(|pair| pair[0] == write);
    pairs.map(|pair| pair[1].clone()).collect()
}

/// How many `rejected` and `cleared` entries the sync log has, with the outcomes the first
/// ones name.
fn set_aside(world: &World) -> (usize, usize, Vec<String>) {
    let entries: Vec<_> = world.log().into_iter().map(|logged| logged.entry).collect();
    let of = |kind| entries.iter().filter(move |entry| entry.kind == kind);
    let outcomes = of(Kind::Rejected).filter_map(|entry| entry.after.clone());
    (
        of(Kind::Rejected).count(),
        of(Kind::Cleared).count(),
        outcomes.collect(),
    )
}

/// The destination answers a `500` to each create at a path ending in `path` that `text` is
/// in.
fn fail_on(world: &World, path: &'static str, text: String) {
    world.destination.refuse_writes(500, move |_, at, body| {
        at.ends_with(path) && body.contains(&text)
    });
}

/// Has the forge do as `answer` once, at the first create at a path ending in `path`.
fn at_first_create(world: &World, path: &'static str, answer: Answer) {
    let forge = world.destination.clone();
    let mut left = Some(answer);
    let left = std::sync::Mutex::new(left.take());
    world.destination.on_api_request(move |method, at| {
        if method == Method::POST
            && at.ends_with(path)
            && let Some(answer) = left.lock().unwrap().take()
        {
            forge.answer_api([answer]);
        }
    });
}

/// FJ-A8, ENG-A4, ENG-80: a milestone title, a label's name and a label's description too long
/// for the destination's database are each set aside at their first `500`, one read after it;
/// their issue is written without them, and so is everything else, in the same cycle.
#[tokio::test(flavor = "multi_thread")]
async fn an_object_the_destination_fails_on_is_set_aside_at_the_first_500() {
    let world = World::new().await;
    let milestone = world
        .source
        .create_milestone("acme", "widgets", &too_long());
    let label = |name: &str| {
        world
            .source
            .create_label("acme", "widgets", name, "#c5def5")
    };
    let labels = [label(&too_long()), label("described"), label("fine")];
    world
        .source
        .edit_label("acme", "widgets", labels[1], |label| {
            label.description = Some(too_long());
        });
    let number = world
        .source
        .open_issue("acme", "widgets", "ada", "Widgets break", None);
    world.source.edit_issue("acme", "widgets", number, |issue| {
        issue.labels = labels.to_vec();
        issue.milestone = Some(milestone);
    });
    world.source.repository("acme", "gadgets");
    world
        .source
        .create_label("acme", "gadgets", "ours", "#c5def5");
    world.destination.set_column_limit(Some(255));

    let mut seen = 0;
    let report = world.run_once().await;
    assert_eq!(
        (report.rejected, report.issues_created, report.failures),
        (3, 1, 0),
        "{report:?}"
    );
    assert_eq!(report.labels_created, 2, "of both repositories: {report:?}");
    assert_eq!(failing(&world), 0, "the instance backs off");
    let requests = asked(&world, &mut seen);
    let after = |kind: &str| {
        let write = format!("POST /api/repositories/replicas/widgets/{kind}");
        after(&requests, &write)
    };
    let check = "GET /api/account".to_string();
    assert_eq!(after("milestones"), std::slice::from_ref(&check));
    let checked = after("labels")
        .iter()
        .filter(|next| **next == check)
        .count();
    assert_eq!(checked, 2, "one read after each: {requests:#?}");

    let copies = world.destination.issues("replicas", "widgets");
    let labels = world.destination.labels("replicas", "widgets");
    assert_eq!(copies[0].labels, [labels[0].id]);
    assert_eq!((labels.len(), &*labels[0].name), (1, "fine"));
    assert_eq!(copies[0].milestone, None);
    // Kept as the outcome whose daily retry it shares (ENG-14).
    let unavailable = "unavailable".to_string();
    assert_eq!(set_aside(&world), (3, 0, vec![unavailable; 3]));

    // Nothing is sent for them before a day, or a change.
    let report = next(&world).await;
    assert_eq!((report.rejected, report.failures), (0, 0), "{report:?}");
    let requests = asked(&world, &mut seen);
    let writes = requests.iter().filter(|line| line.starts_with("POST"));
    assert_eq!(writes.count(), 0, "{requests:#?}");
    assert_eq!(pending(&world), 0, "each was looked for");

    world.destination.set_column_limit(None);
    world.clock.advance(SignedDuration::from_hours(24));
    let report = world.run_once().await;
    assert_eq!(
        (
            report.milestones_created,
            report.labels_created,
            report.failures
        ),
        (1, 2, 0),
        "{report:?}"
    );
    next(&world).await;
    let copies = world.destination.issues("replicas", "widgets");
    assert_eq!(
        (copies[0].labels.len(), copies[0].milestone.is_some()),
        (3, true)
    );
    assert_eq!(set_aside(&world).1, 3);
}

/// FJ-A8: on a database that doesn't hold a column to its length, the same three are written
/// whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_text_the_database_takes_is_written_whole() {
    let world = World::new().await;
    world
        .source
        .create_milestone("acme", "widgets", &too_long());
    let label = world
        .source
        .create_label("acme", "widgets", &too_long(), "#c5def5");
    world.source.edit_label("acme", "widgets", label, |label| {
        label.description = Some(too_long());
    });
    let report = world.run_once().await;
    assert_eq!((report.rejected, report.failures), (0, 0), "{report:?}");
    let label = &world.destination.labels("replicas", "widgets")[0];
    assert_eq!(label.name, too_long());
    assert_eq!(label.description, Some(too_long()));
    let milestone = &world.destination.milestones("replicas", "widgets")[0];
    assert_eq!(milestone.title, too_long());
}

/// FJ-42, FJ-A11 (part), ENG-65: a destination that says nothing but a `500` to a create past
/// its limit is taken as full, for an organization as for a user; the replicas there go on, no
/// other create is tried before the next cycle, and one with room provisions what waited.
#[tokio::test(flavor = "multi_thread")]
async fn a_create_that_fails_alone_is_a_full_namespace() {
    for personal in [false, true] {
        let mut world = World::new().await;
        let home = world.config.syncs.get_mut("main").unwrap();
        let home = home.destinations.get_mut("home").unwrap();
        let login = if personal { "strait-bot" } else { "replicas" };
        (home.org, home.user) = match personal {
            true => (None, Some(login.into())),
            false => (Some(login.into()), None),
        };
        world.run_once().await;
        world.source.repository("acme", "gadgets");
        world.source.repository("acme", "sprockets");
        world
            .source
            .open_issue("acme", "widgets", "ada", "One", None);
        world.destination.set_namespace_repository_limit(Some(1));
        world.destination.fail_past_repository_limits(true);
        let mut seen = world.destination.requests().len();
        for cycle in 0..2 {
            let report = next(&world).await;
            assert_eq!(
                (report.not_provisioned, report.failures),
                (2, 0),
                "{personal} {cycle}: {report:?}"
            );
            assert_eq!(report.issues_created, usize::from(cycle == 0));
            let create = format!("POST /api/namespaces/{login}/repositories");
            let after = after(&asked(&world, &mut seen), &create);
            assert_eq!(after, ["GET /api/account"], "one create a cycle");
            assert_eq!(failing(&world), 0);
        }
        world.destination.set_namespace_repository_limit(None);
        let report = next(&world).await;
        assert_eq!(
            (report.provisioned, report.not_provisioned, report.failures),
            (2, 0, 0),
            "{personal}: {report:?}"
        );
        assert_eq!(pending(&world), 0);
    }
}

/// FJ-42: repositories whose creates the destination always fails on, for a cause of their own,
/// hold the others back for a few cycles, never for good: each has its turn.
#[tokio::test(flavor = "multi_thread")]
async fn repositories_the_destination_always_fails_on_keep_no_other_out() {
    const NAMES: [&str; 4] = ["gadgets", "gizmos", "gears", "sprockets"];
    for bad in [
        &NAMES[..1],
        &NAMES[3..],
        &NAMES[..2],
        &NAMES[1..3],
        &NAMES[..3],
    ] {
        let world = World::new().await;
        world.run_once().await;
        for name in NAMES {
            world.source.repository("acme", name);
        }
        world.destination.refuse_writes(500, move |_, path, body| {
            let named = |name: &&str| body.contains(&format!("\"{name}\""));
            path.ends_with("/repositories") && bad.iter().any(named)
        });
        let mut provisioned = 0;
        for _ in 0..=bad.len() {
            let report = next(&world).await;
            assert!(report.not_provisioned >= bad.len(), "{bad:?}: {report:?}");
            assert_eq!(report.failures, 0, "{bad:?}: {report:?}");
            provisioned += report.provisioned;
        }
        assert_eq!(provisioned, NAMES.len() - bad.len(), "{bad:?}");
        assert_eq!(failing(&world), 0, "{bad:?}");

        world.destination.accept_writes();
        let report = next(&world).await;
        assert_eq!(
            (report.provisioned, report.not_provisioned),
            (bad.len(), 0),
            "{bad:?}: {report:?}"
        );
    }
}

/// ENG-13, FJ-42: a full namespace is why its creates fail, however many repositories wait for
/// it on an instance that is written nothing else: the instance isn't taken for down.
#[tokio::test(flavor = "multi_thread")]
async fn the_creates_a_full_namespace_fails_dont_back_its_instance_off() {
    let world = World::new().await;
    world.run_once().await;
    let waiting = 6;
    for name in 0..waiting {
        world.source.repository("acme", &format!("gadgets-{name}"));
    }
    world.destination.set_namespace_repository_limit(Some(1));
    world.destination.fail_past_repository_limits(true);
    let mut seen = world.destination.requests().len();
    for cycle in 0..waiting + 2 {
        let report = next(&world).await;
        assert_eq!(
            (report.not_provisioned, report.failures),
            (waiting, 0),
            "{cycle}: {report:?}"
        );
        let create = "POST /api/namespaces/replicas/repositories";
        let after = after(&asked(&world, &mut seen), create);
        assert_eq!(after, ["GET /api/account"], "{cycle}: one create a cycle");
        assert_eq!(failing(&world), 0, "{cycle}");
    }
}

/// PROTO-25, ENG-13: a `500` whose read gets no answer either is the instance's: it backs off,
/// and nothing is set aside. So is a `503`, with no read after it.
#[tokio::test(flavor = "multi_thread")]
async fn an_instance_that_doesnt_answer_the_read_backs_off() {
    for (status, read) in [(500, true), (503, false)] {
        let world = World::new().await;
        world.run_once().await;
        world
            .source
            .create_label("acme", "widgets", "area/ui", "#c5def5");
        world
            .destination
            .refuse_writes(status, |_, path, _| path.ends_with("/labels"));
        // It goes down with that write.
        let (forge, asked_for) = (world.destination.clone(), Method::POST);
        let down = std::sync::atomic::AtomicBool::new(false);
        world.destination.on_api_request(move |method, path| {
            let was = std::sync::atomic::Ordering::Relaxed;
            if *method == asked_for && path.ends_with("/labels") {
                down.store(true, was);
            } else if down.load(was) {
                forge.answer_api([Answer::Unavailable(503)]);
            }
        });
        let mut seen = world.destination.requests().len();
        let report = next(&world).await;
        assert_eq!(
            (report.rejected, report.failures > 0),
            (0, true),
            "{status}"
        );
        assert_eq!(failing(&world), 1, "{status}");
        let requests = asked(&world, &mut seen);
        let write = "POST /api/repositories/replicas/widgets/labels";
        let after = after(&requests, write);
        assert_eq!(
            after.first().map(String::as_str) == Some("GET /api/account"),
            read,
            "{status}: {requests:#?}"
        );
        assert_eq!(set_aside(&world).0, 0);
    }
}

/// ENG-83: a create that made its object before its `500` is looked for before it is sent
/// again: the label and the milestone are found, and the issue that uses them gets them.
#[tokio::test(flavor = "multi_thread")]
async fn an_object_made_before_its_500_is_found_and_never_made_twice() {
    for (kind, path) in [("label", "/labels"), ("milestone", "/milestones")] {
        let world = World::new().await;
        world.run_once().await;
        let number = world
            .source
            .open_issue("acme", "widgets", "ada", "Widgets break", None);
        let (mut labels, mut milestone) = (Vec::new(), None);
        match kind {
            "label" => labels.push(
                world
                    .source
                    .create_label("acme", "widgets", "area/ui", "#c5def5"),
            ),
            _ => milestone = Some(world.source.create_milestone("acme", "widgets", "Next")),
        }
        world.source.edit_issue("acme", "widgets", number, |issue| {
            issue.labels = labels.clone();
            issue.milestone = milestone;
        });
        at_first_create(&world, path, Answer::UnavailableAfter(500));

        let report = next(&world).await;
        assert_eq!(
            (report.rejected, report.failures),
            (1, 0),
            "{kind}: {report:?}"
        );
        for _ in 0..3 {
            let report = next(&world).await;
            assert_eq!(
                (report.rejected, report.failures),
                (0, 0),
                "{kind}: {report:?}"
            );
        }
        let held = (
            world.destination.labels("replicas", "widgets").len(),
            world.destination.milestones("replicas", "widgets").len(),
        );
        assert_eq!(held, if kind == "label" { (1, 0) } else { (0, 1) });
        let copy = &world.destination.issues("replicas", "widgets")[0];
        assert_eq!(copy.labels.len() + usize::from(copy.milestone.is_some()), 1);
        assert_eq!(set_aside(&world), (1, 1, vec!["unavailable".into()]));
        assert_eq!(pending(&world), 0);
    }
}

/// ENG-83: so is a repository, which the next cycle takes up rather than make another.
#[tokio::test(flavor = "multi_thread")]
async fn a_repository_made_before_its_500_is_found_and_never_made_twice() {
    let world = World::new().await;
    at_first_create(&world, "/repositories", Answer::UnavailableAfter(500));
    let report = world.run_once().await;
    assert_eq!(
        (report.provisioned, report.not_provisioned, report.failures),
        (0, 1, 0),
        "{report:?}"
    );
    let made = world.destination.get("replicas", "widgets").unwrap().id;
    assert_eq!(pending(&world), 1);

    let mut seen = world.destination.requests().len();
    let report = next(&world).await;
    assert_eq!(
        (report.provisioned, report.not_provisioned, report.failures),
        (1, 0, 0),
        "{report:?}"
    );
    let requests = asked(&world, &mut seen);
    assert!(
        !requests.contains(&"POST /api/namespaces/replicas/repositories".to_string()),
        "{requests:#?}"
    );
    assert_eq!(
        world.destination.get("replicas", "widgets").unwrap().id,
        made
    );
}

/// ENG-83, FJ-26: a release made before its `500`, whose second create the forge then refuses
/// for coming too fast, waits for the next cycle and is found there. That the last answer says
/// nothing was done isn't said of the first.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_made_before_its_500_outlives_a_rate_limit() {
    let world = World::new().await;
    world.run_once().await;
    world.source.create_release("acme", "widgets", "ada", "v1");
    let forge = world.destination.clone();
    let once = std::sync::Once::new();
    world.destination.on_api_request(move |method, path| {
        if *method == Method::POST && path.ends_with("/releases") {
            once.call_once(|| {
                forge.answer_api([
                    Answer::UnavailableAfter(500),
                    Answer::Serve,
                    Answer::RateLimited { retry_after: 60 },
                ]);
            });
        }
    });
    let report = next(&world).await;
    assert_eq!(report.rejected, 0, "{report:?}");
    assert_eq!(world.destination.releases("replicas", "widgets").len(), 1);
    assert_eq!(pending(&world), 1);

    let mut seen = world.destination.requests().len();
    let report = next(&world).await;
    assert_eq!((report.rejected, report.failures), (0, 0), "{report:?}");
    let create = "POST /api/repositories/replicas/widgets/releases";
    assert!(!asked(&world, &mut seen).contains(&create.to_string()));
    assert_eq!(world.destination.releases("replicas", "widgets").len(), 1);
    assert_eq!(pending(&world), 0);
    assert_eq!(set_aside(&world).0, 0);
}

/// ENG-81: an issue that fails alone gets its stub in the same cycle. The stub isn't given up
/// at its own first `500`: the creates after it wait, so that no number shifts for good.
#[tokio::test(flavor = "multi_thread")]
async fn a_stub_that_fails_alone_holds_the_creates_after_it() {
    let world = World::new().await;
    for title in ["One", "Two", "Three"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, None);
    }
    let titles = |world: &World| -> Vec<String> {
        let issues = world.destination.issues("replicas", "widgets");
        issues.into_iter().map(|issue| issue.title).collect()
    };
    fail_on(&world, "/issues", "Two".into());
    fail_on(&world, "/issues", "Not available on this replica".into());
    let report = world.run_once().await;
    assert_eq!((report.rejected, report.failures), (1, 1), "{report:?}");
    assert_eq!(titles(&world), ["One"]);

    world.destination.accept_writes();
    fail_on(&world, "/issues", "Two".into());
    let report = next(&world).await;
    assert_eq!(
        (report.stubs_created, report.rejected, report.failures),
        (1, 0, 0),
        "{report:?}"
    );
    let stub = "Not available on this replica";
    assert_eq!(titles(&world), ["One", stub, "Three"]);
}

/// ENG-81, ENG-83: an issue made before its `500` holds its number: it is found before a stub
/// is written in its place, and no number shifts.
#[tokio::test(flavor = "multi_thread")]
async fn an_issue_made_before_its_500_gets_no_stub_beside_it() {
    let world = World::new().await;
    for title in ["One", "Two", "Three"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, None);
    }
    at_first_create(&world, "/issues", Answer::UnavailableAfter(500));
    for _ in 0..3 {
        next(&world).await;
    }
    let issues = world.destination.issues("replicas", "widgets");
    let titles: Vec<_> = issues.iter().map(|issue| &*issue.title).collect();
    assert_eq!(titles, ["One", "Two", "Three"]);
    let of = |report: Report| (report.rejected, report.issues_created, report.failures);
    assert_eq!(of(next(&world).await), (0, 0, 0));
    assert_eq!(pending(&world), 0);
}

/// A write no copy can be set aside for never halts its repository for a `500`: a narrowing,
/// the removal of a release turned back into a draft, and an unarchive wait for the next
/// cycle, and the instance goes on.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_that_cant_be_set_aside_waits_and_halts_nothing() {
    for what in ["narrowing", "draft", "unarchive"] {
        let world = World::with("ceiling = \"public\"").await;
        world.source.set_permissions("acme", "widgets", true, false);
        world.source.repository("acme", "gadgets");
        let release = world.source.create_release("acme", "widgets", "ada", "v1");
        world
            .source
            .update_repository("acme", "widgets", |it| it.archived = what == "unarchive");
        world.run_once().await;
        match what {
            "narrowing" => world
                .source
                .update_repository("acme", "widgets", |it| it.visibility = Visibility::Private),
            "draft" => world
                .source
                .edit_release("acme", "widgets", release, |it| it.draft = true),
            _ => drop(
                world
                    .source
                    .open_issue("acme", "widgets", "ada", "Late", None),
            ),
        }
        world
            .source
            .open_issue("acme", "gadgets", "ada", "One", None);
        world.destination.refuse_writes(500, |method, path, body| {
            path.contains("/replicas/widgets")
                && (body.contains("\"private\":true")
                    || body.contains("\"archived\":false")
                    || method == Method::DELETE)
        });
        let report = next(&world).await;
        assert_eq!(
            (report.halted, report.rejected, report.issues_created),
            (0, 0, 1),
            "{what}: {report:?}"
        );
        assert!(report.failures > 0, "{what}: it is told: {report:?}");
        assert_eq!(failing(&world), 0, "{what}");

        world.destination.accept_writes();
        let report = next(&world).await;
        assert_eq!(
            (report.halted, report.failures),
            (0, 0),
            "{what}: {report:?}"
        );
        let replica = world.destination.get("replicas", "widgets").unwrap();
        let releases = world.destination.releases("replicas", "widgets").len();
        match what {
            "narrowing" => assert_eq!(replica.visibility, Visibility::Private),
            "draft" => assert_eq!(releases, 0),
            _ => assert_eq!(world.destination.issues("replicas", "widgets").len(), 1),
        }
    }
}

/// ENG-13: an instance that answers its reads and fails on every write is down, not its
/// objects: past a few of them in a row it backs off, and no more are set aside.
#[tokio::test(flavor = "multi_thread")]
async fn an_instance_that_fails_on_every_write_backs_off() {
    let world = World::new().await;
    world.run_once().await;
    for name in 0..8 {
        let name = format!("area/{name}");
        world
            .source
            .create_label("acme", "widgets", &name, "#c5def5");
    }
    world.destination.refuse_writes(500, |_, _, _| true);
    let report = next(&world).await;
    assert_eq!(report.rejected, 4, "{report:?}");
    assert!(report.failures > 0, "{report:?}");
    assert_eq!(failing(&world), 1);

    world.destination.accept_writes();
    let report = next(&world).await;
    assert_eq!(
        (report.labels_created, report.failures),
        (4, 0),
        "{report:?}"
    );
    assert_eq!(failing(&world), 0);
}
