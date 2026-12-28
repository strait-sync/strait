// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The destination `read` (FJ-35, FJ-36): a copy as Forgejo stores it, for read before
//! write, and a copy's `404` told apart from lost access by the replica (part of FJ-A8).

use strait_sdk::model::{IssueState, ObjectKind};
use strait_sdk::protocol::{CopyKey, ReadCopy, ReplicaComment, ReplicaIssue};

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

fn read_issue() -> ReadCopy {
    ReadCopy {
        kind: ObjectKind::Issue,
        replica: replica(),
        copy: Some(CopyKey {
            key: "301".into(),
            number: Some(4),
        }),
        parent: None,
    }
}

fn read_comment() -> ReadCopy {
    ReadCopy {
        kind: ObjectKind::Comment,
        replica: replica(),
        copy: Some(CopyKey {
            key: "1300".into(),
            number: None,
        }),
        parent: None,
    }
}

fn issue_json(id: i64) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "number": 4,
        "title": "Widgets break",
        "body": "edited on the replica",
        "state": "closed",
        "is_locked": true,
        "created_at": "2026-12-13T10:00:00Z",
    })
}

fn path(replay: &Replay, index: usize) -> (String, String) {
    let request = replay.request(index);
    (
        request.method().to_string(),
        request.uri().path().to_string(),
    )
}

#[tokio::test]
async fn an_issue_copy_is_read_as_stored_by_its_number() {
    let replay = Replay::new([respond(StatusCode::OK, issue_json(301))]);
    let read = forgejo(&replay).read_copy(read_issue()).await;
    assert_eq!(
        read,
        Ok(ReplicaObject::Issue(ReplicaIssue {
            labels: Vec::new(),
            milestone: None,
            title: "Widgets break".into(),
            body: "edited on the replica".into(),
            state: IssueState::Closed,
            locked: true,
            lock_reason: None,
            number: None,
            created_at: None,
        }))
    );
    assert_eq!(
        path(&replay, 0),
        (
            "GET".into(),
            "/api/v1/repos/replicas/widgets/issues/4".into()
        )
    );
}

#[tokio::test]
async fn a_comment_copy_is_read_as_stored_by_its_id() {
    let replay = Replay::new([respond(
        StatusCode::OK,
        serde_json::json!({ "id": 1300, "body": "edited" }),
    )]);
    let read = forgejo(&replay).read_copy(read_comment()).await;
    assert_eq!(
        read,
        Ok(ReplicaObject::Comment(ReplicaComment {
            body: "edited".into(),
            created_at: None,
        }))
    );
    assert_eq!(
        path(&replay, 0),
        (
            "GET".into(),
            "/api/v1/repos/replicas/widgets/issues/comments/1300".into()
        )
    );
}

#[tokio::test]
async fn a_404_with_the_replica_readable_is_not_found() {
    for read in [read_issue(), read_comment()] {
        let replay = Replay::new([
            not_found(),
            respond(StatusCode::OK, repository_json(17, "replicas", "widgets")),
        ]);
        assert_eq!(
            forgejo(&replay).read_copy(read).await,
            Err(Outcome::NotFound)
        );
        assert_eq!(
            path(&replay, 1),
            ("GET".into(), "/api/v1/repositories/17".into())
        );
    }
}

#[tokio::test]
async fn a_404_with_the_replica_unreadable_is_no_access() {
    for read in [read_issue(), read_comment()] {
        let replay = Replay::new([not_found(), not_found()]);
        assert_eq!(
            forgejo(&replay).read_copy(read).await,
            Err(Outcome::NoAccess)
        );
    }
}

/// A replica renamed on Forgejo: the `404` came from the repository that took its path, or from
/// none, and says nothing of the copy (ENG-32).
#[tokio::test]
async fn a_404_at_a_path_the_replica_left_is_no_access() {
    for read in [read_issue(), read_comment()] {
        let replay = Replay::new([
            not_found(),
            respond(StatusCode::OK, repository_json(17, "replicas", "gears")),
        ]);
        assert_eq!(
            forgejo(&replay).read_copy(read).await,
            Err(Outcome::NoAccess)
        );
    }
}

#[tokio::test]
async fn another_issue_at_the_copys_number_is_not_the_copy() {
    let replay = Replay::new([
        respond(StatusCode::OK, issue_json(999)),
        respond(StatusCode::OK, repository_json(17, "replicas", "widgets")),
    ]);
    assert_eq!(
        forgejo(&replay).read_copy(read_issue()).await,
        Err(Outcome::NotFound)
    );
}

#[tokio::test]
async fn a_read_with_no_copy_is_the_replica_with_its_visibility_and_a_404_not_found() {
    let read = ReadCopy {
        kind: ObjectKind::Repository,
        replica: replica(),
        copy: None,
        parent: None,
    };
    let replay = Replay::new([respond(
        StatusCode::OK,
        repository_json(17, "replicas", "widgets"),
    )]);
    assert_eq!(
        forgejo(&replay).read_copy(read.clone()).await,
        Ok(ReplicaObject::Repository(ReplicaRepository {
            path: Some(replica().path),
            namespace: None,
            name: "widgets".into(),
            visibility: Visibility::Private,
            archived: Some(false),
            object_format: Some(ObjectFormat::Sha1),
            default_branch: None,
            features_off: None,
            description: None,
            topics: Vec::new(),
        }))
    );

    // Public, archived, with a default branch.
    let mut json = repository_json(17, "replicas", "widgets");
    json["private"] = false.into();
    json["archived"] = true.into();
    json["default_branch"] = "main".into();
    let replay = Replay::new([respond(StatusCode::OK, json)]);
    assert_eq!(
        forgejo(&replay).read_copy(read.clone()).await,
        Ok(ReplicaObject::Repository(ReplicaRepository {
            path: Some(replica().path),
            namespace: None,
            name: "widgets".into(),
            visibility: Visibility::Public,
            archived: Some(true),
            object_format: Some(ObjectFormat::Sha1),
            default_branch: Some("main".into()),
            features_off: None,
            description: None,
            topics: Vec::new(),
        }))
    );

    // Found by its id, whatever has the path it was recorded at: it says where it is (FJ-17).
    let replay = Replay::new([respond(
        StatusCode::OK,
        repository_json(17, "replicas", "gears"),
    )]);
    let found = forgejo(&replay).read_copy(read.clone()).await;
    let Ok(ReplicaObject::Repository(found)) = found else {
        panic!("{found:?}");
    };
    assert_eq!(found.path.unwrap().name, "gears");
    assert_eq!(
        path(&replay, 0),
        ("GET".into(), "/api/v1/repositories/17".into())
    );

    // A visibility Forgejo didn't say is never read as public or as private.
    let mut json = repository_json(17, "replicas", "widgets");
    json.as_object_mut().unwrap().remove("private");
    let replay = Replay::new([respond(StatusCode::OK, json)]);
    assert!(matches!(
        forgejo(&replay).read_copy(read.clone()).await,
        Err(Outcome::UnreadableResponse { .. })
    ));

    // Forgejo answers `404` for a deleted replica and for one the token lost alike: the
    // engine tells them apart by the account's role (ENG-32).
    let replay = Replay::new([not_found()]);
    assert_eq!(
        forgejo(&replay).read_copy(read).await,
        Err(Outcome::NotFound)
    );
}

#[tokio::test]
async fn another_failure_of_the_check_is_its_own_outcome() {
    let replay = Replay::new([not_found()]);
    // The check meets the end of the script: the engine's `unavailable`.
    assert_eq!(
        forgejo(&replay).read_copy(read_issue()).await,
        Err(Outcome::Unavailable)
    );
}
