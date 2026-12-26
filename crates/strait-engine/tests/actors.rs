// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Actor checks and the re-renders they lead to (ticket #41: SCOPE-22, ENG-10, ENG-55, ENG-56,
//! GH-25, GH-26; ENG-A14): who is found renamed, or gone, and what becomes of the copies that
//! credit them.

#[allow(dead_code)]
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use jiff::SignedDuration;
use strait_engine::{Daemon, Report, Stop};
use strait_fake_forge::Answer;
use strait_sdk::model::IssueState;
use support::{World, registry};

/// A quarter of the default attribution bound (ENG-10).
const CHECK: SignedDuration = SignedDuration::from_mins(15);

/// Copies what the source holds, and lets a cycle pass, so that what was written the second its
/// cursors were taken isn't read again.
async fn copied(world: &World) {
    after(world, SignedDuration::ZERO).await;
    after(world, SignedDuration::from_mins(5)).await;
}

async fn after(world: &World, time: SignedDuration) -> Report {
    world.clock.advance(time);
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    report
}

/// The bodies of the copies of `widgets`' issues, by number.
fn bodies(world: &World) -> Vec<String> {
    let copies = world.destination.issues("replicas", "widgets");
    copies
        .into_iter()
        .map(|copy| copy.body.unwrap_or_default())
        .collect()
}

/// What a forge was asked while `during` ran: each request's method and path.
fn asked(requests: &[strait_fake_forge::Recorded]) -> Vec<String> {
    let line = |request: &strait_fake_forge::Recorded| {
        format!(
            "{} {}",
            request.method,
            request.path.trim_start_matches("/api")
        )
    };
    requests.iter().map(line).collect()
}

/// ENG-55: an Actor's objects take their new login with no read of the source, and each copy
/// costs one read and one write.
#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_actors_copies_have_their_header_rewritten_alone() {
    let world = World::new().await;
    world.source.user("bea", "bea-token");
    for title in ["One", "Two"] {
        world
            .source
            .open_issue("acme", "widgets", "bea", title, Some("By @bea, of bea."));
    }
    world
        .source
        .open_issue("acme", "widgets", "ada", "Three", None);
    copied(&world).await;
    let before = bodies(&world);
    assert!(before[0].contains("\nbea on "), "{}", before[0]);

    world.source.rename_user("bea", "beatrix");
    let (source, destination) = (
        world.source.requests().len(),
        world.destination.requests().len(),
    );
    let report = after(&world, CHECK).await;

    assert_eq!(report.slots.get("actor_check"), Some(&1), "{report:?}");
    let expected: Vec<String> = before
        .iter()
        .map(|body| body.replacen("\nbea on ", "\nbeatrix on ", 1))
        .collect();
    assert_eq!(bodies(&world), expected);
    assert_eq!(report.issues_updated, 2, "{report:?}");
    assert_eq!(report.corrections, 0, "{report:?}");
    let source = asked(&world.source.requests()[source..]);
    assert!(
        !source.iter().any(|request| request.contains("/issues")),
        "{source:#?}"
    );
    let destination = asked(&world.destination.requests()[destination..]);
    let of = |number: u64| {
        let path = format!("/repositories/replicas/widgets/issues/{number}");
        let requests = destination
            .iter()
            .filter(|request| request.ends_with(&path));
        requests
            .map(|request| request.split(' ').next().unwrap())
            .collect::<Vec<_>>()
    };
    // The read before the write, the write, and the write's own read back.
    assert_eq!(of(1), ["GET", "PATCH", "GET"], "{destination:#?}");
    assert_eq!(of(2), ["GET", "PATCH", "GET"], "{destination:#?}");
    assert!(of(3).is_empty(), "{destination:#?}");

    let report = after(&world, CHECK).await;
    assert_eq!(report.issues_updated, 0, "{report:?}");

    // Each is recorded as its copy holds it: renamed again, the same goes.
    world.source.rename_user("beatrix", "rose");
    let report = after(&world, CHECK).await;
    assert_eq!(
        (report.headers_rewritten, report.corrections),
        (2, 0),
        "{report:?}"
    );
}

/// The requests for one issue among `requests`, by their methods.
fn of_issue(requests: &[String], repository: &str, number: u64) -> Vec<String> {
    let path = format!("/repositories/{repository}/issues/{number}");
    let requests = requests.iter().filter(|request| request.ends_with(&path));
    requests
        .map(|request| request.split(' ').next().unwrap().to_string())
        .collect()
}

/// What each forge is asked for the issues of `widgets` from now on, by number.
struct Watched {
    source: usize,
    destination: usize,
}

impl Watched {
    fn from_now(world: &World) -> Watched {
        Watched {
            source: world.source.requests().len(),
            destination: world.destination.requests().len(),
        }
    }

    fn read(&self, world: &World, number: u64) -> Vec<String> {
        let requests = asked(&world.source.requests()[self.source..]);
        of_issue(&requests, "acme/widgets", number)
    }

    fn written(&self, world: &World, number: u64) -> Vec<String> {
        let requests = asked(&world.destination.requests()[self.destination..]);
        of_issue(&requests, "replicas/widgets", number)
    }

    /// How often the source was asked for accounts.
    fn checks(&self, world: &World) -> usize {
        let requests = asked(&world.source.requests()[self.source..]);
        let checks = requests.iter().filter(|request| request.contains("/users"));
        checks.count()
    }
}

/// ENG-55: a copy that no longer holds what Strait wrote is rendered whole, from one read of the
/// source, and the read that found it is the only one of the copy.
#[tokio::test(flavor = "multi_thread")]
async fn a_drifted_copy_is_rendered_whole_from_one_read_of_the_source() {
    let world = World::new().await;
    world.source.user("bea", "bea-token");
    for title in ["One", "Two"] {
        world
            .source
            .open_issue("acme", "widgets", "bea", title, Some("As written."));
    }
    copied(&world).await;
    let before = bodies(&world);
    world
        .destination
        .edit_issue("replicas", "widgets", 1, |issue| {
            issue.body = Some("Edited on the replica.".into());
        });
    world.source.rename_user("bea", "beatrix");

    let watched = Watched::from_now(&world);
    let report = after(&world, CHECK).await;

    let expected: Vec<String> = before
        .iter()
        .map(|body| body.replacen("\nbea on ", "\nbeatrix on ", 1))
        .collect();
    assert_eq!(bodies(&world), expected);
    assert_eq!(report.corrections, 1, "{report:?}");
    assert_eq!(watched.read(&world, 1), ["GET"]);
    assert_eq!(watched.written(&world, 1), ["GET", "PATCH", "GET"]);
    assert!(watched.read(&world, 2).is_empty());
    assert_eq!(watched.written(&world, 2), ["GET", "PATCH", "GET"]);
}

/// SCOPE-22: whatever an Actor did on an object, its copy takes their new login: an issue they
/// are assigned to, one they closed, a comment, a release.
#[tokio::test(flavor = "multi_thread")]
async fn every_object_crediting_a_renamed_actor_takes_their_new_login() {
    let world = World::new().await;
    world.source.user("bea", "bea-token");
    let (ada, bea) = (world.source.who("ada"), world.source.who("bea"));
    let issue = |title: &str| {
        world
            .source
            .open_issue("acme", "widgets", "ada", title, Some("Text."))
    };
    let (assigned, closed) = (issue("Assigned"), issue("Closed"));
    world
        .source
        .edit_issue("acme", "widgets", assigned, |issue| {
            issue.assignees = vec![ada, bea.clone()];
        });
    world.source.edit_issue("acme", "widgets", closed, |issue| {
        issue.state = IssueState::Closed;
        issue.closed_at = Some(world.now());
        issue.closed_by = Some(bea.clone());
    });
    world
        .source
        .comment("acme", "widgets", assigned, "bea", "Mine.");
    world.source.create_release("acme", "widgets", "bea", "v1");
    copied(&world).await;

    let texts = || {
        let mut texts = bodies(&world);
        let comments = world.destination.comments("replicas", "widgets", assigned);
        texts.extend(comments.into_iter().filter_map(|comment| comment.body));
        let releases = world.destination.releases("replicas", "widgets");
        texts.extend(releases.into_iter().filter_map(|release| release.body));
        texts
    };
    let before = texts();
    assert_eq!(before.len(), 4);
    for text in &before {
        assert!(text.contains("bea"), "{text}");
    }

    world.source.rename_user("bea", "rose");
    let report = after(&world, CHECK).await;

    let expected: Vec<String> = before
        .iter()
        .map(|text| text.replace("bea", "rose"))
        .collect();
    assert_eq!(texts(), expected);
    assert_eq!(
        (
            report.issues_updated,
            report.comments_updated,
            report.releases_updated,
            report.headers_rewritten,
        ),
        (2, 1, 1, 4),
        "{report:?}"
    );
    assert_eq!((report.actors_renamed, report.corrections), (1, 0));
}

/// GH-25, ADR 0008: an account that is gone has one of its objects read. Credited to the ghost,
/// so are all the others, and the Actor isn't checked any more.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_actors_copies_credit_a_deleted_user_after_one_read() {
    let world = World::new().await;
    world.source.user("bea", "bea-token");
    for title in ["One", "Two", "Three"] {
        world
            .source
            .open_issue("acme", "widgets", "bea", title, Some("By bea."));
    }
    copied(&world).await;
    let before = bodies(&world);

    world.source.delete_user("bea");
    let watched = Watched::from_now(&world);
    let report = after(&world, CHECK).await;

    assert_eq!(
        (report.actors_ghosted, report.issues_updated),
        (1, 3),
        "{report:?}"
    );
    let expected: Vec<String> = before
        .iter()
        .map(|body| body.replacen("\nbea on ", "\na deleted user on ", 1))
        .collect();
    assert_eq!(bodies(&world), expected);
    let reads: usize = (1..=3).map(|n| watched.read(&world, n).len()).sum();
    assert_eq!(reads, 1);

    // Nobody is left to check: the ghost isn't, nor is the account that is gone.
    let watched = Watched::from_now(&world);
    let report = after(&world, CHECK).await;
    assert_eq!(watched.checks(&world), 0);
    assert_eq!((report.actors_ghosted, report.issues_updated), (0, 0));
}

/// ADR 0008: an object that can't be read says nothing of an account that is gone, for ever maybe:
/// another one does, in the next cycle.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_actor_is_told_from_an_object_that_can_be_read() {
    let world = World::new().await;
    world.source.user("bea", "bea-token");
    for title in ["One", "Two", "Three"] {
        world
            .source
            .open_issue("acme", "widgets", "bea", title, None);
    }
    copied(&world).await;
    world
        .source
        .set_issue_unreadable("acme", "widgets", 3, true);
    world.source.delete_user("bea");

    let mut ghosted = 0;
    for time in [CHECK, SignedDuration::from_mins(5)] {
        world.clock.advance(time);
        ghosted += world.run_once().await.actors_ghosted;
    }

    assert_eq!(ghosted, 1);
    for body in bodies(&world) {
        assert!(body.contains("\na deleted user on "), "{body}");
    }
}

/// ENG-6, ENG-9: the reads that tell what became of accounts that are gone wait for the budget as
/// any other pass does. Many gone at once take several cycles, and leave the next sweep its share.
#[tokio::test(flavor = "multi_thread")]
async fn accounts_deleted_at_once_are_told_of_within_the_budget() {
    // 16 requests a cycle, past the reserve. A sweep takes 6, and as many are kept for the next.
    let budget = r#"budgets.api = { windows = [{ limit = 20, period = "5m" }] }"#;
    let world = World::configured("", budget, "").await;
    let accounts: Vec<String> = (1..=12).map(|n| format!("bea-{n}")).collect();
    for login in &accounts {
        world.source.user(login, &format!("{login}-token"));
        world
            .source
            .open_issue("acme", "widgets", login, "One", None);
    }
    let (registry, stop) = (registry(), Stop::default());
    let mut daemon = Daemon::open(&world.config, &world.data, &registry, &world.pacing, &stop)
        .await
        .unwrap();
    // The first hour copies them.
    for _ in 0..12 {
        daemon.next_cycle().await.unwrap();
    }
    assert_eq!(bodies(&world).len(), accounts.len());

    for login in &accounts {
        world.source.delete_user(login);
    }
    let mut ghosted = Vec::new();
    for _ in 0..12 {
        let before = world.source.requests().len();
        let report = daemon.next_cycle().await.unwrap();
        assert_eq!(report.failures, 0, "{report:?}");
        let asked = asked(&world.source.requests()[before..]);
        let api = asked.iter().filter(|request| !request.contains("/git/"));
        assert!(api.count() <= 10, "{asked:#?}");
        for pass in &report.passes {
            assert!(!pass.estimated.is_empty(), "{pass:?}");
        }
        ghosted.push(report.actors_ghosted);
    }
    assert_eq!(ghosted.iter().sum::<usize>(), accounts.len(), "{ghosted:?}");
}

/// ADR 0008: a deleted account's objects show the ghost in its place. One that merely credits an
/// Actor no more says nothing of their account, and the next one is asked.
#[tokio::test(flavor = "multi_thread")]
async fn an_actor_unassigned_while_suspended_is_no_deleted_one() {
    let world = World::new().await;
    world.source.user("bea", "bea-token");
    let bea = world.source.who("bea");
    for title in ["One", "Two"] {
        let number = world
            .source
            .open_issue("acme", "widgets", "ada", title, None);
        world.source.edit_issue("acme", "widgets", number, |issue| {
            issue.assignees = vec![bea.clone()];
        });
    }
    copied(&world).await;
    let before = bodies(&world);

    // The sweep doesn't show it, as it wouldn't for a change made after it.
    world.source.hide_issue_changes("acme", "widgets", true);
    world.source.edit_issue("acme", "widgets", 2, |issue| {
        issue.assignees.clear();
    });
    world.source.suspend_user("bea");
    let watched = Watched::from_now(&world);
    let report = after(&world, CHECK).await;

    assert_eq!(report.actors_ghosted, 0, "{report:?}");
    assert_eq!(bodies(&world)[0], before[0]);
    assert_eq!(watched.read(&world, 1), ["GET"]);
}

/// ADR 0008: an account that isn't found while its objects still credit it is checked again in a
/// day, and its copies stay as they are.
#[tokio::test(flavor = "multi_thread")]
async fn a_suspended_actor_keeps_their_name_and_is_checked_daily() {
    let world = World::new().await;
    world.source.user("bea", "bea-token");
    world
        .source
        .open_issue("acme", "widgets", "bea", "One", None);
    copied(&world).await;
    let before = bodies(&world);

    world.source.suspend_user("bea");
    let watched = Watched::from_now(&world);
    let report = after(&world, CHECK).await;
    assert_eq!(watched.read(&world, 1), ["GET"]);
    assert_eq!((report.actors_ghosted, report.issues_updated), (0, 0));

    // The next check leaves them out: there is no one else to ask for.
    let watched = Watched::from_now(&world);
    after(&world, CHECK).await;
    assert_eq!(watched.checks(&world), 0);
    assert!(watched.read(&world, 1).is_empty());

    world.source.reinstate_user("bea");
    world.source.rename_user("bea", "beatrix");
    after(&world, SignedDuration::from_hours(24)).await;
    assert_eq!(
        bodies(&world),
        [before[0].replacen("\nbea on ", "\nbeatrix on ", 1)]
    );
}

/// GH-26: a source that is asked for each Actor alone is checked daily, which the report says.
#[tokio::test(flavor = "multi_thread")]
async fn a_source_asked_for_each_actor_alone_is_checked_daily() {
    let world = World::new().await;
    world.source.user("bea", "bea-token");
    world
        .source
        .open_issue("acme", "widgets", "bea", "One", None);
    world.source.list_users(false);
    // The first cycle reads the issue, then checks who it credits.
    let report = after(&world, SignedDuration::ZERO).await;
    assert_eq!(Vec::from_iter(&report.actors_one_by_one), ["alpha"]);
    after(&world, SignedDuration::from_mins(5)).await;

    world.source.rename_user("bea", "beatrix");
    let watched = Watched::from_now(&world);
    after(&world, SignedDuration::from_hours(23)).await;
    assert_eq!(watched.checks(&world), 0);
    assert!(bodies(&world)[0].contains("\nbea on "));

    after(&world, SignedDuration::from_hours(1)).await;
    assert!(bodies(&world)[0].contains("\nbeatrix on "));
}

/// ADR 0008: an Actor left out of a check may have been renamed before it, which a source that
/// answers only for what changed since the last check wouldn't tell.
#[tokio::test(flavor = "multi_thread")]
async fn an_actor_renamed_while_left_out_of_the_checks_is_found_once_asked_for_again() {
    let world = World::new().await;
    world.source.user("bea", "bea-token");
    for author in ["ada", "bea"] {
        world
            .source
            .open_issue("acme", "widgets", author, "By them", None);
    }
    world.source.list_users(false);
    copied(&world).await;

    world.source.suspend_user("bea");
    world
        .source
        .set_issue_unreadable("acme", "widgets", 2, true);
    let checked = SignedDuration::from_hours(24) - SignedDuration::from_mins(5);
    world.clock.advance(checked);
    world.run_once().await;
    // What their objects say is read after that check: a day later is after the next one.
    world
        .source
        .set_issue_unreadable("acme", "widgets", 2, false);
    after(&world, SignedDuration::from_mins(5)).await;

    after(&world, SignedDuration::from_hours(6)).await;
    world.source.reinstate_user("bea");
    world.source.rename_user("bea", "beatrix");
    let day_later = SignedDuration::from_hours(18) - SignedDuration::from_mins(5);
    after(&world, day_later).await;
    assert!(bodies(&world)[1].contains("\nbea on "), "not asked for");
    after(&world, SignedDuration::from_hours(24)).await;

    let body = &bodies(&world)[1];
    assert!(body.contains("\nbeatrix on "), "{body}");
}

/// ENG-55: a renamed repository's copies have the links in their header rewritten with no read
/// of the source, below every source change.
#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_repositorys_copies_have_their_header_rewritten_alone() {
    let world = World::new().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "One", Some("Plain text."));
    copied(&world).await;
    let before = bodies(&world);
    world.source.rename("acme", "widgets", "gadgets");

    let source = world.source.requests().len();
    let report = after(&world, SignedDuration::from_mins(5)).await;

    let copies = world.destination.issues("replicas", "gadgets");
    assert_eq!(
        copies[0].body.as_deref(),
        Some(&*before[0].replacen("/acme/widgets/issues/1", "/acme/gadgets/issues/1", 1))
    );
    assert_eq!((report.headers_rewritten, report.issues_updated), (1, 1));
    let source = asked(&world.source.requests()[source..]);
    assert!(
        of_issue(&source, "acme/gadgets", 1).is_empty(),
        "{source:#?}"
    );
}

/// ENG-55: a release whose header couldn't be written waits for the next cycle, with no read of
/// the source and no second write.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_whose_header_was_not_written_is_not_rendered_whole_instead() {
    let world = World::new().await;
    world.source.user("bea", "bea-token");
    world.source.create_release("acme", "widgets", "bea", "v1");
    copied(&world).await;
    world.source.rename_user("bea", "beatrix");

    let refused = Arc::new(AtomicUsize::new(0));
    let destination = world.destination.clone();
    let count = refused.clone();
    world.destination.on_api_request(move |method, path| {
        if method == "PATCH" && path.contains("/releases/") {
            count.fetch_add(1, Ordering::Relaxed);
            destination.answer_api([Answer::Unavailable(500)]);
        }
    });
    let source = world.source.requests().len();
    world.clock.advance(CHECK);
    let report = world.run_once().await;

    assert_eq!(refused.load(Ordering::Relaxed), 1, "{report:?}");
    let source = asked(&world.source.requests()[source..]);
    assert!(
        !source.iter().any(|request| request.contains("/releases")),
        "{source:#?}"
    );

    world.destination.on_api_request(|_, _| {});
    after(&world, SignedDuration::from_mins(5)).await;
    let releases = world.destination.releases("replicas", "widgets");
    let body = releases[0].body.as_deref().unwrap();
    assert!(body.contains("\nbeatrix on "), "{body}");
}
