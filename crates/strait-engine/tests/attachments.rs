// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Attachments embedded in bodies, from a fake-forge source to a fake-forge destination: their
//! bytes moved by the engine into the list of the copy that embeds them, or into the replica
//! where the destination keeps them there, and the body's links rewritten (ticket #37).

#[allow(dead_code)]
mod support;

use http::Method;
use jiff::SignedDuration;
use strait_engine::Report;
use strait_engine::retry::Within;
use strait_engine::sync_log::Kind;
use strait_fake_forge::api;
use support::{World, numbering_registry};

const SHOT: &[u8] = b"\x89PNG, and the rest of an image\n";

fn open_issue(world: &World, body: &str) -> u64 {
    world
        .source
        .open_issue("acme", "widgets", "ada", "Widgets break", Some(body))
}

/// The bodies of the replica's issues, by number.
fn bodies(world: &World) -> Vec<String> {
    let issues = world.destination.issues("replicas", "widgets").into_iter();
    issues.map(|issue| issue.body.unwrap_or_default()).collect()
}

/// What the replica holds, oldest first.
fn held(world: &World) -> Vec<api::Attachment> {
    let held = world.destination.attachments("replicas", "widgets");
    held.into_iter().map(|(attachment, _)| attachment).collect()
}

/// The URL a body links an attachment of the replica by: on the origin the destination is
/// configured with, whatever the forge takes for its own.
fn linked(world: &World, attachment: &api::Attachment) -> String {
    format!("{}attachments/{}", world.destination.url(), attachment.id)
}

/// How many entries of `kind` the log has on attachments, by what they name.
fn entries(world: &World, kind: Kind, field: &str) -> usize {
    let log = world.log();
    log.iter()
        .filter(|logged| logged.entry.kind == kind && logged.entry.field.as_deref() == Some(field))
        .count()
}

/// How many times the source's storage was asked for an attachment.
fn downloads(world: &World) -> usize {
    let requests = world.source.requests();
    requests
        .iter()
        .filter(|request| request.path.starts_with("/attachments/"))
        .count()
}

/// The writes the destination got since `seen`, as `METHOD last/segments`.
fn writes(world: &World, seen: &mut usize) -> Vec<String> {
    let requests = world.destination.requests();
    let writes = requests[*seen..]
        .iter()
        .filter(|request| request.method != Method::GET)
        .filter_map(|request| {
            let (_, path) = request.path.split_once("/replicas/widgets/")?;
            let path = path.split('?').next().unwrap_or_default();
            Some(format!("{} {path}", request.method))
        })
        .collect();
    *seen = requests.len();
    writes
}

/// A pass five minutes later.
async fn next(world: &World) -> Report {
    world.clock.advance(SignedDuration::from_mins(5));
    world.run_once().await
}

/// An attachment of the first issue's, set aside for its uploads failing three times, which
/// they do no more.
async fn set_aside(world: &World) -> String {
    let shot = world.source.attach("shot.png", SHOT);
    open_issue(world, &format!("![]({shot})"));
    world
        .destination
        .refuse_writes(502, |_, path, _| path.ends_with("/attachments"));
    for _ in 0..3 {
        next(world).await;
    }
    assert_eq!(entries(world, Kind::Degraded, "bytes"), 1);
    world.destination.accept_writes();
    shot
}

/// How many requests the source got since `seen`, but for the Actor checks, which not every
/// cycle runs.
fn asked(world: &World, seen: &mut usize) -> usize {
    let requests = world.source.requests();
    let requests = requests
        .iter()
        .filter(|request| !request.path.starts_with("/api/users"))
        .count();
    requests - std::mem::replace(seen, requests)
}

/// What a pass did of attachments: copied, and lost.
fn attachments(report: &Report) -> (usize, usize) {
    (report.attachments_copied, report.attachments_degraded)
}

/// FJ-30, FJ-A6 (part), GH-A12 (part), ENG-43: an issue's attachment goes into its copy's own
/// list, and a comment's into the comment's, once each exists. Their bodies are then rewritten
/// to link to them on the destination's configured origin.
#[tokio::test(flavor = "multi_thread")]
async fn an_attachment_goes_into_the_list_of_the_copy_that_embeds_it() {
    let world = World::new().await;
    let shot = world.source.attach("shot.png", SHOT);
    let log = world.source.attach("run.log", b"it broke\n");
    let issue = open_issue(&world, &format!("Look: ![a shot]({shot})"));
    world.source.comment(
        "acme",
        "widgets",
        issue,
        "ada",
        &format!("The [log]({log})."),
    );

    let report = world.run_once().await;
    assert_eq!((report.failures, report.rejected), (0, 0), "{report:?}");
    assert_eq!(attachments(&report), (2, 0), "{report:?}");
    assert_eq!((report.issues_created, report.comments_created), (1, 1));

    let comment = world.destination.comments("replicas", "widgets", 1);
    let found = world.destination.attachments("replicas", "widgets");
    let [(of_issue, bytes), (of_comment, _)] = &found[..] else {
        panic!("two attachments, not {found:?}");
    };
    assert_eq!((of_issue.issue, of_issue.comment), (Some(1), None));
    assert_eq!(
        (of_comment.issue, of_comment.comment),
        (None, Some(comment[0].id))
    );
    assert_eq!(
        (of_issue.name.as_str(), of_comment.name.as_str()),
        ("shot.png", "run.log")
    );
    assert_eq!(bytes, SHOT);

    let body = bodies(&world).remove(0);
    let to = linked(&world, of_issue);
    assert!(body.contains(&format!("![a shot]({to})")), "{body}");
    assert!(!body.contains(&shot), "{body}");
    let body = comment[0].body.as_deref().unwrap();
    let to = linked(&world, of_comment);
    assert!(body.contains(&format!("[log]({to})")), "{body}");

    // Everything is written: the next pass has nothing left to do.
    let mut seen = 0;
    writes(&world, &mut seen);
    let report = next(&world).await;
    assert_eq!((report.failures, attachments(&report)), (0, (0, 0)));
    assert_eq!(writes(&world, &mut seen), Vec::<String>::new());
    assert_eq!(downloads(&world), 2);
}

/// FJ-A6 (part): the issue is created, its attachment uploaded, then its body rewritten.
#[tokio::test(flavor = "multi_thread")]
async fn an_issue_is_created_then_its_attachment_then_its_body_is_rewritten() {
    let world = World::new().await;
    let shot = world.source.attach("shot.png", SHOT);
    open_issue(&world, &format!("![]({shot})"));
    world.run_once().await;
    let mut writes = writes(&world, &mut 0);
    writes.retain(|write| write.contains("issues"));
    assert_eq!(
        writes,
        [
            "POST issues",
            "PUT issues/1/lock",
            "POST issues/1/attachments",
            "PATCH issues/1"
        ]
    );
}

/// GL-32, GL-A5 (part): a destination that keeps attachments in the repository gets each one
/// once, before the bodies that embed it, whose first write links to it.
#[tokio::test(flavor = "multi_thread")]
async fn an_attachment_a_repository_holds_is_uploaded_once_for_every_body() {
    let mut world = World::new().await;
    world.connectors = numbering_registry;
    let shot = world.source.attach("shot.png", SHOT);
    let issue = open_issue(&world, &format!("![one]({shot}) ![two]({shot})"));
    let again = format!("See ![]({shot})");
    world
        .source
        .comment("acme", "widgets", issue, "ada", &again);

    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(attachments(&report), (1, 0), "{report:?}");
    assert_eq!((report.issues_created, report.issues_updated), (1, 0));
    assert_eq!((report.comments_created, report.comments_updated), (1, 0));
    let held = held(&world);
    let [attachment] = &held[..] else {
        panic!("one attachment, not {held:?}");
    };
    assert_eq!((attachment.issue, attachment.comment), (None, None));
    let to = linked(&world, attachment);
    assert_eq!(bodies(&world)[0].matches(&to).count(), 2);
    let comments = world.destination.comments("replicas", "widgets", 1);
    assert!(comments[0].body.as_deref().unwrap().contains(&to));
}

/// An edit that embeds another attachment uploads that one alone, before the body's one write.
#[tokio::test(flavor = "multi_thread")]
async fn an_edit_uploads_only_what_it_adds() {
    let world = World::new().await;
    let first = world.source.attach("first.png", SHOT);
    let issue = open_issue(&world, &format!("![]({first})"));
    world.run_once().await;
    let mut seen = 0;
    writes(&world, &mut seen);

    let second = world.source.attach("second.png", SHOT);
    world.clock.advance(SignedDuration::from_mins(1));
    world.source.edit_issue("acme", "widgets", issue, |issue| {
        issue.body = Some(format!("![]({first}) ![]({second})"));
    });
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(attachments(&report), (1, 0), "{report:?}");
    assert_eq!(
        writes(&world, &mut seen),
        ["POST issues/1/attachments", "PATCH issues/1"]
    );
    let body = bodies(&world).remove(0);
    for attachment in held(&world) {
        assert!(body.contains(&linked(&world, &attachment)), "{body}");
    }
}

/// GH-37, GH-A12 (part), ENG-39: an attachment whose download fails is incomplete. Its body
/// syncs with the source's link, and the loss is logged once.
#[tokio::test(flavor = "multi_thread")]
async fn an_attachment_that_cant_be_downloaded_keeps_its_source_link() {
    let world = World::new().await;
    let shot = world.source.attach("shot.png", SHOT);
    world.source.lose_attachment(&shot);
    open_issue(&world, &format!("Look: ![a shot]({shot})"));

    let report = world.run_once().await;
    assert_eq!((report.failures, report.rejected), (0, 0), "{report:?}");
    assert_eq!(attachments(&report), (0, 1), "{report:?}");
    let body = bodies(&world).remove(0);
    assert!(body.contains(&format!("![a shot]({shot})")), "{body}");
    assert_eq!(entries(&world, Kind::Degraded, "bytes"), 1);
    assert_eq!(downloads(&world), 1);

    let report = next(&world).await;
    assert_eq!((report.failures, attachments(&report)), (0, (0, 0)));
    assert_eq!(entries(&world, Kind::Degraded, "bytes"), 1);
    assert_eq!(downloads(&world), 1);
}

/// FJ-30, FJ-A6 (part), ENG-39: what the destination refuses, for its size, for its type or
/// because it takes none, keeps its source link with one entry, until `strait retry`.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_attachment_keeps_its_source_link_until_retried() {
    let world = World::new().await;
    let big = world.source.attach("big.png", &[b'x'; 200]);
    let program = world.source.attach("setup.exe", b"MZ");
    let shot = world.source.attach("shot.png", SHOT);
    open_issue(&world, &format!("![]({big}) [it]({program}) ![]({shot})"));
    world.destination.set_attachment_size_limit(Some(100));
    world.destination.refuse_attachment_types(&[".exe"]);

    let report = world.run_once().await;
    assert_eq!((report.failures, report.rejected), (0, 0), "{report:?}");
    assert_eq!(attachments(&report), (1, 2), "{report:?}");
    let body = bodies(&world).remove(0);
    assert!(body.contains(&big) && body.contains(&program), "{body}");
    assert!(!body.contains(&shot), "{body}");
    let lost =
        |world: &World| ["size", "content_type"].map(|field| entries(world, Kind::Degraded, field));
    assert_eq!(lost(&world), [1, 1]);

    let report = next(&world).await;
    assert_eq!((report.failures, attachments(&report)), (0, (0, 0)));
    assert_eq!(downloads(&world), 3);

    world.destination.set_attachment_size_limit(None);
    world.destination.refuse_attachment_types(&[]);
    let retried = world.retry_within(Within::default()).await.unwrap();
    assert_eq!(retried.cleared.len(), 2, "{retried:?}");
    let report = next(&world).await;
    assert_eq!((report.failures, attachments(&report)), (0, (2, 0)));
    let body = bodies(&world).remove(0);
    assert!(!body.contains(&big) && !body.contains(&program), "{body}");
    assert_eq!(lost(&world), [1, 1]);
}

/// FJ-10, FJ-30: a destination that takes no attachment is sent none, and what is known of it
/// changing tries them again by itself (ENG-78).
#[tokio::test(flavor = "multi_thread")]
async fn a_destination_that_takes_attachments_again_gets_them() {
    let world = World::new().await;
    let shot = world.source.attach("shot.png", SHOT);
    open_issue(&world, &format!("![]({shot})"));
    world.destination.disable_attachments(true);
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(attachments(&report), (0, 1), "{report:?}");
    assert_eq!(downloads(&world), 0);
    assert!(bodies(&world)[0].contains(&shot));

    world.destination.disable_attachments(false);
    world.clock.advance(SignedDuration::from_hours(25));
    let report = world.run_once().await;
    assert_eq!((report.failures, attachments(&report)), (0, (1, 0)));
    assert!(!bodies(&world)[0].contains(&shot));
}

/// GL-32, GL-A5 (part), SCOPE-11: where the probe finds attachments not writable, every body
/// keeps its source links, and the scope has the one record of it.
#[tokio::test(flavor = "multi_thread")]
async fn attachments_a_destination_cant_hold_are_degraded_once_for_its_scope() {
    let mut world = World::new().await;
    world.connectors = numbering_registry;
    world.destination.set_attachments_unwritable(true);
    let shots = ["one.png", "two.png"].map(|name| world.source.attach(name, SHOT));
    for shot in &shots {
        open_issue(&world, &format!("![]({shot})"));
    }
    let report = world.run_once().await;
    assert_eq!((report.failures, report.rejected), (0, 0), "{report:?}");
    assert_eq!(attachments(&report), (0, 0), "{report:?}");
    let kept = bodies(&world);
    assert!(kept[0].contains(&shots[0]) && kept[1].contains(&shots[1]));
    assert_eq!(downloads(&world), 0);
    assert_eq!(entries(&world, Kind::Capability, "attachment"), 1);
    let log = world.log();
    let degraded = log
        .iter()
        .filter(|logged| logged.entry.kind == Kind::Degraded);
    assert_eq!(degraded.count(), 0, "{log:?}");

    // Another version, whose URLs last: they are copied then (ENG-38).
    world.destination.set_attachments_unwritable(false);
    world.destination.set_version(Some("2.0.0"));
    world.clock.advance(SignedDuration::from_hours(25));
    let report = world.run_once().await;
    assert_eq!((report.failures, attachments(&report)), (0, (2, 0)));
    let kept = bodies(&world);
    assert!(!kept[0].contains(&shots[0]) && !kept[1].contains(&shots[1]));
}

/// ENG-14: a storage that throttles says nothing of the attachment: the body syncs, and the
/// attachment is tried again each cycle.
#[tokio::test(flavor = "multi_thread")]
async fn an_attachment_a_throttled_storage_holds_back_is_never_set_aside() {
    let world = World::new().await;
    let shot = world.source.attach("shot.png", SHOT);
    open_issue(&world, &format!("![]({shot})"));
    world.source.throttle_storage(true);
    for _ in 0..4 {
        let report = next(&world).await;
        assert_eq!((report.failures, attachments(&report)), (1, (0, 0)));
        assert!(bodies(&world)[0].contains(&shot));
    }
    world.source.throttle_storage(false);
    let report = next(&world).await;
    assert_eq!((report.failures, attachments(&report)), (0, (1, 0)));
    assert!(!bodies(&world)[0].contains(&shot));
}

/// ENG-14: an attachment whose upload fails alone three times is set aside, and tried again a
/// day later.
#[tokio::test(flavor = "multi_thread")]
async fn an_attachment_whose_upload_keeps_failing_is_tried_again_daily() {
    let world = World::new().await;
    let shot = world.source.attach("shot.png", SHOT);
    open_issue(&world, &format!("![]({shot})"));
    world
        .destination
        .refuse_writes(502, |_, path, _| path.ends_with("/attachments"));
    for _ in 0..2 {
        let report = next(&world).await;
        assert_eq!((report.failures, attachments(&report)), (1, (0, 0)));
    }
    let report = next(&world).await;
    assert_eq!((report.failures, attachments(&report)), (0, (0, 1)));
    assert_eq!(entries(&world, Kind::Degraded, "bytes"), 1);
    world.destination.accept_writes();
    let report = next(&world).await;
    assert_eq!((report.failures, attachments(&report)), (0, (0, 0)));

    world.clock.advance(SignedDuration::from_hours(25));
    let report = world.run_once().await;
    assert_eq!((report.failures, attachments(&report)), (0, (1, 0)));
    assert!(!bodies(&world)[0].contains(&shot));
}

/// PROTO-25, ENG-14: one the destination answers a `500` for, and then a read, is set aside at
/// once, and the instance goes on.
#[tokio::test(flavor = "multi_thread")]
async fn an_attachment_the_destination_fails_on_alone_is_set_aside_at_once() {
    let world = World::new().await;
    let shot = world.source.attach("shot.png", SHOT);
    open_issue(&world, &format!("![]({shot})"));
    world
        .destination
        .refuse_writes(500, |_, path, _| path.ends_with("/attachments"));
    let report = next(&world).await;
    assert_eq!((report.failures, attachments(&report)), (0, (0, 1)));
    assert_eq!(entries(&world, Kind::Degraded, "bytes"), 1);
    world.destination.accept_writes();
    let report = next(&world).await;
    assert_eq!((report.failures, attachments(&report)), (0, (0, 0)));

    world.clock.advance(SignedDuration::from_hours(25));
    let report = world.run_once().await;
    assert_eq!((report.failures, attachments(&report)), (0, (1, 0)));
}

/// GH-37, ENG-78: where the bytes are is asked through the body that embeds the attachment, so
/// one that isn't found through a body is asked for through the next, and freed for both.
#[tokio::test(flavor = "multi_thread")]
async fn an_attachment_not_found_through_one_body_is_asked_for_through_another() {
    let world = World::new().await;
    let shot = world.source.attach("shot.png", SHOT);
    world.source.lose_attachment(&shot);
    let first = open_issue(&world, &format!("The [shot]({shot})"));
    world.run_once().await;
    next(&world).await;
    assert_eq!(downloads(&world), 1);

    // The same body once edited, which still doesn't say where they are: told already.
    world.source.edit_issue("acme", "widgets", first, |issue| {
        issue.body = Some(format!("The [same shot]({shot})"));
    });
    let report = next(&world).await;
    assert_eq!((report.failures, attachments(&report)), (0, (0, 0)));
    assert_eq!(downloads(&world), 2);
    // An edit that leaves the body as it is says nothing new.
    world.source.edit_issue("acme", "widgets", first, |issue| {
        issue.title = "Widgets still break".into();
    });
    next(&world).await;
    assert_eq!(downloads(&world), 2);

    world.source.restore_attachment(&shot, SHOT);
    open_issue(&world, &format!("Look: ![a shot]({shot})"));
    next(&world).await;
    next(&world).await;
    let bodies = bodies(&world);
    assert_eq!(held(&world).len(), 2, "{bodies:?}");
    assert!(
        bodies.iter().all(|body| !body.contains(&shot)),
        "{bodies:?}"
    );
    assert_eq!(entries(&world, Kind::Degraded, "bytes"), 1);
    assert_eq!(entries(&world, Kind::Cleared, "bytes"), 1);
}

/// ENG-78: a retry that is only held back frees nothing: the attachment stays set aside, told
/// once, until it is copied.
#[tokio::test(flavor = "multi_thread")]
async fn an_attachment_whose_retry_is_held_back_stays_set_aside() {
    let world = World::new().await;
    let shot = set_aside(&world).await;
    open_issue(&world, "Nothing here");
    world.source.throttle_storage(true);
    world.clock.advance(SignedDuration::from_hours(25));
    for _ in 0..3 {
        let report = next(&world).await;
        assert_eq!((report.failures, attachments(&report)), (1, (0, 0)));
        assert_eq!(entries(&world, Kind::Cleared, "bytes"), 0);
    }
    world.source.throttle_storage(false);
    let report = next(&world).await;
    assert_eq!((report.failures, attachments(&report)), (0, (1, 0)));
    assert!(!bodies(&world)[0].contains(&shot));
    assert_eq!(entries(&world, Kind::Degraded, "bytes"), 1);
    assert_eq!(entries(&world, Kind::Cleared, "bytes"), 1);
}

/// ENG-78: an attachment set aside that no issue nor comment embeds any more is let go once,
/// though a release's text, which none is copied for, still names it.
#[tokio::test(flavor = "multi_thread")]
async fn an_attachment_only_a_release_names_is_let_go() {
    let world = World::new().await;
    let shot = set_aside(&world).await;
    world.source.edit_issue("acme", "widgets", 1, |issue| {
        issue.body = Some("Never mind.".into());
    });
    let release = world.source.create_release("acme", "widgets", "ada", "v1");
    world
        .source
        .edit_release("acme", "widgets", release, |release| {
            release.body = Some(format!("As shown: ![]({shot})"));
        });
    let report = next(&world).await;
    assert_eq!((report.failures, report.releases_created), (0, 1));
    let mut seen = 0;
    asked(&world, &mut seen);
    next(&world).await;
    let idle = asked(&world, &mut seen);

    world.clock.advance(SignedDuration::from_hours(25));
    next(&world).await;
    assert_eq!(entries(&world, Kind::Cleared, "bytes"), 1);
    asked(&world, &mut seen);
    for _ in 0..2 {
        next(&world).await;
        assert_eq!(asked(&world, &mut seen), idle);
    }
}

/// ENG-78, SCOPE-11: an attachment set aside on a destination that then can't write any waits
/// for that alone: nothing is read again for it.
#[tokio::test(flavor = "multi_thread")]
async fn an_attachment_set_aside_waits_for_the_capability() {
    let mut world = World::new().await;
    world.connectors = numbering_registry;
    let shot = set_aside(&world).await;
    let mut seen = 0;
    asked(&world, &mut seen);
    next(&world).await;
    let idle = asked(&world, &mut seen);

    world.destination.set_attachments_unwritable(true);
    world.destination.set_version(Some("0.9.0"));
    world.clock.advance(SignedDuration::from_hours(25));
    next(&world).await;
    asked(&world, &mut seen);
    for _ in 0..2 {
        next(&world).await;
        assert_eq!(asked(&world, &mut seen), idle);
    }
    assert!(bodies(&world)[0].contains(&shot));
    assert_eq!(entries(&world, Kind::Cleared, "bytes"), 0);
}

/// ENG-29, ENG-32: an issue deleted on the destination took its attachments along: they are
/// uploaded again into the copy that replaces it.
#[tokio::test(flavor = "multi_thread")]
async fn an_issue_deleted_on_the_destination_comes_back_with_its_attachments() {
    let world = World::new().await;
    let first = world.source.attach("first.png", SHOT);
    let issue = open_issue(&world, &format!("![]({first})"));
    world.run_once().await;
    world.destination.delete_issue("replicas", "widgets", 1);

    let second = world.source.attach("second.png", SHOT);
    world.clock.advance(SignedDuration::from_mins(1));
    world.source.edit_issue("acme", "widgets", issue, |issue| {
        issue.body = Some(format!("![]({first}) ![]({second})"));
    });
    next(&world).await;
    let report = next(&world).await;
    assert_eq!((report.failures, attachments(&report)), (0, (0, 0)));

    let issues = world.destination.issues("replicas", "widgets");
    let [copy] = &issues[..] else {
        panic!("one issue, not {issues:?}");
    };
    let body = copy.body.as_deref().unwrap();
    let held = held(&world);
    let mine = held.iter().filter(|held| held.issue == Some(copy.number));
    let links: Vec<String> = mine.map(|held| linked(&world, held)).collect();
    assert_eq!(links.len(), 2, "{held:?}");
    assert!(links.iter().all(|link| body.contains(link)), "{body}");
}
