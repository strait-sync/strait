// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A command a destination ran in a copy's text, as GitLab runs quick actions: the
//! repository halts there before anything else is written, then its copy is restored once,
//! the line as inline code (ENG-57, ENG-A15, NEU-21, NEU-A6).

#[allow(dead_code)]
mod support;

use std::sync::{Arc, Mutex};

use http::Method;
use jiff::SignedDuration;
use strait_engine::Report;
use strait_engine::sync_log::{Kind, Logged};
use strait_fake_forge::Answer;
use strait_sdk::model::{IssueState, Visibility};
use support::World;

/// Runs the next cycle, an hour later.
async fn next(world: &World) -> Report {
    world.clock.advance(SignedDuration::from_hours(1));
    world.run_once().await
}

fn open(world: &World, title: &str, body: &str) -> u64 {
    world
        .source
        .open_issue("acme", "widgets", "ada", title, Some(body))
}

fn logged(world: &World, kind: Kind) -> Vec<Logged> {
    let mut log = world.log();
    log.retain(|logged| logged.entry.kind == kind);
    log
}

/// The replica's authority state, and the entry that halted it.
fn authority(world: &World) -> (String, Option<i64>) {
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row(
            "SELECT state, halted_by FROM authority WHERE repository = ?1",
            [world.origin("widgets").key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
}

/// Whether the state records what Strait last wrote of each copy of `kind`.
fn recorded(world: &World, kind: &str) -> Vec<bool> {
    let connection = rusqlite::Connection::open(world.dir.join("data/state.sqlite")).unwrap();
    let mut statement = connection
        .prepare("SELECT written_fingerprint IS NOT NULL FROM copies WHERE kind = ?1")
        .unwrap();
    let rows = statement.query_map([kind], |row| row.get(0)).unwrap();
    rows.map(Result::unwrap).collect()
}

/// What the destination was asked to change since `seen` requests, by method and path.
fn writes(world: &World, seen: usize) -> Vec<(Method, String)> {
    world.destination.requests()[seen..]
        .iter()
        .filter(|request| request.method != Method::GET && request.path.starts_with("/api/"))
        .map(|request| (request.method.clone(), request.path.clone()))
        .collect()
}

/// The writes since the first one that `method` and `path`'s end tell.
fn from(writes: &[(Method, String)], method: &Method, path: &str) -> Vec<(Method, String)> {
    let first = writes
        .iter()
        .position(|(sent, at)| sent == method && at.ends_with(path));
    writes[first.expect("it was written")..].to_vec()
}

/// ENG-A15, NEU-A6: a create whose answer shows a command halts the repository before any
/// other write, then writes its restore and nothing more: no other issue, no comment, no
/// widening. The lock is the restore's, which the create stopped before.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_escape_halts_the_repository_then_restores_the_copy_once() {
    let world = World::with("ceiling = \"public\"").await;
    world.destination.set_commands(true);
    open(&world, "One", "Steps\n/close SENTINEL\nDone");
    open(&world, "Two", "Text");
    world.source.comment("acme", "widgets", 1, "ada", "Thanks");

    // The state says so by the time the restore is sent.
    let restored_in = Arc::new(Mutex::new(Vec::new()));
    let (seen, state) = (restored_in.clone(), world.dir.join("data/state.sqlite"));
    world.destination.on_api_request(move |method, path| {
        if *method == Method::PATCH && path.ends_with("/issues/1") {
            let connection = rusqlite::Connection::open(&state).unwrap();
            let state: String = connection
                .query_row("SELECT state FROM authority", [], |row| row.get(0))
                .unwrap();
            seen.lock().unwrap().push(state);
        }
    });
    let report = world.run_once().await;
    assert_eq!(*restored_in.lock().unwrap(), ["halted"]);
    let after = from(&writes(&world, 0), &Method::POST, "/issues");
    let methods: Vec<_> = after.iter().map(|(method, _)| method.clone()).collect();
    let restored = [Method::POST, Method::PATCH, Method::PUT];
    assert_eq!(methods, restored, "{after:#?}");
    assert_eq!(
        (report.issues_created, report.issues_updated, report.halted),
        (1, 0, 1),
        "{report:?}"
    );
    assert_eq!((report.widened, report.failures), (0, 1), "{report:?}");

    let copies = world.destination.issues("replicas", "widgets");
    let [copy] = copies.as_slice() else {
        panic!("one copy: {copies:#?}");
    };
    assert!(copy.locked);
    let body = copy.body.as_deref().unwrap();
    assert!(
        body.ends_with("Steps\n`/close SENTINEL`\nDone"),
        "the line is inline code: {body}"
    );
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert_eq!(replica.visibility, Visibility::Private);

    // The escape names the object, and is what halted the repository; the text is in neither.
    let [escape] = logged(&world, Kind::FailedEscape).try_into().unwrap();
    assert_eq!(escape.entry.field.as_deref(), Some("body"));
    assert!(escape.entry.origin.is_some() && escape.entry.copy.is_some());
    assert_eq!(authority(&world), ("halted".into(), Some(escape.id)));
    let [halted] = logged(&world, Kind::Halted).try_into().unwrap();
    assert_eq!(halted.entry.origin, Some(world.origin("widgets")));
    let log = format!("{:?}", world.log());
    assert!(!log.contains("SENTINEL"), "{log}");
    // The restore holds the line in another form than the source's (NEU-18).
    let [degraded] = logged(&world, Kind::Degraded).try_into().unwrap();
    assert_eq!(degraded.entry.origin, escape.entry.origin);
    // It is what Strait last wrote: no later write sends the line again by itself.
    assert_eq!(recorded(&world, "issue"), [true]);
}

/// ENG-57: a sync log that can't be written doesn't leave the repository open to the next
/// write: it is halted, naming an entry only if one was written, and its copy restored.
#[tokio::test(flavor = "multi_thread")]
async fn a_repository_halts_even_where_the_log_cannot_be_written() {
    for unwritable in ["'failed escape', 'halted'", "'failed escape'", "'halted'"] {
        let world = World::new().await;
        world.run_once().await;
        world.destination.set_commands(true);
        let log = rusqlite::Connection::open(world.dir.join("data/log.sqlite")).unwrap();
        log.execute_batch(&format!(
            "CREATE TRIGGER full BEFORE INSERT ON entries WHEN NEW.kind IN ({unwritable})
             BEGIN SELECT RAISE(ABORT, 'full'); END;"
        ))
        .unwrap();
        open(&world, "One", "/close");
        open(&world, "Two", "Text");
        world.clock.advance(SignedDuration::from_hours(1));
        let report = world.run_once().await;
        assert!(report.failures >= 1, "{report:?}");
        let (state, entry) = authority(&world);
        assert_eq!(state, "halted", "{unwritable}");
        assert_eq!(entry.is_some(), unwritable.split(", ").count() == 1);
        let copy = world.destination.issues("replicas", "widgets").remove(0);
        let body = copy.body.unwrap();
        assert!(body.ends_with("`/close`") && copy.locked, "{body}");
        assert_eq!(recorded(&world, "issue"), [true]);

        log.execute_batch("DROP TRIGGER full").unwrap();
        let seen = world.destination.requests().len();
        next(&world).await;
        assert_eq!(writes(&world, seen), []);
        assert_eq!(world.destination.issues("replicas", "widgets").len(), 1);
    }
}

/// ENG-57: nor does a state that fails to take what comes after the halt cost the copy its
/// restore.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_is_restored_even_where_the_state_fails_after_the_halt() {
    for failing in [
        "UPDATE OF halted_by ON authority WHEN NEW.halted_by IS NOT NULL",
        "INSERT ON copies WHEN NEW.kind = 'issue' AND NEW.written_fingerprint IS NULL",
    ] {
        let world = World::new().await;
        world.run_once().await;
        world.destination.set_commands(true);
        let state = rusqlite::Connection::open(world.dir.join("data/state.sqlite")).unwrap();
        state
            .execute_batch(&format!(
                "CREATE TRIGGER failing BEFORE {failing}
                 BEGIN SELECT RAISE(ABORT, 'failing'); END;"
            ))
            .unwrap();
        open(&world, "One", "/close");
        let report = next(&world).await;
        assert_eq!(report.halted, 1, "{failing}: {report:?}");
        assert!(report.failures >= 2, "{failing}: {report:?}");
        assert_eq!(authority(&world).0, "halted");
        let copy = world.destination.issues("replicas", "widgets").remove(0);
        let body = copy.body.unwrap();
        assert!(
            body.ends_with("`/close`") && copy.locked,
            "{failing}: {body}"
        );
        assert_eq!(recorded(&world, "issue"), [true]);
    }
}

/// ENG-57: the state says that the repository is halted before the log is even asked: a run
/// cut short there sends nothing more to it.
#[tokio::test(flavor = "multi_thread")]
async fn a_repository_is_halted_before_its_escape_is_logged() {
    let world = World::new().await;
    world.run_once().await;
    world.destination.set_commands(true);
    let (log, state) = (
        world.dir.join("data/log.sqlite"),
        world.dir.join("data/state.sqlite"),
    );
    let (told, halted) = std::sync::mpsc::channel();
    world.destination.on_api_request(move |method, path| {
        if *method != Method::POST || !path.ends_with("/issues") {
            return;
        }
        // From here on, the log can't be written until the state says so, or for 3 seconds.
        let log = rusqlite::Connection::open(&log).unwrap();
        log.execute_batch("BEGIN IMMEDIATE").unwrap();
        let state = rusqlite::Connection::open(&state).unwrap();
        let told = told.clone();
        std::thread::spawn(move || {
            let halted = || {
                let query = "SELECT state = 'halted' FROM authority";
                state.query_row(query, [], |row| row.get(0)).unwrap()
            };
            let tries = (0..300).any(|_| {
                std::thread::sleep(std::time::Duration::from_millis(10));
                halted()
            });
            log.execute_batch("ROLLBACK").unwrap();
            told.send(tries).unwrap();
        });
    });
    open(&world, "One", "/close");
    let report = next(&world).await;
    assert!(halted.recv().unwrap(), "halted while the log waited");
    assert_eq!((report.halted, report.failures), (1, 1), "{report:?}");
    // The state names the entry once there is one.
    let [escape] = logged(&world, Kind::FailedEscape).try_into().unwrap();
    assert_eq!(authority(&world), ("halted".into(), Some(escape.id)));
}

/// ENG-57, ENG-39: a restore whose lock the destination didn't keep says so: the copy isn't as
/// Strait asked, and nothing more is written to put it right.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_the_destination_kept_in_part_is_reported() {
    let world = World::new().await;
    world.run_once().await;
    world.destination.set_commands(true);
    let destination = world.destination.clone();
    let locked = Mutex::new(false);
    world.destination.on_api_request(move |method, path| {
        let mut locked = locked.lock().unwrap();
        if *method == Method::PUT && path.ends_with("/lock") {
            *locked = true;
        } else if *method == Method::GET && *locked {
            destination.edit_issue("replicas", "widgets", 1, |issue| issue.locked = false);
        }
    });
    open(&world, "One", "/close");
    let report = next(&world).await;
    assert_eq!(report.halted, 1, "{report:?}");
    let degraded = logged(&world, Kind::Degraded);
    let fields: Vec<_> = degraded
        .iter()
        .filter_map(|logged| logged.entry.field.as_deref())
        .collect();
    assert!(
        fields.iter().any(|field| field.contains("locked")),
        "{fields:?}"
    );
    assert_eq!(recorded(&world, "issue"), [true]);
}

/// ENG-27: nothing is written to it after that, whatever the source does.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_written_to_a_halted_repository_after_its_restore() {
    let world = World::new().await;
    world.destination.set_commands(true);
    let one = open(&world, "One", "/close");
    world.run_once().await;
    let seen = world.destination.requests().len();

    world.destination.set_commands(false);
    open(&world, "Two", "Text");
    world.source.edit_issue("acme", "widgets", one, |issue| {
        issue.body = Some("Else".into());
    });
    world.commit_on_source("more");
    let report = next(&world).await;
    assert_eq!(writes(&world, seen), []);
    assert_eq!((report.halted, report.failures), (0, 0), "{report:?}");
    assert_eq!(authority(&world).0, "halted");
}

/// ENG-57: a comment's restore is its body, and an update's too.
#[tokio::test(flavor = "multi_thread")]
async fn a_comments_failed_escape_restores_it_created_or_edited() {
    for edited in [false, true] {
        let world = World::new().await;
        open(&world, "One", "Text");
        let source = &world.source;
        let first = source.comment("acme", "widgets", 1, "ada", "Thanks");
        world.run_once().await;
        world.destination.set_commands(true);
        let seen = world.destination.requests().len();
        world.clock.advance(SignedDuration::from_mins(1));
        if edited {
            source.edit_comment("acme", "widgets", first, |comment| {
                comment.body = Some("And\n/close".into());
            });
        } else {
            source.comment("acme", "widgets", 1, "ada", "And\n/close");
        }
        source.comment("acme", "widgets", 1, "ada", "Last");
        let report = next(&world).await;
        assert_eq!((report.halted, report.failures), (1, 1), "{report:?}");
        let sent: Vec<_> = writes(&world, seen)
            .into_iter()
            .map(|(method, _)| method)
            .collect();
        let write = if edited { Method::PATCH } else { Method::POST };
        assert_eq!(sent, [write, Method::PATCH]);
        let copies = world.destination.comments("replicas", "widgets", 1);
        let body = copies.last().unwrap().body.as_deref().unwrap();
        assert!(body.ends_with("And\n`/close`"), "{body}");
        assert!(recorded(&world, "comment").iter().all(|recorded| *recorded));
    }
}

/// ENG-57, NEU-A6: an issue's update is told by the line its answer lacks; its state is
/// restored with its body, since the command may have changed it.
#[tokio::test(flavor = "multi_thread")]
async fn an_updated_issue_is_restored_with_its_state() {
    let world = World::new().await;
    let one = open(&world, "One", "Text");
    world.run_once().await;
    world.destination.set_commands(true);
    let destination = world.destination.clone();
    let sent = Mutex::new(0);
    world.destination.on_api_request(move |method, _| {
        if *method == Method::PATCH {
            let mut sent = sent.lock().unwrap();
            *sent += 1;
            if *sent == 2 {
                // What `/close` did by then.
                destination.edit_issue("replicas", "widgets", 1, |issue| {
                    issue.state = IssueState::Closed;
                });
            }
        }
    });
    let seen = world.destination.requests().len();
    world.source.edit_issue("acme", "widgets", one, |issue| {
        issue.body = Some("Text\n/close".into());
    });
    let report = next(&world).await;
    assert_eq!((report.halted, report.failures), (1, 1), "{report:?}");
    assert_eq!(writes(&world, seen).len(), 2);
    let copy = world.destination.issues("replicas", "widgets").remove(0);
    assert_eq!(copy.state, IssueState::Open);
    let body = copy.body.unwrap();
    assert!(body.ends_with("Text\n`/close`"), "{body}");
}

/// ENG-57: one restore, never two: one that fails is left for whoever resumes the repository,
/// and a command found when the write was cut short halts it all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_that_fails_is_not_tried_again() {
    let world = World::new().await;
    let one = open(&world, "One", "Text");
    world.run_once().await;
    world.destination.set_commands(true);
    let destination = world.destination.clone();
    world.destination.on_api_request(move |method, _| {
        if *method == Method::PATCH {
            destination.answer_api([Answer::Serve, Answer::Unavailable(503)]);
        }
    });
    world.source.edit_issue("acme", "widgets", one, |issue| {
        issue.body = Some("Text\n/close".into());
    });
    let seen = world.destination.requests().len();
    let report = next(&world).await;
    assert_eq!(report.halted, 1, "{report:?}");
    assert!(report.failures >= 1, "{report:?}");
    assert_eq!(logged(&world, Kind::FailedEscape).len(), 1);
    assert!(writes(&world, seen).len() <= 2);
    // Nothing says what the copy holds, so resuming writes it again (ENG-70).
    assert_eq!(recorded(&world, "issue"), [false]);

    world.destination.on_api_request(|_, _| {});
    let seen = world.destination.requests().len();
    let report = next(&world).await;
    assert_eq!(writes(&world, seen), []);
    assert_eq!((report.halted, report.failures), (0, 0), "{report:?}");
    assert_eq!(authority(&world).0, "halted");
}

/// ENG-84: a restore that landed and isn't recorded, the run cut short in between, leaves its
/// copy `writing`: what it holds by the time the repository is resumed is read first, and what a
/// person wrote there is logged.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_is_writing_until_its_restore_is_recorded() {
    let world = World::new().await;
    world.run_once().await;
    world.destination.set_commands(true);
    let state = || rusqlite::Connection::open(world.dir.join("data/state.sqlite")).unwrap();
    // The record of the restore alone holds a fingerprint.
    state()
        .execute_batch(
            "CREATE TRIGGER failing BEFORE UPDATE ON copies
             WHEN NEW.kind = 'issue' AND NEW.written_fingerprint IS NOT NULL
             BEGIN SELECT RAISE(ABORT, 'failing'); END;",
        )
        .unwrap();
    open(&world, "One", "/close");
    let report = next(&world).await;
    assert_eq!(report.halted, 1, "{report:?}");
    let copy = world.destination.issues("replicas", "widgets").remove(0);
    assert!(copy.body.unwrap().ends_with("`/close`"), "restored");
    assert_eq!(recorded(&world, "issue"), [false]);
    let query = "SELECT status FROM copies WHERE kind = 'issue'";
    let status: String = state().query_row(query, [], |row| row.get(0)).unwrap();
    assert_eq!(status, "writing");
}

/// NEU-21: a command halts the repository even where the replica is lost right after it: no
/// later write would say that it ran.
#[tokio::test(flavor = "multi_thread")]
async fn a_command_halts_a_repository_whose_replica_is_lost_after_it() {
    let world = World::new().await;
    open(&world, "One", "Text");
    world.run_once().await;
    world.destination.set_commands(true);
    let destination = world.destination.clone();
    world.destination.on_api_request(move |method, path| {
        if *method == Method::GET && path.contains("/comments/") {
            destination.answer_api([Answer::NotFound]);
            destination.set_access("replicas", "widgets", false);
        }
    });
    let source = &world.source;
    source.comment("acme", "widgets", 1, "ada", "And\n/close");
    let report = next(&world).await;
    assert_eq!((report.halted, report.disconnected), (1, 0), "{report:?}");
    assert_eq!(logged(&world, Kind::FailedEscape).len(), 1);
    assert_eq!(authority(&world).0, "halted");
    assert_eq!(recorded(&world, "comment"), [false]);
}

/// ENG-25: the archive a write lifted is put back once the copy is restored, as a halted
/// replica's is after any other write.
#[tokio::test(flavor = "multi_thread")]
async fn an_archived_replica_is_archived_again_after_the_restore() {
    let world = World::new().await;
    open(&world, "One", "Text");
    world.run_once().await;
    world.destination.set_commands(true);
    world.source.comment("acme", "widgets", 1, "ada", "/close");
    world
        .source
        .update_repository("acme", "widgets", |widgets| widgets.archived = true);
    next(&world).await;
    assert_eq!(authority(&world).0, "halted");

    // Archived before the comment came: the batch lifts the archive to write it.
    let world = World::new().await;
    open(&world, "One", "Text");
    let archived = |archived: bool| {
        world
            .source
            .update_repository("acme", "widgets", |widgets| widgets.archived = archived);
    };
    archived(true);
    world.run_once().await;
    let replica = || world.destination.get("replicas", "widgets").unwrap();
    assert!(replica().archived);
    world.destination.set_commands(true);
    world.source.comment("acme", "widgets", 1, "ada", "/close");
    let report = next(&world).await;
    assert_eq!(report.halted, 1, "{report:?}");
    assert!(replica().archived);
    let copy = world.destination.comments("replicas", "widgets", 1);
    let body = copy.last().unwrap().body.as_deref().unwrap();
    assert!(body.ends_with("`/close`"), "{body}");
}
