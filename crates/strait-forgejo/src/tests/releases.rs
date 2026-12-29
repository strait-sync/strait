// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Release and asset writes (FJ-26 to FJ-29, FJ-31, FJ-35): published and never a draft, by id,
//! each re-read, an asset's bytes the engine's behind a handle.

use strait_sdk::blob::BlobBody;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{
    Blob, BlobUpload, CopyKey, PendingUpload, ReadCopy, ReplicaAsset, ReplicaRelease, Written,
};

use super::*;

const RELEASES: &str = "https://forgejo.example/api/v1/repos/replicas/widgets/releases";

fn replica() -> ReplicaKey {
    ReplicaKey {
        key: "17".into(),
        path: RepositoryPath {
            owner: "replicas".into(),
            name: "widgets".into(),
        },
    }
}

fn copy(key: &str) -> CopyKey {
    CopyKey {
        key: key.into(),
        number: None,
    }
}

fn release() -> ReplicaRelease {
    ReplicaRelease {
        tag: "v1.0/rc".into(),
        name: "Widgets 1.0".into(),
        body: "The first widgets.".into(),
        prerelease: true,
        published_at: None,
        latest: None,
    }
}

fn asset() -> ReplicaAsset {
    ReplicaAsset {
        name: "widgets \"é\".tar.gz".into(),
        label: None,
        url: None,
    }
}

fn mask(fields: &[&str]) -> Vec<String> {
    fields.iter().map(|field| field.to_string()).collect()
}

/// A release as Forgejo 17.0 answers it.
fn release_json(id: i64) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "tag_name": "v1.0/rc",
        "target_commitish": "main",
        "name": "Widgets 1.0",
        "body": "The first widgets.",
        "url": format!("{RELEASES}/{id}"),
        "html_url": "https://forgejo.example/replicas/widgets/releases/tag/v1.0/rc",
        "draft": false,
        "prerelease": true,
        "created_at": "2026-12-13T10:00:00+01:00",
        "published_at": "2026-12-13T10:00:00+01:00",
        "assets": [],
    })
}

fn asset_json(id: i64) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "name": asset().name,
        "size": 31,
        "download_count": 0,
        "created_at": "2026-12-13T10:00:00Z",
        "uuid": "0b8e6a94-8c0f-4b3f-a0b3-0f6e2e0c9a11",
        "browser_download_url": "https://forgejo.example/replicas/widgets/releases/download/v1.0/rc/widgets.tar.gz",
        "type": "attachment",
    })
}

fn item(action: Action, object: ReplicaObject, fields: &[&str]) -> WriteItem {
    WriteItem {
        action,
        replica: Some(replica()),
        copy: None,
        parent: None,
        object,
        mask: mask(fields),
    }
}

async fn write(replay: &Replay, item: WriteItem) -> Result<Written, Outcome> {
    forgejo(replay).write(vec![item]).await.remove(0)
}

async fn upload(replay: &Replay) -> Result<Written, Outcome> {
    resumed(replay, None).await
}

async fn resumed(replay: &Replay, resume: Option<PendingUpload>) -> Result<Written, Outcome> {
    forgejo(replay)
        .blob_upload(BlobUpload {
            replica: replica(),
            parent: Some(copy("51")),
            object: ReplicaObject::Asset(asset()),
            mask: mask(&["name"]),
            blob: Blob {
                id: "5f0c9a".into(),
                size: 31,
            },
            resume,
        })
        .await
}

fn sent(replay: &Replay, index: usize) -> (String, serde_json::Value) {
    let request = replay.request(index);
    let body = serde_json::from_slice(request.body()).unwrap_or_default();
    (format!("{} {}", request.method(), request.uri()), body)
}

/// FJ-26, FJ-27: created published, with its prerelease flag, then re-read.
#[tokio::test]
async fn a_release_is_created_published_then_re_read() {
    let replay = Replay::new([
        respond(StatusCode::CREATED, release_json(51)),
        respond(StatusCode::OK, release_json(51)),
    ]);
    let fields = ["name", "body", "prerelease"];
    let object = ReplicaObject::Release(release());
    let written = write(&replay, item(Action::Create, object, &fields))
        .await
        .unwrap();
    let (create, body) = sent(&replay, 0);
    assert_eq!(create, format!("POST {RELEASES}"));
    assert_eq!(body["tag_name"], "v1.0/rc");
    assert_eq!(body["draft"], false);
    assert_eq!(body["prerelease"], true);
    assert_eq!(body["name"], "Widgets 1.0");
    assert_eq!(body["body"], "The first widgets.");
    assert!(body["target_commitish"].is_null(), "{body}");
    assert_eq!(sent(&replay, 1).0, format!("GET {RELEASES}/51"));
    assert_eq!(written.copy, Some(copy("51")));
    assert!(written.degraded.is_empty(), "{:?}", written.degraded);
    let expected = FieldMask::new(&mask(&fields)).fingerprint(&release());
    assert_eq!(written.fingerprint, Some(expected));
}

/// An edit sends the fields in the mask, never the tag, and publishes the release again if
/// someone made it a draft there.
#[tokio::test]
async fn an_edit_sends_the_mask_alone_and_never_a_draft() {
    let replay = Replay::new([
        respond(StatusCode::OK, release_json(51)),
        respond(StatusCode::OK, release_json(51)),
    ]);
    let mut update = item(Action::Update, ReplicaObject::Release(release()), &["body"]);
    update.copy = Some(copy("51"));
    write(&replay, update).await.unwrap();
    let (edit, body) = sent(&replay, 0);
    assert_eq!(edit, format!("PATCH {RELEASES}/51"));
    assert_eq!(body["body"], "The first widgets.");
    assert_eq!(body["draft"], false);
    for left in ["name", "prerelease", "tag_name", "target_commitish"] {
        assert!(body[left].is_null(), "{left} in {body}");
    }
}

/// FJ-26: Forgejo records a pushed tag as a release a moment after the push, and on PostgreSQL
/// fails on a create that crosses it. The create is sent once more; whatever the second is
/// refused for, the first may have made the release.
#[tokio::test]
async fn a_create_that_fails_alone_is_sent_once_more() {
    let failed = || respond(StatusCode::INTERNAL_SERVER_ERROR, serde_json::json!({}));
    let account = || respond(StatusCode::OK, serde_json::json!({}));
    let conflict = respond(StatusCode::CONFLICT, serde_json::json!({}));
    let down = respond(StatusCode::BAD_GATEWAY, serde_json::json!({}));
    let limited = respond(StatusCode::TOO_MANY_REQUESTS, serde_json::json!({}));
    let waits = Outcome::RateLimited { retry_after: None };
    for (again, expected) in [
        (vec![failed(), account()], Outcome::FailedAlone),
        (vec![conflict], Outcome::FailedAlone),
        // The forge's own, and passing: the next cycle tries again, not the next day.
        (vec![down], Outcome::Unavailable),
        (vec![limited], waits),
    ] {
        let replay = Replay::new([failed(), account()].into_iter().chain(again));
        let object = ReplicaObject::Release(release());
        let written = write(&replay, item(Action::Create, object, &["name"])).await;
        assert_eq!(written, Err(expected));
    }

    let replay = Replay::new([
        failed(),
        account(),
        respond(StatusCode::CREATED, release_json(51)),
        respond(StatusCode::OK, release_json(51)),
    ]);
    let object = ReplicaObject::Release(release());
    let written = write(&replay, item(Action::Create, object, &["name"])).await;
    assert_eq!(written.unwrap().copy, Some(copy("51")));
    assert_eq!(sent(&replay, 0), sent(&replay, 2));
}

/// A release already on the tag is the tag's refusal, and no taken path of a repository.
#[tokio::test]
async fn a_tag_that_has_a_release_is_validation() {
    let replay = Replay::new([respond(StatusCode::CONFLICT, serde_json::json!({}))]);
    let object = ReplicaObject::Release(release());
    let refused = write(&replay, item(Action::Create, object, &["name"])).await;
    let field = Some("tag".into());
    assert_eq!(refused, Err(Outcome::Validation { field }));
}

/// A failed re-read after the create still names the copy, never created again (ENG-83).
#[tokio::test]
async fn a_create_whose_re_read_fails_still_names_its_copy() {
    let replay = Replay::new([respond(StatusCode::CREATED, release_json(51))]);
    let object = ReplicaObject::Release(release());
    let written = write(&replay, item(Action::Create, object, &["name"]))
        .await
        .unwrap();
    assert_eq!(written.copy, Some(copy("51")));
    assert!(written.unfinished.is_some());

    let replay = Replay::new([respond(StatusCode::CREATED, asset_json(61))]);
    let written = upload(&replay).await.unwrap();
    assert_eq!(written.copy, Some(copy("61")));
    assert!(written.unfinished.is_some());
}

/// FJ-26: a delete names the release, whose tag another route deletes.
#[tokio::test]
async fn a_delete_leaves_the_tag() {
    let empty = || respond(StatusCode::NO_CONTENT, serde_json::Value::Null);
    let replay = Replay::new([empty(), empty()]);
    let mut delete = item(Action::Delete, ReplicaObject::Release(release()), &[]);
    delete.copy = Some(copy("51"));
    write(&replay, delete).await.unwrap();
    assert_eq!(sent(&replay, 0).0, format!("DELETE {RELEASES}/51"));

    let mut delete = item(Action::Delete, ReplicaObject::Asset(asset()), &[]);
    delete.copy = Some(copy("61"));
    delete.parent = Some(copy("51"));
    write(&replay, delete.clone()).await.unwrap();
    assert_eq!(
        sent(&replay, 1).0,
        format!("DELETE {RELEASES}/51/assets/61")
    );

    // Gone with its release: nothing is left to ask for.
    delete.parent = None;
    write(&replay, delete).await.unwrap();
    assert_eq!(replay.requests.lock().unwrap().len(), 2);
}

/// FJ-27: a read says whether Forgejo shows the release as the latest; a repository of
/// prereleases alone has none.
#[tokio::test]
async fn a_read_says_whether_the_release_is_the_latest() {
    for (latest, expected) in [
        (respond(StatusCode::OK, release_json(51)), true),
        (respond(StatusCode::OK, release_json(52)), false),
        (respond(StatusCode::NOT_FOUND, serde_json::json!({})), false),
    ] {
        let replay = Replay::new([respond(StatusCode::OK, release_json(51)), latest]);
        let read = forgejo(&replay)
            .read_copy(ReadCopy {
                kind: ObjectKind::Release,
                replica: replica(),
                copy: Some(copy("51")),
                parent: None,
            })
            .await;
        assert_eq!(sent(&replay, 1).0, format!("GET {RELEASES}/latest"));
        assert_eq!(
            read,
            Ok(ReplicaObject::Release(ReplicaRelease {
                published_at: Some("2026-12-13T09:00:00Z".parse().unwrap()),
                latest: Some(expected),
                ..release()
            }))
        );
    }
}

/// FJ-29, PROTO-24: an asset is one file part around the engine's bytes, which the connector
/// never sees, under its file name.
#[tokio::test]
async fn an_asset_is_uploaded_under_its_file_name() {
    let replay = Replay::new([
        respond(StatusCode::CREATED, asset_json(61)),
        respond(StatusCode::OK, asset_json(61)),
    ]);
    let written = upload(&replay).await.unwrap();
    let request = replay.request(0);
    assert_eq!(
        format!("{} {}", request.method(), request.uri()),
        format!("POST {RELEASES}/51/assets?name=widgets+%22%C3%A9%22.tar.gz")
    );
    assert_eq!(request.extensions().get::<Bucket>(), Some(&API));
    let content_type = request.headers()["content-type"].to_str().unwrap();
    assert!(
        content_type.starts_with("multipart/form-data; boundary="),
        "{content_type}"
    );
    assert!(request.body().is_empty());
    let body = request.extensions().get::<BlobBody>().unwrap();
    assert_eq!((body.blob.id.as_str(), body.blob.size), ("5f0c9a", 31));
    let before = std::str::from_utf8(&body.before).unwrap();
    assert!(
        before.contains(r#"name="attachment"; filename="widgets %22é%22.tar.gz""#),
        "{before}"
    );
    assert_eq!(sent(&replay, 1).0, format!("GET {RELEASES}/51/assets/61"));
    assert_eq!(written.copy, Some(copy("61")));
    assert!(written.degraded.is_empty(), "{:?}", written.degraded);
}

/// FJ-A5 (part): what the instance refuses of a file says which of it, for the engine to
/// leave the asset out (ENG-39).
#[tokio::test]
async fn a_refused_file_says_whether_its_size_or_its_type() {
    for (status, field) in [
        (StatusCode::BAD_REQUEST, "content_type"),
        (StatusCode::PAYLOAD_TOO_LARGE, "size"),
    ] {
        let replay = Replay::new([respond(status, serde_json::json!({}))]);
        let field = Some(field.into());
        assert_eq!(
            upload(&replay).await,
            Err(Outcome::Validation { field }),
            "{status}"
        );
    }
}

/// FJ-10: an instance with attachments off answers `404` to an upload, as it does for a
/// release that is gone: the release tells which.
#[tokio::test]
async fn an_instance_that_takes_no_attachment_refuses_the_file_itself() {
    let not_found = || respond(StatusCode::NOT_FOUND, serde_json::json!({}));
    let replay = Replay::new([not_found(), respond(StatusCode::OK, release_json(51))]);
    assert_eq!(
        upload(&replay).await,
        Err(Outcome::Validation { field: None })
    );
    let replay = Replay::new([not_found(), not_found()]);
    assert_eq!(upload(&replay).await, Err(Outcome::NotFound));
}

#[tokio::test]
async fn an_asset_is_renamed_under_its_release() {
    let replay = Replay::new([
        respond(StatusCode::CREATED, asset_json(61)),
        respond(StatusCode::OK, asset_json(61)),
    ]);
    let mut update = item(Action::Update, ReplicaObject::Asset(asset()), &["name"]);
    update.copy = Some(copy("61"));
    update.parent = Some(copy("51"));
    let written = write(&replay, update).await.unwrap();
    let (edit, body) = sent(&replay, 0);
    assert_eq!(edit, format!("PATCH {RELEASES}/51/assets/61"));
    assert_eq!(body["name"], asset().name);
    assert!(written.degraded.is_empty(), "{:?}", written.degraded);

    let replay = Replay::new([respond(StatusCode::OK, asset_json(61))]);
    let read = forgejo(&replay)
        .read_copy(ReadCopy {
            kind: ObjectKind::Asset,
            replica: replica(),
            copy: Some(copy("61")),
            parent: Some(copy("51")),
        })
        .await;
    assert_eq!(read, Ok(ReplicaObject::Asset(asset())));
}

/// An upload sent again, its first answer never read.
fn pending(taken: &[&str]) -> Option<PendingUpload> {
    Some(PendingUpload {
        since: "2026-12-13T10:00:00Z".parse().unwrap(),
        // Forgejo says no upload's.
        accounts: Vec::new(),
        taken: taken.iter().map(|key| copy(key)).collect(),
    })
}

/// The method and the path of each request, under the releases'.
fn requested(replay: &Replay) -> Vec<String> {
    let count = replay.requests.lock().unwrap().len();
    (0..count)
        .map(|index| sent(replay, index).0.replace(RELEASES, ""))
        .collect()
}

/// FJ-31, FJ-A6 (part): the asset of its name on Strait's release is the upload if its size is
/// the file's, whatever its date, and answers what a fresh upload does.
#[tokio::test]
async fn an_asset_that_landed_completes_by_its_name_and_its_size() {
    let fresh = Replay::new([
        respond(StatusCode::CREATED, asset_json(61)),
        respond(StatusCode::OK, asset_json(61)),
    ]);
    let fresh = upload(&fresh).await;
    let mut landed = asset_json(61);
    landed["created_at"] = "2026-12-01T10:00:00Z".into();
    let mut another = asset_json(60);
    another["name"] = "widgets.zip".into();
    let replay = Replay::new([
        respond(StatusCode::OK, serde_json::json!([another, landed])),
        respond(StatusCode::OK, landed),
    ]);
    let written = resumed(&replay, pending(&[])).await;
    assert!(written.is_ok());
    assert_eq!(written, fresh);
    assert_eq!(requested(&replay), ["GET /51/assets", "GET /51/assets/61"]);
}

/// One of its name and another size is replaced, never one the engine holds as another file's.
#[tokio::test]
async fn an_asset_of_another_size_is_replaced() {
    let mut cut = asset_json(60);
    cut["size"] = 12.into();
    let mut held = asset_json(59);
    held["size"] = 12.into();
    let ok = |body| respond(StatusCode::OK, body);
    for deleted in [StatusCode::NO_CONTENT, StatusCode::NOT_FOUND] {
        let replay = Replay::new([
            ok(serde_json::json!([held, cut])),
            respond(deleted, serde_json::json!({})),
            respond(StatusCode::CREATED, asset_json(61)),
            ok(asset_json(61)),
        ]);
        let written = resumed(&replay, pending(&["59"])).await.unwrap();
        assert_eq!(written.copy, Some(copy("61")));
        assert_eq!(
            requested(&replay),
            [
                "GET /51/assets",
                "DELETE /51/assets/60",
                "POST /51/assets?name=widgets+%22%C3%A9%22.tar.gz",
                "GET /51/assets/61",
            ]
        );
    }

    // One that can't be deleted is no reason for a second of its name.
    let refused = respond(StatusCode::FORBIDDEN, serde_json::json!({}));
    let replay = Replay::new([ok(serde_json::json!([cut])), refused]);
    let written = resumed(&replay, pending(&[])).await;
    assert!(
        matches!(written, Err(Outcome::Refused { .. })),
        "{written:?}"
    );
    assert_eq!(requested(&replay).len(), 2);
}
