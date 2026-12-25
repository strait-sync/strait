// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Comments, releases and attachments deleted at the source (ticket #39: ENG-73, ENG-75;
//! ENG-A17), from a fake-forge source to a fake-forge destination: each copy goes, and is
//! `pending-delete` until the destination confirms it.

#[allow(dead_code)]
mod support;

use http::Method;
use jiff::SignedDuration;
use strait_engine::Report;
use strait_engine::retry::Within;
use strait_engine::sync_log::Kind;
use support::World;

const CYCLE: SignedDuration = SignedDuration::from_mins(5);

async fn after(world: &World, time: SignedDuration) -> Report {
    world.clock.advance(time);
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    report
}

/// The texts of the comments on an issue of the replica, their attribution left out.
fn comments(world: &World, number: u64) -> Vec<String> {
    let comments = world.destination.comments("replicas", "widgets", number);
    comments
        .into_iter()
        .map(|comment| {
            let body = comment.body.unwrap();
            body.rsplit("\n\n").next().unwrap().to_string()
        })
        .collect()
}

/// Has the source list the issue again, as an edit of it does.
fn touch(world: &World, number: u64) {
    let edited = |issue: &mut strait_fake_forge::api::Issue| issue.title.push('!');
    world.source.edit_issue("acme", "widgets", number, edited);
}

/// How many requests the destination received to delete something since `seen`, which moves
/// to now.
fn deletes(world: &World, seen: &mut usize) -> usize {
    let requests = world.destination.requests();
    let deletes = requests[*seen..]
        .iter()
        .filter(|request| request.method == Method::DELETE)
        .count();
    *seen = requests.len();
    deletes
}

/// How many entries of `kind` the sync log holds.
fn logged(world: &World, kind: Kind) -> usize {
    let log = world.log().into_iter();
    log.filter(|logged| logged.entry.kind == kind).count()
}

/// A world whose issue 1 of `widgets` has these comments by ada, each copied, and their ids.
async fn commented(texts: &[&str]) -> (World, Vec<u64>) {
    let world = World::new().await;
    let source = &world.source;
    source.open_issue("acme", "widgets", "ada", "One", None);
    let ids = texts
        .iter()
        .map(|text| source.comment("acme", "widgets", 1, "ada", text))
        .collect();
    after(&world, CYCLE).await;
    assert_eq!(comments(&world, 1), texts);
    (world, ids)
}

/// ENG-A17 (part), ENG-73: found by the next read of its issue, which lists its comments whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_comment_s_copy_is_deleted() {
    let (world, ids) = commented(&["First", "Second"]).await;
    let destination = &world.destination;
    destination.comment("replicas", "widgets", 1, "strait-bot", "A native comment");
    world.source.delete_comment("acme", "widgets", ids[0]);
    touch(&world, 1);
    let report = after(&world, CYCLE).await;
    assert_eq!(report.comments_removed, 1, "{report:?}");
    assert_eq!(comments(&world, 1), ["Second", "A native comment"]);

    // Its deletion is known: nothing is asked for again.
    let mut seen = destination.requests().len();
    touch(&world, 1);
    let report = after(&world, CYCLE).await;
    assert_eq!(report.comments_removed, 0, "{report:?}");
    assert_eq!(deletes(&world, &mut seen), 0);
}

/// ENG-73: an issue's last comment goes with a listing of none.
#[tokio::test(flavor = "multi_thread")]
async fn an_issue_s_only_comment_is_deleted_too() {
    let (world, ids) = commented(&["Only"]).await;
    world.source.delete_comment("acme", "widgets", ids[0]);
    touch(&world, 1);
    after(&world, CYCLE).await;
    assert!(comments(&world, 1).is_empty());
}

/// ENG-A17 (part), ENG-75, ENG-78: a copy the destination refuses to delete stays Strait's, its
/// deletion set aside with one record, and asked for again by `strait retry`.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_deletion_stays_pending_until_a_retry() {
    let (world, ids) = commented(&["First", "Second"]).await;
    let destination = &world.destination;
    destination.refuse_writes(422, |method, _, _| *method == Method::DELETE);
    world.source.delete_comment("acme", "widgets", ids[0]);
    touch(&world, 1);
    let mut seen = destination.requests().len();
    let report = after(&world, CYCLE).await;
    assert_eq!(
        (report.comments_removed, report.rejected),
        (0, 1),
        "{report:?}"
    );
    assert_eq!(comments(&world, 1), ["First", "Second"]);
    assert_eq!(world.statuses("comment"), ["pending-delete", "written"]);
    assert_eq!(deletes(&world, &mut seen), 1);

    for _ in 0..2 {
        touch(&world, 1);
        let report = after(&world, CYCLE).await;
        assert_eq!(report.rejected, 0, "{report:?}");
    }
    assert_eq!(deletes(&world, &mut seen), 0);
    assert_eq!(logged(&world, Kind::Rejected), 1);

    destination.accept_writes();
    world.retry(Some("acme/widgets"), None).await.unwrap();
    let report = after(&world, CYCLE).await;
    assert_eq!(report.comments_removed, 1, "{report:?}");
    assert_eq!(comments(&world, 1), ["Second"]);
    assert_eq!(world.statuses("comment"), ["written"]);
    assert_eq!(logged(&world, Kind::Cleared), 1);
}

/// ENG-75: a destination that is down confirms nothing, and one that says the copy isn't there
/// confirms it once the replica is found readable.
#[tokio::test(flavor = "multi_thread")]
async fn a_deletion_is_pending_until_the_destination_confirms_it() {
    let (world, ids) = commented(&["First", "Second"]).await;
    let destination = &world.destination;
    destination.refuse_writes(503, |method, _, _| *method == Method::DELETE);
    world.source.delete_comment("acme", "widgets", ids[0]);
    touch(&world, 1);
    world.clock.advance(CYCLE);
    let report = world.run_once().await;
    assert_eq!((report.failures, report.rejected), (1, 0), "{report:?}");
    assert_eq!(world.statuses("comment"), ["pending-delete", "written"]);

    destination.accept_writes();
    let copy = destination.comments("replicas", "widgets", 1)[0].id;
    destination.delete_comment("replicas", "widgets", copy);
    after(&world, CYCLE).await;
    assert_eq!(world.statuses("comment"), ["written"]);
    assert_eq!(comments(&world, 1), ["Second"]);
}

/// ENG-73, ENG-24: a comment found gone by a read of its own goes in the same pass.
#[tokio::test(flavor = "multi_thread")]
async fn a_comment_a_read_finds_gone_has_its_copy_deleted() {
    let (world, ids) = commented(&["First", "Second"]).await;
    // Past the window its issue is listed again in.
    after(&world, SignedDuration::from_hours(1)).await;
    world.source.delete_comment("acme", "widgets", ids[0]);
    let state = rusqlite::Connection::open(world.dir.join("data/state.sqlite")).unwrap();
    let behind = "UPDATE copies SET source_fingerprint = NULL WHERE kind = 'comment'";
    state.execute(behind, []).unwrap();
    let report = after(&world, CYCLE).await;
    assert_eq!(report.comments_removed, 1, "{report:?}");
    assert_eq!(comments(&world, 1), ["Second"]);
}

const SHOT: &[u8] = b"\x89PNG, and the rest of an image\n";

/// The names of the attachments the replica holds.
fn attachments(world: &World) -> Vec<String> {
    let held = world.destination.attachments("replicas", "widgets");
    held.into_iter().map(|(held, _)| held.name).collect()
}

/// The deletions the destination received, each by the last segments of its path, ids left out.
fn deleted(world: &World) -> Vec<String> {
    let requests = world.destination.requests().into_iter();
    let deletions = requests.filter(|request| request.method == Method::DELETE);
    deletions
        .map(|request| {
            let (_, path) = request.path.split_once("/widgets/").unwrap();
            let segments = path.split('/').filter(|one| one.parse::<u64>().is_err());
            segments.collect::<Vec<_>>().join("/")
        })
        .collect()
}

/// ENG-73, FJ-30, FJ-A4 (part): where a comment's copy holds its attachments, they go before it.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_comment_s_attachments_go_before_it() {
    let world = World::new().await;
    let source = &world.source;
    source.open_issue("acme", "widgets", "ada", "One", None);
    let (one, two) = (
        source.attach("one.png", SHOT),
        source.attach("two.png", SHOT),
    );
    let text = format!("![]({one}) and ![]({two})");
    let id = source.comment("acme", "widgets", 1, "ada", &text);
    after(&world, CYCLE).await;
    assert_eq!(attachments(&world), ["one.png", "two.png"]);

    source.delete_comment("acme", "widgets", id);
    touch(&world, 1);
    let report = after(&world, CYCLE).await;
    assert_eq!(
        (report.comments_removed, report.attachments_removed),
        (1, 2),
        "{report:?}"
    );
    assert!(attachments(&world).is_empty());
    let expected = ["comments/attachments", "comments/attachments", "comments"];
    assert_eq!(deleted(&world), expected);
}

/// FJ-30, ENG-78: while the destination refuses to delete an attachment, the comment that holds
/// it stays, or it would be left behind.
#[tokio::test(flavor = "multi_thread")]
async fn a_comment_waits_for_an_attachment_that_cant_be_deleted() {
    let world = World::new().await;
    let source = &world.source;
    source.open_issue("acme", "widgets", "ada", "One", None);
    let shot = source.attach("one.png", SHOT);
    let id = source.comment("acme", "widgets", 1, "ada", &format!("![]({shot})"));
    after(&world, CYCLE).await;
    let refused = |method: &Method, path: &str, _: &str| {
        *method == Method::DELETE && path.contains("/attachments/")
    };
    world.destination.refuse_writes(422, refused);
    source.delete_comment("acme", "widgets", id);
    touch(&world, 1);
    let report = after(&world, CYCLE).await;
    assert_eq!((report.comments_removed, report.rejected), (0, 1));
    after(&world, CYCLE).await;
    assert_eq!(comments(&world, 1).len(), 1);
    assert_eq!(world.statuses("comment"), ["pending-delete"]);
    assert_eq!(deleted(&world).len(), 1);

    world.destination.accept_writes();
    world.retry(Some("acme/widgets"), None).await.unwrap();
    let report = after(&world, CYCLE).await;
    assert_eq!(
        (report.comments_removed, report.attachments_removed),
        (1, 1)
    );
    assert!(attachments(&world).is_empty());
}

/// FJ-30, ENG-78: two comments with one file hold a copy of it each. A refusal to delete one
/// keeps neither the other nor its comment, and is told once.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_attachment_keeps_no_other_copy_of_its_file() {
    let world = World::new().await;
    let source = &world.source;
    source.open_issue("acme", "widgets", "ada", "One", None);
    let shot = source.attach("one.png", SHOT);
    let text = |which: &str| format!("{which} ![]({shot})");
    let ids =
        ["First", "Second"].map(|which| source.comment("acme", "widgets", 1, "ada", &text(which)));
    after(&world, CYCLE).await;
    after(&world, CYCLE).await;
    assert_eq!(attachments(&world).len(), 2);

    // The first one asked for, whichever it is.
    let first = std::sync::Mutex::new(None);
    let refused = move |method: &Method, path: &str, _: &str| {
        let asked = *method == Method::DELETE && path.contains("/attachments/");
        asked && *first.lock().unwrap().get_or_insert(path.to_string()) == path
    };
    world.destination.refuse_writes(422, refused);
    for id in ids {
        source.delete_comment("acme", "widgets", id);
    }
    touch(&world, 1);
    let report = after(&world, CYCLE).await;
    assert_eq!(
        (report.comments_removed, report.attachments_removed),
        (1, 1),
        "{report:?}"
    );
    let mut seen = world.destination.requests().len();
    for _ in 0..2 {
        after(&world, CYCLE).await;
        assert_eq!(deletes(&world, &mut seen), 0);
    }
    assert_eq!(logged(&world, Kind::Rejected), 1);

    world.destination.accept_writes();
    let entries = world.log().into_iter().map(|logged| logged.entry);
    let refused = entries.filter(|entry| entry.kind == Kind::Rejected);
    let named = refused.filter_map(|entry| entry.origin).next().unwrap();
    let ends = ids.map(|id| format!("@comment:{id}"));
    assert!(ends.iter().any(|end| named.key.ends_with(end)), "{named:?}");
    let object = format!("{}:{}:{}", named.instance, named.kind, named.key);
    let within = Within {
        repository: None,
        destination: None,
        object: Some(&object),
    };
    world.retry_within(within).await.unwrap();
    after(&world, CYCLE).await;
    assert!(attachments(&world).is_empty() && comments(&world, 1).is_empty());
}

/// ENG-73, FJ-30: an attachment an issue's text embeds no more is deleted, once the text that
/// linked to it is written.
#[tokio::test(flavor = "multi_thread")]
async fn an_attachment_no_text_embeds_any_more_is_deleted() {
    let world = World::new().await;
    let source = &world.source;
    let (one, two) = (
        source.attach("one.png", SHOT),
        source.attach("two.png", SHOT),
    );
    let body = format!("![]({one}) and ![]({two})");
    source.open_issue("acme", "widgets", "ada", "One", Some(&body));
    after(&world, CYCLE).await;
    after(&world, CYCLE).await;
    assert_eq!(attachments(&world), ["one.png", "two.png"]);

    source.edit_issue("acme", "widgets", 1, |issue| {
        issue.body = Some(format!("![]({two})"));
    });
    let report = after(&world, CYCLE).await;
    assert_eq!(report.attachments_removed, 1, "{report:?}");
    assert_eq!(attachments(&world), ["two.png"]);

    // A stub embeds none.
    source.delete_issue("acme", "widgets", 1);
    let report = after(&world, CYCLE).await;
    assert_eq!(report.attachments_removed, 1, "{report:?}");
    assert!(attachments(&world).is_empty());
}

/// ENG-73, GL-33: where the repository holds a file for every text, it goes with the last one.
#[tokio::test(flavor = "multi_thread")]
async fn a_shared_attachment_goes_with_its_last_referrer() {
    let mut world = World::new().await;
    world.connectors = support::numbering_registry;
    let source = &world.source;
    let shot = source.attach("one.png", SHOT);
    let text = format!("![]({shot})");
    source.open_issue("acme", "widgets", "ada", "One", Some(&text));
    let id = source.comment("acme", "widgets", 1, "ada", &text);
    after(&world, CYCLE).await;
    assert_eq!(attachments(&world), ["one.png"]);

    source.edit_issue("acme", "widgets", 1, |issue| issue.body = None);
    let report = after(&world, CYCLE).await;
    assert_eq!(report.attachments_removed, 0, "{report:?}");
    source.delete_comment("acme", "widgets", id);
    touch(&world, 1);
    let report = after(&world, CYCLE).await;
    assert_eq!(
        (report.comments_removed, report.attachments_removed),
        (1, 1),
        "{report:?}"
    );
    assert!(attachments(&world).is_empty());
}
