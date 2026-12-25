// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Label writes (FJ-32, FJ-35): created and edited by their copy's id, never `exclusive`,
//! their result always from a re-read.

use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{CopyKey, ReadCopy, ReplicaLabel};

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

fn label(name: &str) -> ReplicaLabel {
    ReplicaLabel {
        name: name.into(),
        color: "#c5def5".into(),
        description: "The user interface".into(),
    }
}

fn mask() -> Vec<String> {
    ["name", "color", "description"].map(String::from).to_vec()
}

/// A label as Forgejo 17.0 answers it: its colour without `#`.
fn label_json(id: i64, name: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "name": name,
        "exclusive": false,
        "is_archived": false,
        "color": "c5def5",
        "description": "The user interface",
        "url": format!("https://forgejo.example/api/v1/repos/replicas/widgets/labels/{id}"),
    })
}

fn create(label: ReplicaLabel) -> WriteItem {
    WriteItem {
        action: Action::Create,
        replica: Some(replica()),
        copy: None,
        parent: None,
        object: ReplicaObject::Label(label),
        mask: mask(),
    }
}

/// FJ-A7 (part): a label named `area/ui` is written as it is, and never `exclusive`, so it
/// scopes no other label; the result is the re-read, its colour read back with its `#`.
#[tokio::test]
async fn a_scoped_looking_label_is_written_as_is_and_never_exclusive() {
    let replay = Replay::new([
        respond(StatusCode::CREATED, label_json(11, "not what was stored")),
        respond(StatusCode::OK, label_json(11, "area/ui")),
    ]);
    let written = forgejo(&replay)
        .write(vec![create(label("area/ui"))])
        .await
        .remove(0)
        .unwrap();

    let request = replay.request(0);
    assert_eq!(request.method(), "POST");
    assert_eq!(
        request.uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets/labels"
    );
    let body: serde_json::Value = serde_json::from_slice(request.body()).unwrap();
    assert_eq!(body["name"], "area/ui");
    assert_eq!(body["color"], "#c5def5");
    assert_eq!(body["description"], "The user interface");
    assert!(body["exclusive"].is_null(), "{body}");
    assert!(body["is_archived"].is_null(), "{body}");

    let reread = replay.request(1);
    assert_eq!(reread.method(), "GET");
    assert_eq!(
        reread.uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets/labels/11"
    );
    assert_eq!(
        written.copy,
        Some(CopyKey {
            key: "11".into(),
            number: None
        })
    );
    assert!(written.degraded.is_empty(), "{:?}", written.degraded);
    assert_eq!(
        written.fingerprint.as_deref(),
        Some(
            FieldMask::new(&mask())
                .fingerprint(&label("area/ui"))
                .as_str()
        )
    );
}

#[tokio::test]
async fn a_label_is_edited_by_its_copys_id_the_mask_only() {
    let replay = Replay::new([
        respond(StatusCode::OK, label_json(11, "area/ui")),
        respond(StatusCode::OK, label_json(11, "area/ui")),
    ]);
    let names_only = vec!["name".to_string()];
    let written = forgejo(&replay)
        .write(vec![WriteItem {
            action: Action::Update,
            replica: Some(replica()),
            copy: Some(CopyKey {
                key: "11".into(),
                number: None,
            }),
            parent: None,
            object: ReplicaObject::Label(label("area/ui")),
            mask: names_only,
        }])
        .await
        .remove(0)
        .unwrap();
    let request = replay.request(0);
    assert_eq!(request.method(), "PATCH");
    assert_eq!(
        request.uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets/labels/11"
    );
    let body: serde_json::Value = serde_json::from_slice(request.body()).unwrap();
    assert_eq!(body["name"], "area/ui");
    assert!(
        body["color"].is_null() && body["exclusive"].is_null(),
        "{body}"
    );
    assert_eq!(written.copy.unwrap().key, "11");
}

#[tokio::test]
async fn a_label_copy_is_read_by_its_id() {
    let replay = Replay::new([respond(StatusCode::OK, label_json(11, "area/ui"))]);
    let read = forgejo(&replay)
        .read_copy(ReadCopy {
            kind: ObjectKind::Label,
            replica: replica(),
            copy: Some(CopyKey {
                key: "11".into(),
                number: None,
            }),
            parent: None,
        })
        .await;
    assert_eq!(read, Ok(ReplicaObject::Label(label("area/ui"))));
    assert_eq!(
        replay.request(0).uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets/labels/11"
    );
}

/// ENG-74: a label nothing native carries is deleted by its copy's id, and one gone already is
/// `not_found`.
#[tokio::test]
async fn a_label_is_deleted_by_its_id() {
    let delete = || WriteItem {
        action: Action::Delete,
        copy: Some(CopyKey {
            key: "11".into(),
            number: None,
        }),
        mask: Vec::new(),
        ..create(label("area/ui"))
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
        "https://forgejo.example/api/v1/repos/replicas/widgets/labels/11"
    );
    let again = forgejo(&replay).write(vec![delete()]).await.remove(0);
    assert_eq!(again, Err(Outcome::NotFound));
}

/// ENG-74: a label kept for the native issues that carry it has its description alone written.
#[tokio::test]
async fn a_label_s_description_is_written_alone() {
    let replay = Replay::new([
        respond(StatusCode::OK, label_json(11, "area/ui")),
        respond(StatusCode::OK, label_json(11, "area/ui")),
    ]);
    let kept = WriteItem {
        action: Action::Update,
        copy: Some(CopyKey {
            key: "11".into(),
            number: None,
        }),
        mask: vec!["description".into()],
        ..create(ReplicaLabel {
            description: "This label was deleted at the source.".into(),
            ..label("")
        })
    };
    forgejo(&replay).write(vec![kept]).await.remove(0).unwrap();
    let mut body: serde_json::Value = serde_json::from_slice(replay.request(0).body()).unwrap();
    // Forgejo takes a field sent as null for one not sent.
    body.as_object_mut()
        .unwrap()
        .retain(|_, sent| !sent.is_null());
    assert_eq!(
        body,
        serde_json::json!({ "description": "This label was deleted at the source." })
    );
}
