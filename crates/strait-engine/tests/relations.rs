// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Relations between issues, from the source to the relations line of the issues at their ends
//! (ticket #35: SCOPE-19, ENG-10, ENG-21, ENG-49, ENG-52, ST-9; ENG-A5).

#[allow(dead_code)]
mod support;

use http::Method;
use jiff::SignedDuration;
use strait_engine::Report;
use strait_sdk::model::RelationKind;
use support::World;

const CYCLE: SignedDuration = SignedDuration::from_mins(5);

async fn after(world: &World, time: SignedDuration) -> Report {
    world.clock.advance(time);
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    report
}

/// A world whose `widgets` has these issues, numbered from 1.
async fn with_issues(titles: &[&str]) -> World {
    let world = World::new().await;
    for title in titles {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, Some("Text."));
    }
    world
}

fn widgets(number: u64) -> (&'static str, &'static str, u64) {
    ("acme", "widgets", number)
}

/// The relations line of the copy of an issue of `repository`, if it has one: the last line of
/// a header block that says nothing else past its attribution.
fn line(world: &World, repository: &str, title: &str) -> Option<String> {
    let copies = world.destination.issues("replicas", repository);
    let copy = copies.into_iter().find(|copy| copy.title == title).unwrap();
    let body = copy.body.unwrap();
    let header = body.split_once("\n<!-- /strait -->").unwrap().0;
    let mut lines = header.lines().skip(3);
    let line = lines.next().map(str::to_string);
    assert_eq!(lines.next(), None, "{body}");
    line
}

/// The writes the destination received since `seen`, which moves to now.
fn writes(world: &World, seen: &mut usize) -> Vec<String> {
    let requests = world.destination.requests();
    let writes = requests[*seen..]
        .iter()
        .filter(|request| [Method::PATCH, Method::POST].contains(&request.method))
        .filter_map(|request| Some(request.path.split_once("/replicas/")?.1.to_string()))
        .collect();
    *seen = requests.len();
    writes
}

/// How many rows a table of the state holds.
fn rows(world: &World, table: &str) -> i64 {
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn relations_reach_a_new_replica_on_both_ends() {
    let world = with_issues(&["Epic", "Task", "Copy"]).await;
    let source = &world.source;
    source.relate(RelationKind::Parent, widgets(2), widgets(1));
    source.relate(RelationKind::DuplicateOf, widgets(3), widgets(2));
    source.relate(RelationKind::RelatesTo, widgets(3), widgets(1));
    after(&world, CYCLE).await;
    assert_eq!(
        line(&world, "widgets", "Epic").as_deref(),
        Some("Sub-issues: #2 · Relates to #3")
    );
    assert_eq!(
        line(&world, "widgets", "Task").as_deref(),
        Some("Sub-issue of #1")
    );
    assert_eq!(
        line(&world, "widgets", "Copy").as_deref(),
        Some("Duplicate of #2 · Relates to #1")
    );
    let mut seen = world.destination.requests().len();
    after(&world, CYCLE).await;
    assert_eq!(writes(&world, &mut seen), Vec::<String>::new());
}

/// ENG-10, GH-16: a relation change moves nothing else, so the probe alone finds it, at its
/// cadence; and both ends' copies are rewritten in the cycle that does.
#[tokio::test(flavor = "multi_thread")]
async fn a_relation_changed_with_no_other_edit_lands_at_the_probe_s_cadence() {
    let world = with_issues(&["First", "Second", "Third"]).await;
    after(&world, CYCLE).await;
    world
        .source
        .relate(RelationKind::Blocks, widgets(1), widgets(2));
    let mut seen = world.destination.requests().len();
    let report = after(&world, CYCLE).await;
    assert_eq!(report.slots.get("relation_probe"), None, "{report:?}");
    assert_eq!(writes(&world, &mut seen), Vec::<String>::new());

    let report = after(&world, SignedDuration::from_hours(1)).await;
    assert_eq!(report.slots.get("relation_probe"), Some(&1), "{report:?}");
    assert_eq!(
        line(&world, "widgets", "First").as_deref(),
        Some("Blocks #2")
    );
    assert_eq!(
        line(&world, "widgets", "Second").as_deref(),
        Some("Blocked by #1")
    );
    assert_eq!(
        writes(&world, &mut seen),
        ["widgets/issues/1", "widgets/issues/2"]
    );

    world
        .source
        .unrelate(RelationKind::Blocks, widgets(1), widgets(2));
    after(&world, SignedDuration::from_hours(1)).await;
    assert_eq!(line(&world, "widgets", "First"), None);
    assert_eq!(line(&world, "widgets", "Second"), None);
    assert_eq!(
        (rows(&world, "relations"), rows(&world, "relation_copies")),
        (0, 0)
    );
}

/// GH-19: an issue read for another reason brings its relations within the cycle.
#[tokio::test(flavor = "multi_thread")]
async fn an_edited_issue_brings_its_relations_with_it() {
    let world = with_issues(&["First", "Second"]).await;
    after(&world, CYCLE).await;
    world
        .source
        .relate(RelationKind::Blocks, widgets(1), widgets(2));
    world.source.edit_issue("acme", "widgets", 2, |issue| {
        issue.body = Some("Edited.".into());
    });
    after(&world, CYCLE).await;
    assert_eq!(
        line(&world, "widgets", "First").as_deref(),
        Some("Blocks #2")
    );
    assert_eq!(
        line(&world, "widgets", "Second").as_deref(),
        Some("Blocked by #1")
    );
}

/// ENG-49: across repositories, a reference where the other end has a copy, and the link form
/// until it has one.
#[tokio::test(flavor = "multi_thread")]
async fn a_target_s_copy_appearing_turns_its_link_into_a_reference() {
    let world = with_issues(&["First"]).await;
    world.source.repository("acme", "gadgets");
    let gadget = world
        .source
        .open_issue("acme", "gadgets", "ada", "Gadget", None);
    world.source.relate(
        RelationKind::Parent,
        widgets(1),
        ("acme", "gadgets", gadget),
    );
    world.destination.refuse_writes(503, |method, path, body| {
        method == Method::POST && path.ends_with("/issues") && body.contains("Gadget")
    });
    world.clock.advance(CYCLE);
    world.run_once().await;
    let link = format!(
        "Sub-issue of [acme/gadgets#1]({}acme/gadgets/issues/1)",
        world.source.url()
    );
    assert_eq!(line(&world, "widgets", "First"), Some(link));

    world.destination.accept_writes();
    after(&world, CYCLE).await;
    assert_eq!(
        line(&world, "widgets", "First").as_deref(),
        Some("Sub-issue of replicas/gadgets#1")
    );
    assert_eq!(
        line(&world, "gadgets", "Gadget").as_deref(),
        Some("Sub-issues: replicas/widgets#1")
    );
}

/// ENG-A5 (part), ENG-21.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_issue_s_relations_leave_the_state_and_the_other_ends() {
    let world = with_issues(&["Epic", "Task", "Other"]).await;
    let source = &world.source;
    source.relate(RelationKind::Parent, widgets(2), widgets(1));
    source.relate(RelationKind::Blocks, widgets(3), widgets(2));
    source.relate(RelationKind::RelatesTo, widgets(1), widgets(3));
    after(&world, CYCLE).await;
    assert_eq!(rows(&world, "relations"), 3);

    source.delete_issue("acme", "widgets", 2);
    after(&world, CYCLE).await;
    assert_eq!(rows(&world, "relations"), 1);
    assert_eq!(
        line(&world, "widgets", "Epic").as_deref(),
        Some("Relates to #3")
    );
    assert_eq!(
        line(&world, "widgets", "Other").as_deref(),
        Some("Relates to #1")
    );
}

/// ENG-21, ENG-49: the issue at the other end isn't read again for it, and shows the successor.
#[tokio::test(flavor = "multi_thread")]
async fn a_transferred_issue_s_relations_are_its_successor_s() {
    let world = with_issues(&["Epic", "Task"]).await;
    let source = &world.source;
    source.repository("acme", "gadgets");
    source.relate(RelationKind::Parent, widgets(2), widgets(1));
    after(&world, CYCLE).await;
    assert_eq!(
        line(&world, "widgets", "Epic").as_deref(),
        Some("Sub-issues: #2")
    );
    source.transfer_issue("acme", "widgets", 2, "gadgets");
    after(&world, CYCLE).await;
    after(&world, CYCLE).await;
    assert_eq!(rows(&world, "relations"), 1);
    assert_eq!(
        line(&world, "widgets", "Epic").as_deref(),
        Some("Sub-issues: replicas/gadgets#1")
    );
    assert_eq!(
        line(&world, "gadgets", "Task").as_deref(),
        Some("Sub-issue of replicas/widgets#1")
    );
}

/// ENG-21: a transferred issue's own relations are those its successor is read with, not those
/// it was last read with.
#[tokio::test(flavor = "multi_thread")]
async fn a_relation_removed_before_a_transfer_stays_removed() {
    for kind in [RelationKind::Blocks, RelationKind::RelatesTo] {
        let world = with_issues(&["Other", "Task"]).await;
        let source = &world.source;
        source.repository("acme", "gadgets");
        source.relate(kind, widgets(1), widgets(2));
        after(&world, CYCLE).await;
        assert!(line(&world, "widgets", "Other").is_some());

        source.unrelate(kind, widgets(1), widgets(2));
        source.transfer_issue("acme", "widgets", 2, "gadgets");
        after(&world, CYCLE).await;
        after(&world, CYCLE).await;
        assert_eq!(rows(&world, "relations"), 0, "{kind}");
        assert_eq!(line(&world, "widgets", "Other"), None, "{kind}");
        assert_eq!(line(&world, "gadgets", "Task"), None, "{kind}");
    }
}

/// ENG-92: the stub in the place of an issue deleted before any copy shows nothing of it.
#[tokio::test(flavor = "multi_thread")]
async fn an_issue_deleted_before_its_copy_leaves_no_relation() {
    let world = with_issues(&["Epic", "Task"]).await;
    world
        .source
        .relate(RelationKind::Parent, widgets(2), widgets(1));
    world.destination.refuse_writes(503, |method, path, _| {
        method == Method::POST && path.ends_with("/issues")
    });
    world.clock.advance(CYCLE);
    world.run_once().await;
    assert_eq!(rows(&world, "relations"), 1);
    world.source.delete_issue("acme", "widgets", 1);
    world.destination.accept_writes();
    after(&world, CYCLE).await;
    after(&world, CYCLE).await;
    assert_eq!(rows(&world, "relations"), 0);
    let copies = world.destination.issues("replicas", "widgets");
    assert_eq!(copies[0].title, "Deleted at the source");
    assert_eq!(line(&world, "widgets", "Task"), None);
}

/// ENG-10, ENG-19: a probe whose reads failed isn't done: they are made again, by the next run
/// too, which has nothing in memory.
#[tokio::test(flavor = "multi_thread")]
async fn relations_that_could_not_be_read_are_read_again() {
    let world = with_issues(&["First", "Second"]).await;
    after(&world, CYCLE).await;
    world
        .source
        .relate(RelationKind::Blocks, widgets(1), widgets(2));
    world
        .source
        .set_issue_unreadable("acme", "widgets", 2, true);
    world.clock.advance(SignedDuration::from_hours(1));
    let report = world.run_once().await;
    assert_eq!(report.slots.get("relation_probe"), None, "{report:?}");
    assert_eq!(line(&world, "widgets", "First"), None);

    world
        .source
        .set_issue_unreadable("acme", "widgets", 2, false);
    let report = after(&world, CYCLE).await;
    assert_eq!(report.slots.get("relation_probe"), Some(&1), "{report:?}");
    assert_eq!(
        line(&world, "widgets", "First").as_deref(),
        Some("Blocks #2")
    );
}

/// GH-16, ENG-58: two syncs of one namespace each find the relation changes of the repositories
/// they select, in the same cycle: neither's probe takes them from the other.
#[tokio::test(flavor = "multi_thread")]
async fn each_sync_of_a_namespace_finds_the_changes_of_its_own_repositories() {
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
    for repository in ["widgets", "gadgets"] {
        for title in ["First", "Second"] {
            world
                .source
                .open_issue("acme", repository, "ada", title, None);
        }
    }
    after(&world, CYCLE).await;
    for repository in ["widgets", "gadgets"] {
        world.source.relate(
            RelationKind::Blocks,
            ("acme", repository, 1),
            ("acme", repository, 2),
        );
    }
    after(&world, SignedDuration::from_hours(1)).await;
    for repository in ["widgets", "gadgets"] {
        assert_eq!(
            line(&world, repository, "Second").as_deref(),
            Some("Blocked by #1"),
            "{repository}"
        );
    }
}

/// ENG-52, ENG-78: a copy refused for its relations is tried again once they change, though
/// nothing else of its issue did.
#[tokio::test(flavor = "multi_thread")]
async fn a_rejected_copy_is_retried_when_its_relations_change() {
    let world = with_issues(&["First", "Second"]).await;
    world
        .source
        .relate(RelationKind::Blocks, widgets(1), widgets(2));
    world.destination.refuse_writes(422, |_, at, body| {
        at.contains("/issues") && body.contains("Blocked by")
    });
    let report = after(&world, CYCLE).await;
    assert_eq!(report.rejected, 1, "{report:?}");
    let mut seen = world.destination.requests().len();
    after(&world, CYCLE).await;
    assert_eq!(writes(&world, &mut seen), Vec::<String>::new());

    world
        .source
        .unrelate(RelationKind::Blocks, widgets(1), widgets(2));
    after(&world, SignedDuration::from_hours(1)).await;
    assert_eq!(line(&world, "widgets", "Second"), None);
}

/// A relation only another sync read, whose token may see more, isn't published by this one:
/// it would name a private repository this one's token can't see.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_shows_no_relation_another_sync_read() {
    let world = World::with(
        r#"include = [{ name = "widgets" }]

        [syncs.second]
        source = { credential = "ada", org = "acme" }

        [syncs.second.destinations.home]
        credential = "bot"
        org = "replicas"
        include = [{ name = "secrets" }]"#,
    )
    .await;
    let source = &world.source;
    source.repository("acme", "secrets");
    source.open_issue("acme", "widgets", "ada", "Epic", None);
    source.open_issue("acme", "secrets", "ada", "Task", None);
    source.relate(RelationKind::Parent, ("acme", "secrets", 1), widgets(1));
    for _ in 0..2 {
        after(&world, SignedDuration::from_hours(1)).await;
        let task = line(&world, "secrets", "Task").unwrap();
        assert!(task.starts_with("Sub-issue of [acme/widgets#1]("), "{task}");
        assert_eq!(line(&world, "widgets", "Epic"), None);
    }
}

/// ENG-49, ENG-21: once a repository's last replica is deleted, its issues are named on GitHub,
/// where they still are; those of a repository deleted there are named nowhere.
#[tokio::test(flavor = "multi_thread")]
async fn a_forgotten_repository_s_issues_are_named_on_the_source_if_still_there() {
    for deleted in [false, true] {
        let world = with_issues(&["Epic"]).await;
        let source = &world.source;
        source.organization("globex");
        source.repository("acme", "gadgets");
        source.open_issue("acme", "gadgets", "ada", "Task", None);
        source.relate(RelationKind::Parent, ("acme", "gadgets", 1), widgets(1));
        after(&world, CYCLE).await;
        after(&world, CYCLE).await;
        let epic = || line(&world, "widgets", "Epic");
        assert_eq!(epic().as_deref(), Some("Sub-issues: replicas/gadgets#1"));

        if deleted {
            source.delete("acme", "gadgets");
        } else {
            source.transfer("acme", "gadgets", "globex");
        }
        after(&world, CYCLE).await;
        let plan = world.plan_delete("acme/gadgets", "home").await.unwrap();
        world.delete(&plan).await.unwrap();
        after(&world, CYCLE).await;
        if deleted {
            assert_eq!(epic(), None);
            assert_eq!(
                (rows(&world, "relations"), rows(&world, "relation_ends")),
                (0, 0)
            );
        } else {
            let epic = epic().unwrap();
            assert!(epic.starts_with("Sub-issues: [acme/gadgets#1]("), "{epic}");
        }
    }
}
