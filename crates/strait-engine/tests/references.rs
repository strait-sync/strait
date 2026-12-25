// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Copies rendered again once something their rendering used changed, through the gradual
//! queue, below source changes (ticket #34: ENG-43, ENG-53, ENG-54; ENG-A13).

#[allow(dead_code)]
mod support;

use http::Method;
use jiff::SignedDuration;
use strait_engine::Report;
use support::World;

/// Runs the next cycle, an hour later, when labels and milestones are listed again.
async fn next(world: &World) -> Report {
    world.clock.advance(SignedDuration::from_hours(1));
    world.run_once().await
}

fn open(world: &World, title: &str, body: &str) -> u64 {
    world
        .source
        .open_issue("acme", "widgets", "ada", title, Some(body))
}

/// The body of the copy of acme's `widgets` issue titled `title`.
fn body(world: &World, title: &str) -> String {
    let copies = world.destination.issues("replicas", "widgets");
    let copy = copies.into_iter().find(|copy| copy.title == title);
    copy.unwrap().body.unwrap()
}

/// The updates of issues, comments, labels and milestones the destination received since
/// `seen`, which moves to now.
fn updates(world: &World, seen: &mut usize) -> Vec<String> {
    let requests = world.destination.requests();
    let updates = requests[*seen..]
        .iter()
        .filter(|request| request.method == Method::PATCH)
        .filter_map(|request| Some(request.path.split_once("/replicas/")?.1.to_string()))
        .filter(|path| path.contains('/'))
        .collect();
    *seen = requests.len();
    updates
}

/// Checks that a cycle finds nothing more to write.
async fn settled(world: &World) {
    let mut seen = world.destination.requests().len();
    let report = next(world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(updates(world, &mut seen), Vec::<String>::new());
}

fn sql(world: &World, statement: &str) {
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .execute(statement, [])
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_target_s_copy_appearing_makes_its_referrers_native_references() {
    let world = World::new().await;
    world.destination.refuse_writes(503, |method, path, body| {
        method == Method::POST && path.ends_with("/issues") && body.contains("Second")
    });
    open(&world, "First", "Blocked by #2");
    open(&world, "Second", "Blocks #1");
    world
        .source
        .comment("acme", "widgets", 1, "ada", "Still #2");
    world.run_once().await;
    let link = format!(
        "[acme/widgets#2]({}acme/widgets/issues/2)",
        world.source.url()
    );
    assert!(body(&world, "First").contains(&format!("Blocked by {link}")));

    world.destination.accept_writes();
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    // In the same cycle: the copy, then what refers to it.
    assert!(body(&world, "First").contains("Blocked by #2"));
    assert!(body(&world, "Second").contains("Blocks #1"));
    let comments = world.destination.comments("replicas", "widgets", 1);
    let comment = comments[0].body.as_deref().unwrap();
    assert!(comment.contains("Still #2"), "{comment}");
    settled(&world).await;
}

/// A copy takes the next number the destination has, which a native issue shifted.
#[tokio::test(flavor = "multi_thread")]
async fn an_issue_opened_at_a_number_already_named_is_referred_to_by_its_copy_s() {
    let world = World::new().await;
    open(&world, "First", "Superseded by #2");
    world.run_once().await;
    assert!(body(&world, "First").contains("[acme/widgets#2]("));

    world
        .destination
        .open_issue("replicas", "widgets", "strait-bot", "Native", None);
    open(&world, "Second", "");
    next(&world).await;
    assert!(
        body(&world, "First").contains("Superseded by #3"),
        "{}",
        body(&world, "First")
    );
    settled(&world).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_label_s_and_a_milestone_s_copy_appearing_rewrites_the_issues_that_use_them() {
    let world = World::new().await;
    let label = world
        .source
        .create_label("acme", "widgets", "area/ui", "#c5def5");
    let milestone = world.source.create_milestone("acme", "widgets", "v1.0");
    for title in ["With", "Without"] {
        open(&world, title, "");
    }
    world.source.edit_issue("acme", "widgets", 1, |issue| {
        issue.labels = vec![label];
        issue.milestone = Some(milestone);
    });
    world.destination.refuse_writes(503, |method, path, _| {
        method == Method::POST && (path.ends_with("/labels") || path.ends_with("/milestones"))
    });
    world.run_once().await;
    let copy = |world: &World| world.destination.issues("replicas", "widgets").remove(0);
    assert_eq!(
        (copy(&world).labels.len(), copy(&world).milestone),
        (0, None)
    );

    world.destination.accept_writes();
    let mut seen = world.destination.requests().len();
    next(&world).await;
    assert_eq!(copy(&world).labels.len(), 1);
    assert!(copy(&world).milestone.is_some());
    assert_eq!(updates(&world, &mut seen), ["widgets/issues/1"]);
    settled(&world).await;
}

/// ENG-7: a source change is written before any copy that only renders otherwise, whichever
/// repository holds it.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_rendering_version_rewrites_every_copy_below_source_changes() {
    let world = World::new().await;
    world.source.repository("acme", "gadgets");
    world
        .source
        .open_issue("acme", "gadgets", "ada", "Gadget", None);
    for title in ["One", "Two", "Three"] {
        open(&world, title, "");
    }
    world.source.comment("acme", "widgets", 1, "ada", "Same");
    world.run_once().await;

    // What an older release wrote, and holds another rendering.
    for (name, issues) in [("widgets", 3), ("gadgets", 1)] {
        for number in 1..=issues {
            world
                .destination
                .edit_issue("replicas", name, number, |issue| {
                    issue.body = Some("Older".into());
                });
        }
    }
    let comment = world.destination.comments("replicas", "widgets", 1)[0].id;
    world
        .destination
        .edit_comment("replicas", "widgets", comment, |comment| {
            comment.body = Some("Older".into());
        });
    sql(
        &world,
        "UPDATE copies SET rendering_version = 0, written_fingerprint = 'older'
          WHERE kind IN ('issue', 'comment')",
    );
    world.clock.advance(SignedDuration::from_mins(5));
    for (name, number) in [("widgets", 3), ("gadgets", 1)] {
        world.source.edit_issue("acme", name, number, |issue| {
            issue.title = "Edited".into();
        });
    }
    let mut seen = world.destination.requests().len();
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    let mut updates = updates(&world, &mut seen);
    assert_eq!(updates.len(), 5, "{updates:?}");
    let gradual = updates.split_off(2);
    updates.sort();
    assert_eq!(updates, ["gadgets/issues/1", "widgets/issues/3"]);
    assert_eq!(gradual[..2], ["widgets/issues/1", "widgets/issues/2"]);
    assert!(gradual[2].contains("comments/"), "{gradual:?}");
    settled(&world).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replica_s_new_path_rewrites_the_references_into_it() {
    let world = World::new().await;
    world.source.repository("acme", "gadgets");
    world
        .source
        .open_issue("acme", "gadgets", "ada", "Gadget", None);
    open(&world, "First", "See acme/gadgets#1");
    world.run_once().await;
    assert!(body(&world, "First").contains("See replicas/gadgets#1"));

    world.source.rename("acme", "gadgets", "gizmos");
    next(&world).await;
    assert!(
        body(&world, "First").contains("See replicas/gizmos#1"),
        "{}",
        body(&world, "First")
    );
    settled(&world).await;
}

/// The header names the source repository, which a rename moves.
#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_source_rewrites_the_headers_of_its_copies() {
    let world = World::new().await;
    open(&world, "First", "");
    world.run_once().await;
    world.source.rename("acme", "widgets", "gizmos");
    next(&world).await;
    let copy = &world.destination.issues("replicas", "gizmos")[0];
    let body = copy.body.as_deref().unwrap();
    assert!(body.contains("acme/gizmos/issues/1"), "{body}");
    assert!(!body.contains("acme/widgets"), "{body}");
    settled(&world).await;
}

/// A copy whose object the source no longer has can't be rendered again: an issue's becomes a
/// stub, a comment's goes, and the source isn't asked for either every cycle.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_whose_source_is_gone_is_asked_for_once() {
    let world = World::new().await;
    open(&world, "Kept", "");
    open(&world, "Gone", "");
    let comment = world
        .source
        .comment("acme", "widgets", 1, "ada", "Gone too");
    world.run_once().await;
    world.source.delete_issue("acme", "widgets", 2);
    world.source.delete_comment("acme", "widgets", comment);
    sql(&world, "UPDATE copies SET rendering_version = 0");
    let reads = |world: &World, seen: &mut usize| {
        let requests = world.source.requests();
        let gone = ["/issues/2".to_string(), format!("/comments/{comment}")];
        let reads = requests[*seen..]
            .iter()
            .filter(|request| {
                gone.iter()
                    .any(|gone| request.path.ends_with(gone.as_str()))
            })
            .count();
        *seen = requests.len();
        reads
    };
    let mut seen = world.source.requests().len();
    next(&world).await;
    // The comment is missing from the listing of its issue already.
    assert_eq!(reads(&world, &mut seen), 1);
    next(&world).await;
    assert_eq!(reads(&world, &mut seen), 0);
    assert_eq!(world.destination.issues("replicas", "widgets").len(), 2);
    assert_eq!(world.destination.comments("replicas", "widgets", 1), []);
}

/// A source that answered "not found" once has the objects still: a listing that reports them
/// as they were makes their copies gradual work again.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_whose_source_is_back_unchanged_is_rendered_again() {
    let world = World::new().await;
    open(&world, "Back", "");
    let comment = world
        .source
        .comment("acme", "widgets", 1, "ada", "Back too");
    world.run_once().await;
    sql(&world, "UPDATE copies SET rendering_version = 0");
    sql(
        &world,
        "UPDATE objects SET gone = 1 WHERE kind != 'repository'",
    );
    // Listed again, with nothing changed.
    world.source.edit_issue("acme", "widgets", 1, |_| {});
    world
        .source
        .edit_comment("acme", "widgets", comment, |_| {});
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    let behind: i64 = rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row(
            "SELECT count(*) FROM copies
              WHERE kind IN ('issue', 'comment') AND rendering_version = 0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(behind, 0);
}
