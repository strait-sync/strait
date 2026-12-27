// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GL-32, GL-A5 (part): an attachment is one project upload, linked by the project's id and
//! never by its path.

use strait_sdk::blob::BlobBody;
use strait_sdk::protocol::{Blob, CopyKey, ReplicaAttachment};

use super::*;

const UPLOAD: &str = "POST /projects/17/uploads";

async fn upload(replay: &Replay) -> Result<Written, Outcome> {
    gitlab(replay)
        .blob_upload(BlobUpload {
            replica: widgets(),
            parent: None,
            object: ReplicaObject::Attachment(ReplicaAttachment {
                name: "shot.png".into(),
                held_by: None,
            }),
            mask: vec!["name".into()],
            blob: Blob {
                id: "5f0c9a".into(),
                size: 31,
            },
            resume: None,
        })
        .await
}

#[tokio::test]
async fn an_attachment_is_a_project_upload_linked_by_the_project_s_id() {
    let answer = json!({
        "id": 5,
        "alt": "shot",
        "url": "/uploads/0123/shot.png",
        "full_path": "/-/project/17/uploads/0123/shot.png",
        "markdown": "![shot](/uploads/0123/shot.png)",
    });
    let replay = Replay::new([respond(201, answer)]);
    let written = upload(&replay).await.unwrap();

    assert_eq!(replay.sent(), [UPLOAD]);
    let request = replay.request(0);
    assert!(request.body().is_empty());
    assert_eq!(request.extensions().get::<Bucket>(), Some(&UPLOADS));
    let body = request.extensions().get::<BlobBody>().unwrap();
    assert_eq!((body.blob.id.as_str(), body.blob.size), ("5f0c9a", 31));
    let url = "https://gitlab.example/-/project/17/uploads/0123/shot.png";
    assert_eq!(written.url.as_deref(), Some(url));
    let copy = CopyKey {
        key: "0123/shot.png".into(),
        number: Some(5),
    };
    assert_eq!(written.copy, Some(copy));
    assert!(written.degraded.is_empty(), "{:?}", written.degraded);
}

/// GL-A5: a URL by the project's path, which is all GitLab 17.0 answers, is never linked.
#[tokio::test]
async fn a_path_based_url_is_never_linked() {
    let answer = json!({
        "alt": "shot",
        "url": "/uploads/0123/shot.png",
        "full_path": "/acme/replicas/widgets/uploads/0123/shot.png",
    });
    let written = upload(&Replay::new([respond(201, answer)])).await;
    assert!(
        matches!(written, Err(Outcome::ProtocolError { .. })),
        "{written:?}"
    );
}

/// GL-10: a file over the limit its administrator set is refused for its size.
#[tokio::test]
async fn an_attachment_over_the_instance_s_limit_is_refused_for_its_size() {
    let written = upload(&Replay::new([respond(413, json!({}))])).await;
    let field = Some("size".into());
    assert_eq!(written, Err(Outcome::Validation { field }));
}

/// GL-33: deleting a body never deletes its uploads, so an attachment goes by its upload's id,
/// one gone already included. An older GitLab gave no id of it, and keeps the bytes.
#[tokio::test]
async fn an_attachment_is_deleted_by_its_upload_s_id() {
    let delete = |number: Option<u64>| WriteItem {
        action: Action::Delete,
        replica: Some(widgets()),
        copy: Some(CopyKey {
            key: "0123/shot.png".into(),
            number,
        }),
        parent: None,
        object: ReplicaObject::Attachment(ReplicaAttachment {
            name: String::new(),
            held_by: None,
        }),
        mask: Vec::new(),
    };
    let missing = respond(400, json!({ "message": "400 Bad request" }));
    for answer in [no_content(), missing] {
        let replay = Replay::new([answer]);
        let written = write_one(&replay, delete(Some(5))).await.unwrap();
        assert_eq!(replay.sent(), ["DELETE /projects/17/uploads/5"]);
        assert_eq!(written.copy, None);
    }
    let replay = Replay::default();
    write_one(&replay, delete(None)).await.unwrap();
    assert!(replay.sent().is_empty());
}
