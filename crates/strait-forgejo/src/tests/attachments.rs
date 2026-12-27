// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! FJ-30, FJ-A6 (part): an attachment goes to the list of the issue or the comment that embeds
//! it, and is linked on the configured origin.

use strait_sdk::blob::BlobBody;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{Blob, BlobUpload, CopyKey, ReplicaAttachment, Written};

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
