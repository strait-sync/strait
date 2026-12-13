// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Comments, minimized comments and reactions from a fake-forge source to a fake-forge
//! destination (ticket #22): read with their issue, written under its copy by Strait's
//! account in the order the source created them, the attribution header carrying the
//! source's date.

#[allow(dead_code)]
mod support;

use jiff::SignedDuration;
use strait_fake_forge::api;
use support::World;

fn reaction(emoji: &str, count: u64) -> api::Reaction {
    api::Reaction {
        emoji: emoji.into(),
        count,
    }
}

/// The comment listings the source served since `seen`.
fn comment_reads(world: &World, seen: &mut usize) -> usize {
    let requests = world.source.requests();
    let count = requests[*seen..]
        .iter()
        .filter(|request| request.path.ends_with("/comments"))
        .count();
    *seen = requests.len();
    count
}

fn bodies(comments: &[api::Comment]) -> Vec<&str> {
    comments
        .iter()
        .map(|comment| comment.body.as_deref().unwrap_or_default())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn comments_are_written_under_their_issues_copy_in_order_by_strait() {
    let world = World::new().await;
    world.source.user("bob", "bob-token");
    let issue = world.source.open_issue(
        "acme",
        "widgets",
        "ada",
        "Widgets break",
        Some("It breaks."),
    );
    world.clock.advance(SignedDuration::from_mins(1));
    let first = world
        .source
        .comment("acme", "widgets", issue, "bob", "Same here.");
    world.clock.advance(SignedDuration::from_mins(1));
    let second = world
        .source
        .comment("acme", "widgets", issue, "ada", "Buy cheap widgets");
    world
        .source
        .edit_comment("acme", "widgets", first, |comment| {
            comment.reactions = vec![reaction("👍", 3), reaction("\u{2764}\u{FE0F}", 1)];
        });
    world
        .source
        .edit_comment("acme", "widgets", second, |comment| {
            comment.minimized = Some("spam".into());
        });
    world.source.edit_issue("acme", "widgets", issue, |issue| {
        issue.reactions = vec![reaction("🎉", 2)];
    });
    world.clock.advance(SignedDuration::from_mins(1));

    let report = world.run_once().await;
    assert_eq!(
        (
            report.issues_created,
            report.comments_read,
            report.comments_created,
            report.failures
        ),
        (1, 2, 2, 0),
        "{report:?}"
    );

    let copies = world.destination.comments("replicas", "widgets", 1);
    assert_eq!(copies.len(), 2);
    // Created by Strait's account, at the destination's time (FJ-24).
    assert!(
        copies
            .iter()
            .all(|copy| copy.author.as_ref().unwrap().login == "strait-bot")
    );
    let bodies = bodies(&copies);
    // The attribution header carries the author and the source's date (ENG-47).
    assert!(
        bodies[0].starts_with("<!-- strait:attribution -->\n<!-- strait origin "),
        "{}",
        bodies[0]
    );
    assert!(
        bodies[0].contains("\nbob on Fake Forge · [source]("),
        "{}",
        bodies[0]
    );
    assert!(
        bodies[0].contains(&format!("#comment-{first}) · 2026-05-28\n")),
        "{}",
        bodies[0]
    );
    // Reactions in the footer, in the source's order, U+FE0F removed (GH-32, ENG-45).
    assert!(
        bodies[0].ends_with(
            "\n\nSame here.\n\n<!-- strait:reactions -->\n👍 3 · \u{2764} 1\n<!-- /strait -->\n"
        ),
        "{}",
        bodies[0]
    );
    // The minimized one in its collapse, the header outside it.
    assert!(
        bodies[1].ends_with(
            "<!-- /strait -->\n<!-- strait:minimized -->\n\
             <details><summary>Hidden on the source as spam</summary>\n\n\
             Buy cheap widgets\n\n</details>\n<!-- /strait -->\n"
        ),
        "{}",
        bodies[1]
    );
    // The issue's copy has its reactions footer too.
    let issue_copy = &world.destination.issues("replicas", "widgets")[0];
    assert!(
        issue_copy
            .body
            .as_deref()
            .unwrap()
            .ends_with("It breaks.\n\n<!-- strait:reactions -->\n🎉 2\n<!-- /strait -->\n"),
        "{:?}",
        issue_copy.body
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn each_changed_issues_comments_are_read_once_and_an_edit_updates_its_copy() {
    let world = World::new().await;
    let commented = world
        .source
        .open_issue("acme", "widgets", "ada", "Commented", None);
    world
        .source
        .open_issue("acme", "widgets", "ada", "Quiet", None);
    let comment = world
        .source
        .comment("acme", "widgets", commented, "ada", "First take");
    world.clock.advance(SignedDuration::from_mins(1));
    let mut seen = 0;

    let report = world.run_once().await;
    assert_eq!(report.comments_created, 1, "{report:?}");
    // One listing for the issue with a comment, none for the one without (GH-A6).
    assert_eq!(comment_reads(&world, &mut seen), 1);

    // Nothing changed: nothing read or written.
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(
        (
            report.comments_read,
            report.comments_created,
            report.comments_updated
        ),
        (0, 0, 0),
        "{report:?}"
    );
    assert_eq!(comment_reads(&world, &mut seen), 0);

    // An edit moves its issue, whose comments are read again; only the edited one's copy
    // is written, as an update.
    world.clock.advance(SignedDuration::from_mins(5));
    world
        .source
        .edit_comment("acme", "widgets", comment, |comment| {
            comment.body = Some("Second take".into());
        });
    world.clock.advance(SignedDuration::from_mins(1));
    let report = world.run_once().await;
    assert_eq!(
        (
            report.comments_read,
            report.comments_created,
            report.comments_updated,
            report.failures
        ),
        (1, 0, 1, 0),
        "{report:?}"
    );
    assert_eq!(comment_reads(&world, &mut seen), 1);
    let copies = world.destination.comments("replicas", "widgets", 1);
    assert_eq!(copies.len(), 1);
    assert!(
        copies[0]
            .body
            .as_deref()
            .unwrap()
            .ends_with("\n\nSecond take"),
        "{:?}",
        copies[0].body
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_comment_stops_the_creates_after_it_and_both_land_in_order_next_pass() {
    let world = World::new().await;
    // The replica first, for the destination to refuse on.
    world.run_once().await;
    world.clock.advance(SignedDuration::from_mins(1));
    let issue = world
        .source
        .open_issue("acme", "widgets", "ada", "Widgets", None);
    for text in ["one", "two"] {
        world.clock.advance(SignedDuration::from_secs(1));
        world.source.comment("acme", "widgets", issue, "ada", text);
    }
    world.clock.advance(SignedDuration::from_mins(1));
    world
        .destination
        .refuse_comment_creates("replicas", "widgets", 1);

    let report = world.run_once().await;
    assert_eq!(
        (report.comments_created, report.failures),
        (0, 1),
        "{report:?}"
    );
    assert!(
        world
            .destination
            .comments("replicas", "widgets", 1)
            .is_empty()
    );

    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(
        (report.comments_created, report.failures),
        (2, 0),
        "{report:?}"
    );
    let copies = world.destination.comments("replicas", "widgets", 1);
    let texts: Vec<_> = bodies(&copies)
        .iter()
        .map(|body| body.rsplit_once("\n\n").unwrap().1)
        .collect();
    assert_eq!(texts, ["one", "two"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_comment_waits_for_its_issues_copy() {
    let world = World::new().await;
    world.run_once().await;
    world.clock.advance(SignedDuration::from_mins(1));
    let issue = world
        .source
        .open_issue("acme", "widgets", "ada", "Widgets", None);
    world
        .source
        .comment("acme", "widgets", issue, "ada", "Waiting");
    world.clock.advance(SignedDuration::from_mins(1));
    world
        .destination
        .refuse_issue_creates("replicas", "widgets", 1);

    let report = world.run_once().await;
    assert_eq!(
        (report.issues_created, report.comments_created),
        (0, 0),
        "{report:?}"
    );

    // The issue lands on the next pass, then its comment, without a new read of either.
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(
        (
            report.issues_created,
            report.comments_created,
            report.failures
        ),
        (1, 1, 0),
        "{report:?}"
    );
    assert_eq!(
        world.destination.comments("replicas", "widgets", 1).len(),
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn reactions_alone_change_no_copy_and_refresh_with_the_next_other_change() {
    let world = World::new().await;
    let issue = world
        .source
        .open_issue("acme", "widgets", "ada", "Widgets", None);
    let comment = world
        .source
        .comment("acme", "widgets", issue, "ada", "First take");
    world.clock.advance(SignedDuration::from_mins(1));
    world.run_once().await;

    // GitHub moves no date for a reaction: no delta read sees it (SCOPE-21).
    world.clock.advance(SignedDuration::from_mins(5));
    world
        .source
        .react_to_comment("acme", "widgets", comment, vec![reaction("🚀", 4)]);
    world.clock.advance(SignedDuration::from_mins(1));
    let report = world.run_once().await;
    assert_eq!(
        (report.comments_read, report.comments_updated),
        (0, 0),
        "{report:?}"
    );
    let copy = &world.destination.comments("replicas", "widgets", 1)[0];
    assert!(
        !copy.body.as_deref().unwrap().contains("strait:reactions"),
        "{:?}",
        copy.body
    );

    // The comment's next other change brings its reactions along.
    world.clock.advance(SignedDuration::from_mins(5));
    world
        .source
        .edit_comment("acme", "widgets", comment, |comment| {
            comment.body = Some("Second take".into());
        });
    world.clock.advance(SignedDuration::from_mins(1));
    let report = world.run_once().await;
    assert_eq!(report.comments_updated, 1, "{report:?}");
    let copy = &world.destination.comments("replicas", "widgets", 1)[0];
    assert!(
        copy.body
            .as_deref()
            .unwrap()
            .ends_with("\n\nSecond take\n\n<!-- strait:reactions -->\n🚀 4\n<!-- /strait -->\n"),
        "{:?}",
        copy.body
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_comment_gone_before_its_copy_leaves_the_queue_and_the_creates_after_it_go_on() {
    let world = World::new().await;
    world.run_once().await;
    world.clock.advance(SignedDuration::from_mins(1));
    let issue = world
        .source
        .open_issue("acme", "widgets", "ada", "Widgets", None);
    let mut ids = Vec::new();
    for text in ["one", "posted by mistake", "three"] {
        world.clock.advance(SignedDuration::from_secs(1));
        ids.push(world.source.comment("acme", "widgets", issue, "ada", text));
    }
    world.clock.advance(SignedDuration::from_mins(1));
    world
        .destination
        .refuse_comment_creates("replicas", "widgets", 1);
    let report = world.run_once().await;
    assert_eq!(
        (report.comments_created, report.failures),
        (0, 1),
        "{report:?}"
    );

    world.source.delete_comment("acme", "widgets", ids[1]);
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(
        (report.comments_created, report.failures),
        (2, 0),
        "{report:?}"
    );
    let copies = world.destination.comments("replicas", "widgets", 1);
    let texts: Vec<_> = bodies(&copies)
        .iter()
        .map(|body| body.rsplit_once("\n\n").unwrap().1)
        .collect();
    assert_eq!(texts, ["one", "three"]);

    // Off the queue: never read again.
    let mut seen = world.source.requests().len();
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(report.comments_created, 0, "{report:?}");
    let reads = world.source.requests()[seen..]
        .iter()
        .filter(|request| request.path.contains("/comments/"))
        .count();
    seen += reads;
    assert_eq!(reads, 0, "{seen}");
}
