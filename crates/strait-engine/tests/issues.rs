// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Issues from a fake-forge source to a fake-forge destination: detection by the engine's
//! counts, delta reads, fingerprints, and copies created in source-number order (ticket
//! #20).

#[allow(dead_code)]
mod support;

use jiff::SignedDuration;
use rusqlite::{Connection, params};
use strait_fake_forge::{Answer, Recorded};
use strait_sdk::model::IssueState;
use support::World;

/// Every request to `/api/repositories/acme/<name>/issues` the source received since `seen`.
fn issue_reads(world: &World, name: &str, seen: &mut usize) -> Vec<Recorded> {
    let requests = world.source.requests();
    let prefix = format!("/api/repositories/acme/{name}/issues");
    let new = requests[*seen..]
        .iter()
        .filter(|request| request.path.starts_with(&prefix))
        .cloned()
        .collect();
    *seen = requests.len();
    new
}

fn state(world: &World) -> Connection {
    Connection::open(world.dir.join("data/state.sqlite")).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn issues_are_created_in_source_number_order_and_their_numbers_recorded() {
    let world = World::new().await;
    world.destination.set_title_limit(Some(16));
    for title in ["First", "Second issue, whose title is long", "Third"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, Some("Body text"));
    }
    world.source.edit_issue("acme", "widgets", 1, |issue| {
        issue.state = IssueState::Closed
    });

    let report = world.run_once().await;
    assert_eq!(
        (report.issues_created, report.failures),
        (3, 0),
        "{report:?}"
    );

    let copies = world.destination.issues("replicas", "widgets");
    let titles: Vec<_> = copies.iter().map(|copy| copy.title.as_str()).collect();
    // A title longer than the destination takes is cut with an ellipsis, and whole on the
    // fields line (FJ-21, ENG-48).
    assert_eq!(titles, ["First", "Second issue, w…", "Third"]);
    assert!(
        copies[1]
            .body
            .as_deref()
            .unwrap()
            .contains("\nTitle: Second issue, whose title is long\n"),
        "{:?}",
        copies[1].body
    );
    // The state is native.
    assert_eq!(copies[0].state, IssueState::Closed);
    // The body: the header block, then the source text.
    let body = copies[0].body.as_deref().unwrap();
    assert!(
        body.starts_with("<!-- strait:attribution -->\n<!-- strait origin "),
        "{body}"
    );
    assert!(body.contains("\nada on Fake Forge · [source]("), "{body}");
    assert!(body.ends_with("<!-- /strait -->\n\nBody text"), "{body}");

    // The numbers are recorded with the copies, in the source's order.
    let numbers: Vec<(i64, i64)> = state(&world)
        .prepare(
            "SELECT o.number, c.copy_number FROM copies c JOIN objects o
               ON o.instance = c.instance AND o.kind = c.kind AND o.key = c.key
             WHERE c.kind = 'issue' ORDER BY o.number",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(numbers, [(1, 1), (2, 2), (3, 3)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_repositories_detect_reports_are_read_and_an_unchanged_issue_writes_nothing() {
    let world = World::new().await;
    world.source.repository("acme", "gadgets");
    world
        .source
        .open_issue("acme", "widgets", "ada", "One", Some("first"));
    let mut widgets = 0;
    let mut gadgets = 0;

    let report = world.run_once().await;
    assert_eq!((report.issues_read, report.issues_created), (1, 1));
    assert_eq!(issue_reads(&world, "widgets", &mut widgets).len(), 1);
    assert!(issue_reads(&world, "gadgets", &mut gadgets).is_empty());

    // detect gets the engine's counts: with nothing changed, nothing is read or written.
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(
        (
            report.issues_read,
            report.issues_created,
            report.issues_updated
        ),
        (0, 0, 0)
    );
    assert!(issue_reads(&world, "widgets", &mut widgets).is_empty());

    // A second issue: the window overlaps, so the first is read again, unchanged, and its
    // copy isn't written (ENG-17).
    world.clock.advance(SignedDuration::from_mins(5));
    world
        .source
        .open_issue("acme", "widgets", "ada", "Two", Some("second"));
    let before = world.destination.issues("replicas", "widgets")[0].clone();
    let destination_requests = world.destination.requests().len();
    let report = world.run_once().await;
    assert_eq!(
        (
            report.issues_read,
            report.issues_created,
            report.issues_updated
        ),
        (1, 1, 0)
    );
    let reads = issue_reads(&world, "widgets", &mut widgets);
    assert_eq!(reads.len(), 1);
    assert!(reads[0].path.contains("since="), "{}", reads[0].path);
    assert_eq!(world.destination.issues("replicas", "widgets")[0], before);
    let patched = world.destination.requests()[destination_requests..]
        .iter()
        .any(|request| request.method == "PATCH" && request.path.contains("/issues/"));
    assert!(!patched);

    // An edit updates the copy.
    world.clock.advance(SignedDuration::from_mins(5));
    world.source.edit_issue("acme", "widgets", 1, |issue| {
        issue.title = "One, edited".into();
    });
    let report = world.run_once().await;
    assert_eq!((report.issues_read, report.issues_updated), (1, 1));
    assert_eq!(
        world.destination.issues("replicas", "widgets")[0].title,
        "One, edited"
    );
}

/// A create the destination refuses stops the creates after it, so copies keep the source's
/// order (FJ-20); updates go on, and the next run creates them all in order.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_create_stops_the_creates_after_it() {
    let world = World::new().await;
    world.run_once().await;
    for title in ["One", "Two", "Three"] {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, None);
    }
    // The probe's three requests are served; the first issue's create is refused.
    world.destination.answer_api([
        Answer::Serve,
        Answer::Serve,
        Answer::Serve,
        Answer::Status(422),
    ]);
    let report = world.run_once().await;
    assert_eq!(
        (report.issues_created, report.failures),
        (0, 1),
        "{report:?}"
    );
    assert!(world.destination.issues("replicas", "widgets").is_empty());

    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(
        (report.issues_created, report.failures),
        (3, 0),
        "{report:?}"
    );
    let titles: Vec<_> = world
        .destination
        .issues("replicas", "widgets")
        .into_iter()
        .map(|copy| (copy.number, copy.title))
        .collect();
    assert_eq!(
        titles,
        [(1, "One".into()), (2, "Two".into()), (3, "Three".into())]
    );
}

/// ST-A2: after provisioning and a day of changes, no one's text is anywhere in the state,
/// and every object crediting an Actor is found through the Actor-id index.
#[tokio::test(flavor = "multi_thread")]
async fn the_state_holds_no_text_and_finds_objects_by_actor() {
    let world = World::new().await;
    world.source.user("bea", "fake-SENTINEL-bea-token");
    world.source.open_issue(
        "acme",
        "widgets",
        "ada",
        "SENTINEL-TITLE-1",
        Some("SENTINEL-BODY-1"),
    );
    world.run_once().await;

    for hour in 1..=24 {
        world.clock.advance(SignedDuration::from_hours(1));
        match hour % 3 {
            0 => {
                world.source.open_issue(
                    "acme",
                    "widgets",
                    "bea",
                    &format!("SENTINEL-TITLE-{hour}"),
                    Some(&format!("SENTINEL-BODY-{hour}")),
                );
            }
            1 => world.source.edit_issue("acme", "widgets", 1, |issue| {
                issue.body = Some(format!("SENTINEL-BODY-edit-{hour}"));
            }),
            _ => world.source.edit_issue("acme", "widgets", 1, |issue| {
                issue.state = match issue.state {
                    IssueState::Open => IssueState::Closed,
                    IssueState::Closed => IssueState::Open,
                };
            }),
        }
        let report = world.run_once().await;
        assert_eq!(report.failures, 0, "{report:?}");
    }
    assert_eq!(world.destination.issues("replicas", "widgets").len(), 9);

    // The WAL and its index are part of the state too.
    for file in ["state.sqlite", "state.sqlite-wal", "state.sqlite-shm"] {
        let Ok(bytes) = std::fs::read(world.dir.join("data").join(file)) else {
            continue;
        };
        assert!(
            !bytes.windows(9).any(|window| window == b"SENTINEL-"),
            "{file} holds a sentinel"
        );
    }

    let credited = |login: &str| -> Vec<String> {
        let id = world.source.id(login);
        state(&world)
            .prepare(
                "SELECT key FROM object_actors WHERE instance = 'alpha' AND actor = ?1
                 ORDER BY key",
            )
            .unwrap()
            .query_map(params![id as i64], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };
    let key = |number: u64| {
        world.source.issues("acme", "widgets")[number as usize - 1]
            .id
            .to_string()
    };
    assert_eq!(credited("ada"), [key(1)]);
    let mut bea: Vec<String> = (2..=9).map(key).collect();
    bea.sort();
    assert_eq!(credited("bea"), bea);
}
