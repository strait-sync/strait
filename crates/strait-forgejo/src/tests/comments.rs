// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Comment writes (FJ-24, FJ-35): created on their issue's copy by Strait's account, with no
//! date of their own, edited by their id, their result always from a re-read.

use strait_sdk::field_mask::FieldMask;
use strait_sdk::protocol::{CopyKey, ReplicaComment};

use super::*;

fn replica() -> ReplicaKey {
    ReplicaKey {
        key: "17".into(),
        path: RepositoryPath {
            owner: "replicas".into(),
            name: "widgets".into(),
        },
    }
}

const BODY: &str = "<!-- strait:attribution -->\nocto on GitHub · 2026-11-02\n<!-- /strait -->\n";

fn comment() -> ReplicaComment {
    ReplicaComment {
        body: BODY.into(),
        created_at: None,
    }
}

fn mask() -> Vec<String> {
    vec!["body".to_string()]
}

/// A comment as Forgejo returns it, trimmed to the fields that matter here.
fn comment_json(id: i64, body: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "body": body,
        "created_at": "2026-12-13T10:00:00Z",
        "updated_at": "2026-12-13T10:00:00Z",
        "user": { "id": 1, "login": "strait" },
    })
}

fn create() -> WriteItem {
    WriteItem {
        action: Action::Create,
        replica: Some(replica()),
        copy: None,
        parent: Some(CopyKey {
            key: "301".into(),
            number: Some(4),
        }),
        object: ReplicaObject::Comment(comment()),
        mask: mask(),
    }
}

#[tokio::test]
async fn a_comment_is_created_on_its_issues_copy_by_strait_then_re_read() {
    let replay = Replay::new([
        respond(
            StatusCode::CREATED,
            comment_json(1300, "not what was stored"),
        ),
        respond(StatusCode::OK, comment_json(1300, BODY)),
    ]);
    let written = forgejo(&replay)
        .write(vec![create()])
        .await
        .remove(0)
        .unwrap();

    let create = replay.request(0);
    assert_eq!(create.method(), "POST");
    assert_eq!(
        create.uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets/issues/4/comments"
    );
    let body: serde_json::Value = serde_json::from_slice(create.body()).unwrap();
    assert_eq!(body["body"], BODY);
    // By Strait's account, at Forgejo's time: the source's date is in the header (FJ-24).
    assert!(body["updated_at"].is_null(), "{body}");

    let reread = replay.request(1);
    assert_eq!(reread.method(), "GET");
    assert_eq!(
        reread.uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets/issues/comments/1300"
    );
    assert_eq!(
        written.copy,
        Some(CopyKey {
            key: "1300".into(),
            number: None,
        })
    );
    assert!(written.degraded.is_empty(), "{:?}", written.degraded);
    assert_eq!(
        written.fingerprint.as_deref(),
        Some(FieldMask::new(&mask()).fingerprint(&comment()).as_str())
    );
}

#[tokio::test]
async fn a_comment_create_whose_re_read_fails_is_unfinished_never_failed() {
    let replay = Replay::new([respond(StatusCode::CREATED, comment_json(1300, BODY))]);
    let written = forgejo(&replay)
        .write(vec![create()])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(written.copy.unwrap().key, "1300");
    assert_eq!(written.fingerprint, None);
    assert_eq!(written.unfinished, Some(Outcome::Unavailable));
}

#[tokio::test]
async fn a_comment_create_without_its_issues_copy_is_refused_before_any_call() {
    let mut item = create();
    item.parent = None;
    let replay = Replay::new([]);
    let outcome = forgejo(&replay)
        .write(vec![item])
        .await
        .remove(0)
        .unwrap_err();
    assert!(matches!(outcome, Outcome::ProtocolError { .. }));
    assert!(replay.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_comment_update_edits_its_body_by_id_then_re_reads() {
    let stored = format!("{BODY}\nmore");
    let replay = Replay::new([
        respond(StatusCode::OK, comment_json(1300, &stored)),
        respond(StatusCode::OK, comment_json(1300, &stored)),
    ]);
    let written = forgejo(&replay)
        .write(vec![WriteItem {
            action: Action::Update,
            replica: Some(replica()),
            copy: Some(CopyKey {
                key: "1300".into(),
                number: None,
            }),
            parent: None,
            object: ReplicaObject::Comment(ReplicaComment {
                body: stored.clone(),
                created_at: None,
            }),
            mask: mask(),
        }])
        .await
        .remove(0)
        .unwrap();
    let edit = replay.request(0);
    assert_eq!(edit.method(), "PATCH");
    assert_eq!(
        edit.uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets/issues/comments/1300"
    );
    let body: serde_json::Value = serde_json::from_slice(edit.body()).unwrap();
    assert_eq!(body["body"], stored.as_str());
    assert_eq!(replay.request(1).method(), "GET");
    assert!(written.fingerprint.is_some());
}

#[tokio::test]
async fn a_body_forgejo_stored_otherwise_than_sent_is_degraded() {
    let replay = Replay::new([
        respond(StatusCode::CREATED, comment_json(1300, BODY)),
        respond(StatusCode::OK, comment_json(1300, "trimmed")),
    ]);
    let written = forgejo(&replay)
        .write(vec![create()])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(written.degraded, ["body"]);
}

#[tokio::test]
async fn a_comment_create_without_its_body_in_the_mask_is_refused_before_any_call() {
    let mut item = create();
    item.mask = Vec::new();
    let replay = Replay::new([]);
    let outcome = forgejo(&replay)
        .write(vec![item])
        .await
        .remove(0)
        .unwrap_err();
    assert_eq!(
        outcome,
        Outcome::Validation {
            field: Some("body".into())
        }
    );
    assert!(replay.requests.lock().unwrap().is_empty());
}

/// ENG-71, ENG-69: the comments on a stub's issue go, each by its id, and one gone already is
/// `not_found`.
#[tokio::test]
async fn a_comment_is_deleted_by_its_id() {
    let delete = || WriteItem {
        action: Action::Delete,
        replica: Some(replica()),
        copy: Some(CopyKey {
            key: "1300".into(),
            number: None,
        }),
        parent: None,
        object: ReplicaObject::Comment(comment()),
        mask: Vec::new(),
    };
    let replay = Replay::new([
        respond(StatusCode::NO_CONTENT, serde_json::Value::Null),
        respond(StatusCode::NOT_FOUND, serde_json::json!({})),
    ]);
    let written = forgejo(&replay).write(vec![delete()]).await.remove(0);
    assert_eq!(written.unwrap().copy, None);
    let request = replay.request(0);
    assert_eq!(request.method(), "DELETE");
    assert_eq!(
        request.uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets/issues/comments/1300"
    );
    let again = forgejo(&replay).write(vec![delete()]).await.remove(0);
    assert_eq!(again, Err(Outcome::NotFound));
}
