// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GL-A4 and GL-A7, the comments' half: how a note is created, updated, deleted and read
//! back, and what its answers mean.

use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{CopyKey, ReadCopy, ReplicaComment};

use super::*;

const CREATED: &str = "2024-03-01T10:00:00Z";
const NOTES: &str = "/projects/17/issues/5/notes";

fn comment() -> ReplicaComment {
    ReplicaComment {
        body: "Same here.".into(),
        created_at: Some(CREATED.parse().unwrap()),
    }
}

/// The note as GitLab answers it, `changes` made to its fields.
fn note(status: u16, changes: Value) -> Response<Bytes> {
    let mut note = json!({
        "id": 71,
        "body": "Same here.",
        "created_at": "2024-03-01T10:00:00.000Z",
        "system": false,
        "noteable_iid": 5,
        "commands_changes": {},
    });
    for (field, value) in changes.as_object().unwrap() {
        note[field] = value.clone();
    }
    respond(status, note)
}

fn copy() -> CopyKey {
    CopyKey {
        key: "71".into(),
        number: Some(5),
    }
}

fn item(action: Action, fields: &[&str]) -> WriteItem {
    WriteItem {
        action,
        replica: Some(widgets()),
        copy: (action != Action::Create).then(copy),
        parent: Some(CopyKey {
            key: "301".into(),
            number: Some(5),
        }),
        object: ReplicaObject::Comment(comment()),
        mask: fields.iter().map(|field| field.to_string()).collect(),
    }
}

fn form(replay: &Replay) -> Vec<(String, String)> {
    replay.form(0)
}

#[tokio::test]
async fn a_comment_is_a_note_with_its_date_under_its_issue() {
    let replay = Replay::new([note(201, json!({})), note(200, json!({}))]);
    let written = write_one(&replay, item(Action::Create, &["body", "created_at"]))
        .await
        .unwrap();
    assert_eq!(
        replay.sent(),
        [format!("POST {NOTES}"), format!("GET {NOTES}/71")]
    );
    let sent = form(&replay);
    assert_eq!(sent[0], ("body".to_string(), "Same here.".to_string()));
    assert_eq!(sent[1].0, "created_at");
    let sent_at: jiff::Timestamp = sent[1].1.parse().unwrap();
    assert_eq!(sent_at, CREATED.parse().unwrap());
    // Its number is its issue's: GitLab finds a note under it alone.
    assert_eq!(written.copy, Some(copy()));
    let body = ["body".to_string()];
    let fingerprint = FieldMask::new(&body).fingerprint(&comment());
    assert_eq!(written.fingerprint, Some(fingerprint));
    assert!(written.dropped.is_empty() && written.failed_escapes.is_empty());

    let replay = Replay::new([note(201, json!({})), note(200, json!({}))]);
    write_one(&replay, item(Action::Create, &["body"]))
        .await
        .unwrap();
    assert_eq!(form(&replay).len(), 1);
}

#[tokio::test]
async fn a_date_gitlab_dropped_is_named_on_the_read_back() {
    let today = json!({ "created_at": "2026-12-23T08:00:00.123Z" });
    let replay = Replay::new([note(201, today.clone()), note(200, today)]);
    let written = write_one(&replay, item(Action::Create, &["body", "created_at"]))
        .await
        .unwrap();
    assert_eq!(written.dropped, ["created_at"]);
    assert!(written.degraded.is_empty());
}

#[tokio::test]
async fn a_note_is_edited_by_its_id_and_read_back() {
    let replay = Replay::new([note(200, json!({})), note(200, json!({}))]);
    let written = write_one(&replay, item(Action::Update, &["body"]))
        .await
        .unwrap();
    assert_eq!(
        replay.sent(),
        [format!("PUT {NOTES}/71"), format!("GET {NOTES}/71")]
    );
    assert_eq!(written.copy, Some(copy()));
    assert!(written.fingerprint.is_some());
}

/// NEU-21: a command shows in `commands_changes`, or only in the line it leaves out.
#[tokio::test]
async fn a_command_gitlab_ran_is_a_failed_escape() {
    let ran = [
        json!({ "commands_changes": { "state_event": "close" } }),
        json!({ "body": "Same" }),
    ];
    for changes in &ran {
        for (action, status) in [(Action::Create, 201), (Action::Update, 200)] {
            let replay = Replay::new([note(status, changes.clone()), note(200, changes.clone())]);
            let written = write_one(&replay, item(action, &["body"])).await.unwrap();
            assert_eq!(written.failed_escapes, ["body"], "{changes}");
            assert!(written.degraded.is_empty());
        }
    }
    // Nothing later says so: an edit cut short after it is unfinished, not failed.
    let replay = Replay::new([note(200, ran[0].clone()), respond(401, json!({}))]);
    let written = write_one(&replay, item(Action::Update, &["body"]))
        .await
        .unwrap();
    assert_eq!(written.failed_escapes, ["body"]);
    assert_eq!(written.unfinished, Some(Outcome::NoAccess));
    assert_eq!((written.copy, written.fingerprint), (Some(copy()), None));
    let replay = Replay::new([note(200, json!({})), respond(401, json!({}))]);
    let outcome = write_one(&replay, item(Action::Update, &["body"])).await;
    assert_eq!(outcome, Err(Outcome::NoAccess));

    // A text of commands alone makes no note, and leaves none to name.
    let replay = Replay::new([respond(
        202,
        json!({ "commands_changes": { "state_event": "close" }, "summary": ["Closed."] }),
    )]);
    let written = write_one(&replay, item(Action::Create, &["body"]))
        .await
        .unwrap();
    assert_eq!(written.failed_escapes, ["body"]);
    assert_eq!((written.copy, written.fingerprint), (None, None));
    // An answer that names no note and no command is GitLab's to explain.
    let replay = Replay::new([respond(202, json!({ "summary": ["Closed."] }))]);
    let outcome = write_one(&replay, item(Action::Create, &["body"])).await;
    assert!(matches!(outcome, Err(Outcome::ProtocolError { .. })));
}

#[tokio::test]
async fn a_note_whose_read_back_fails_is_unfinished() {
    let replay = Replay::new([note(201, json!({})), respond(401, json!({}))]);
    let written = write_one(&replay, item(Action::Create, &["body"]))
        .await
        .unwrap();
    assert_eq!(written.copy, Some(copy()));
    assert_eq!(written.fingerprint, None);
    assert_eq!(written.unfinished, Some(Outcome::NoAccess));
    assert!(written.dropped.is_empty());

    // Its date is still known to be dropped.
    let today = json!({ "created_at": "2026-12-23T08:00:00.123Z" });
    let replay = Replay::new([note(201, today), respond(401, json!({}))]);
    let written = write_one(&replay, item(Action::Create, &["body", "created_at"]))
        .await
        .unwrap();
    assert_eq!(written.dropped, ["created_at"]);
}

#[tokio::test]
async fn a_note_is_deleted_as_its_author() {
    let replay = Replay::new([no_content()]);
    let written = write_one(&replay, item(Action::Delete, &[])).await.unwrap();
    assert_eq!(replay.sent(), [format!("DELETE {NOTES}/71")]);
    assert_eq!((written.key, written.copy), (widgets(), None));
}

/// GL-41: a note that is gone is told from a replica that is lost, on a write and a read.
#[tokio::test]
async fn a_404_is_not_found_only_while_the_replica_answers() {
    let read = ReadCopy {
        kind: ObjectKind::Comment,
        replica: widgets(),
        copy: Some(copy()),
        parent: None,
    };
    for (replica, expected) in [
        (project(json!({})), Outcome::NotFound),
        (not_found(), Outcome::NoAccess),
    ] {
        let replay = Replay::new([not_found(), replica.clone()]);
        let outcome = gitlab(&replay).read_copy(read.clone()).await;
        assert_eq!(outcome, Err(expected.clone()));
        assert_eq!(replay.sent()[1], "GET /projects/17");
        for action in [Action::Create, Action::Update, Action::Delete] {
            let replay = Replay::new([not_found(), replica.clone()]);
            let outcome = write_one(&replay, item(action, &["body"])).await;
            assert_eq!(outcome, Err(expected.clone()), "{action:?}");
        }
    }
    // So is one not found once it was created.
    let replay = Replay::new([note(201, json!({})), not_found(), not_found()]);
    let written = write_one(&replay, item(Action::Create, &["body"]))
        .await
        .unwrap();
    assert_eq!(written.unfinished, Some(Outcome::NoAccess));
    assert_eq!(written.copy, Some(copy()));

    let replay = Replay::new([note(200, json!({}))]);
    let stored = gitlab(&replay).read_copy(read).await.unwrap();
    assert_eq!(stored, ReplicaObject::Comment(comment()));
}

#[tokio::test]
async fn an_item_that_names_no_issue_or_no_text_sends_nothing() {
    let replay = Replay::default();
    let orphan = WriteItem {
        parent: None,
        ..item(Action::Create, &["body"])
    };
    let outcome = write_one(&replay, orphan).await;
    assert!(matches!(outcome, Err(Outcome::ProtocolError { .. })));
    let unnumbered = WriteItem {
        copy: Some(CopyKey {
            number: None,
            ..copy()
        }),
        ..item(Action::Update, &["body"])
    };
    let outcome = write_one(&replay, unnumbered).await;
    assert!(matches!(outcome, Err(Outcome::ProtocolError { .. })));
    let field = Some("body".to_string());
    let empty = write_one(&replay, item(Action::Create, &[])).await;
    assert_eq!(empty, Err(Outcome::Validation { field }));
    assert!(replay.sent().is_empty());
}
