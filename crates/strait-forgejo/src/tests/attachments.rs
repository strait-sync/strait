// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! FJ-30, FJ-31, FJ-A6 (part): an attachment goes to the list of the issue or the comment that
//! embeds it, once, and is linked on the configured origin.

use strait_sdk::blob::BlobBody;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{Blob, BlobUpload, CopyKey, PendingUpload, ReplicaAttachment, Written};

use super::*;

const ISSUES: &str = "https://forgejo.example/api/v1/repos/replicas/widgets/issues";
const UUID: &str = "0b8e6a94-8c0f-4b3f-a0b3-0f6e2e0c9a11";

/// An upload into the issue 4, or into its comment 1300.
fn arguments(held_by: Option<ObjectKind>) -> BlobUpload {
    let parent = match held_by {
        Some(ObjectKind::Comment) => CopyKey {
            key: "1300".into(),
            number: None,
        },
        _ => CopyKey {
            key: "900".into(),
            number: Some(4),
        },
    };
    BlobUpload {
        replica: ReplicaKey {
            key: "17".into(),
            path: RepositoryPath {
                owner: "replicas".into(),
                name: "widgets".into(),
            },
        },
        parent: Some(parent),
        object: ReplicaObject::Attachment(ReplicaAttachment {
            name: "a shot.png".into(),
            held_by,
        }),
        mask: vec!["name".into()],
        blob: Blob {
            id: "5f0c9a".into(),
            size: 31,
        },
        resume: None,
    }
}

/// What Forgejo answers an upload with, behind a proxy its `ROOT_URL` doesn't know of.
fn stored() -> serde_json::Value {
    serde_json::json!({
        "id": 61,
        "name": "a shot.png",
        "size": 31,
        "download_count": 0,
        "created_at": "2026-12-13T10:00:00Z",
        "uuid": UUID,
        "browser_download_url": format!("http://localhost:3000/attachments/{UUID}"),
        "type": "attachment",
    })
}

async fn upload(replay: &Replay, arguments: BlobUpload) -> Result<Written, Outcome> {
    forgejo(replay).blob_upload(arguments).await
}

fn sent(replay: &Replay, index: usize) -> String {
    let request = replay.request(index);
    format!("{} {}", request.method(), request.uri())
}

#[tokio::test]
async fn an_attachment_goes_to_its_own_object_s_list_and_is_linked_on_the_configured_origin() {
    for (held_by, list) in [
        (ObjectKind::Issue, "4/assets"),
        (ObjectKind::Comment, "comments/1300/assets"),
    ] {
        let replay = Replay::new([respond(StatusCode::CREATED, stored())]);
        let written = upload(&replay, arguments(Some(held_by))).await.unwrap();
        assert_eq!(
            sent(&replay, 0),
            format!("POST {ISSUES}/{list}?name=a+shot.png")
        );
        let request = replay.request(0);
        assert_eq!(request.extensions().get::<Bucket>(), Some(&API));
        assert!(request.body().is_empty());
        let body = request.extensions().get::<BlobBody>().unwrap();
        assert_eq!((body.blob.id.as_str(), body.blob.size), ("5f0c9a", 31));
        let before = std::str::from_utf8(&body.before).unwrap();
        assert!(
            before.contains(r#"name="attachment"; filename="a shot.png""#),
            "{before}"
        );
        assert_eq!(written.copy.unwrap().key, "61");
        let url = format!("https://forgejo.example/attachments/{UUID}");
        assert_eq!(written.url, Some(url));
        assert!(written.degraded.is_empty(), "{:?}", written.degraded);
    }
}

/// FJ-10, FJ-30: what the instance refuses of a file says which of it, for the engine to keep
/// the source link.
#[tokio::test]
async fn a_refused_attachment_says_whether_its_size_or_its_type() {
    for (status, field) in [
        (StatusCode::BAD_REQUEST, "content_type"),
        (StatusCode::UNPROCESSABLE_ENTITY, "content_type"),
        (StatusCode::PAYLOAD_TOO_LARGE, "size"),
    ] {
        let replay = Replay::new([respond(status, serde_json::json!({}))]);
        let field = Some(field.into());
        assert_eq!(
            upload(&replay, arguments(Some(ObjectKind::Issue))).await,
            Err(Outcome::Validation { field }),
            "{status}"
        );
    }
}

/// FJ-10: an instance with attachments off answers `404`, as it does for a comment that is
/// gone: the comment tells which.
#[tokio::test]
async fn an_instance_that_takes_no_attachment_refuses_the_file_and_not_its_comment() {
    let not_found = || respond(StatusCode::NOT_FOUND, serde_json::json!({}));
    let comment = || arguments(Some(ObjectKind::Comment));
    let replay = Replay::new([
        not_found(),
        respond(StatusCode::OK, serde_json::json!({ "id": 1300 })),
    ]);
    assert_eq!(
        upload(&replay, comment()).await,
        Err(Outcome::Validation { field: None })
    );
    assert_eq!(sent(&replay, 1), format!("GET {ISSUES}/comments/1300"));
    let replay = Replay::new([not_found(), not_found()]);
    assert_eq!(upload(&replay, comment()).await, Err(Outcome::NotFound));
}

#[tokio::test]
async fn an_attachment_no_object_holds_is_never_sent() {
    let replay = Replay::new([]);
    let nameless = BlobUpload {
        parent: None,
        ..arguments(Some(ObjectKind::Issue))
    };
    for arguments in [arguments(None), nameless] {
        let refused = upload(&replay, arguments).await;
        assert!(
            matches!(refused, Err(Outcome::ProtocolError { .. })),
            "{refused:?}"
        );
    }
}

/// An upload sent again, its first answer never read: sent in the middle of a second.
fn again(held_by: ObjectKind, taken: &[&str]) -> BlobUpload {
    let taken = taken.iter().map(|key| CopyKey {
        key: key.to_string(),
        number: None,
    });
    BlobUpload {
        resume: Some(PendingUpload {
            since: "2026-12-13T10:00:00.4Z".parse().unwrap(),
            // Forgejo says no upload's.
            accounts: Vec::new(),
            taken: taken.collect(),
        }),
        ..arguments(Some(held_by))
    }
}

/// FJ-31, FJ-A6 (part): one that landed is in the list, by its name and its size, no older than
/// its first sending. It answers what a fresh upload does.
#[tokio::test]
async fn an_upload_that_landed_completes_from_its_list() {
    let other = |id: i64, field: &str, value: serde_json::Value| {
        let mut other = stored();
        other["id"] = id.into();
        other[field] = value;
        other
    };
    for (held_by, list) in [
        (ObjectKind::Issue, "4/assets"),
        (ObjectKind::Comment, "comments/1300/assets"),
    ] {
        let fresh = Replay::new([respond(StatusCode::CREATED, stored())]);
        let fresh = upload(&fresh, arguments(Some(held_by))).await;
        let held = serde_json::json!([
            other(55, "name", "another shot.png".into()),
            other(56, "size", 30.into()),
            other(57, "created_at", "2026-12-13T09:59:59Z".into()),
            other(58, "type", "external".into()),
            // Of another file of the same name and size, which the engine holds.
            other(59, "download_count", 2.into()),
            stored(),
        ]);
        let replay = Replay::new([respond(StatusCode::OK, held)]);
        let landed = upload(&replay, again(held_by, &["59"])).await;
        assert!(landed.is_ok());
        assert_eq!(landed, fresh);
        assert_eq!(sent(&replay, 0), format!("GET {ISSUES}/{list}"));
        assert_eq!(replay.requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn an_upload_that_never_landed_is_sent_again() {
    let held = serde_json::json!([stored()]);
    let replay = Replay::new([
        respond(StatusCode::OK, held),
        respond(StatusCode::CREATED, stored()),
    ]);
    let written = upload(&replay, again(ObjectKind::Issue, &["61"])).await;
    assert!(written.is_ok());
    assert_eq!(
        sent(&replay, 1),
        format!("POST {ISSUES}/4/assets?name=a+shot.png")
    );
}

/// A list that can't be read tells nothing of what landed: the file isn't sent twice for it.
#[tokio::test]
async fn an_unread_list_sends_no_file() {
    let answer = |status| respond(status, serde_json::json!({}));
    let again = || again(ObjectKind::Comment, &[]);
    let replay = Replay::new([answer(StatusCode::SERVICE_UNAVAILABLE)]);
    assert!(upload(&replay, again()).await.is_err());
    assert_eq!(replay.requests.lock().unwrap().len(), 1);
    assert!(sent(&replay, 0).starts_with("GET "));
    // The instance takes no attachment any more, or the comment is gone.
    let replay = Replay::new([
        answer(StatusCode::NOT_FOUND),
        respond(StatusCode::OK, serde_json::json!({ "id": 1300 })),
    ]);
    assert_eq!(
        upload(&replay, again()).await,
        Err(Outcome::Validation { field: None })
    );
    let replay = Replay::new([answer(StatusCode::NOT_FOUND), answer(StatusCode::NOT_FOUND)]);
    assert_eq!(upload(&replay, again()).await, Err(Outcome::NotFound));
}

/// FJ-30: an attachment is deleted from the list of the issue or the comment that holds it, by
/// its own id, never by its name.
#[tokio::test]
async fn an_attachment_is_deleted_from_its_own_object_s_list() {
    for (held_by, path) in [
        (ObjectKind::Issue, "4/assets/61"),
        (ObjectKind::Comment, "comments/1300/assets/61"),
    ] {
        let BlobUpload {
            replica, parent, ..
        } = arguments(Some(held_by));
        let delete = || WriteItem {
            action: Action::Delete,
            replica: Some(replica.clone()),
            copy: Some(CopyKey {
                key: "61".into(),
                number: None,
            }),
            parent: parent.clone(),
            object: ReplicaObject::Attachment(ReplicaAttachment {
                name: String::new(),
                held_by: Some(held_by),
            }),
            mask: Vec::new(),
        };
        let replay = Replay::new([
            respond(StatusCode::NO_CONTENT, serde_json::Value::Null),
            respond(StatusCode::NOT_FOUND, serde_json::json!({})),
        ]);
        let written = forgejo(&replay).write(vec![delete()]).await.remove(0);
        assert_eq!(written.unwrap().copy, None);
        assert_eq!(sent(&replay, 0), format!("DELETE {ISSUES}/{path}"));
        let again = forgejo(&replay).write(vec![delete()]).await.remove(0);
        assert_eq!(again, Err(Outcome::NotFound));
    }
}
