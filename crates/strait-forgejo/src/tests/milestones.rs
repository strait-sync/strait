// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Milestone writes (FJ-33, FJ-35): by id, a cleared due date written as Forgejo's "no
//! date" and read back as cleared, `closed_at` declared degraded by the probe.

use jiff::civil::Date;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{MilestoneState, ObjectKind};
use strait_sdk::protocol::{CopyKey, KindFields, ReadCopy, ReplicaMilestone};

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

fn milestone(state: MilestoneState, due: Option<Date>) -> ReplicaMilestone {
    ReplicaMilestone {
        title: "v1.0".into(),
        description: "The first release".into(),
        state,
        due,
    }
}

fn mask() -> Vec<String> {
    ["title", "description", "state", "due"]
        .map(String::from)
        .to_vec()
}

/// A milestone as Forgejo 17.0 answers it: no `due_on` for its "no date", the year 9999.
fn milestone_json(id: i64, state: &str, due_on: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "title": "v1.0",
        "description": "The first release",
        "state": state,
        "open_issues": 0,
        "closed_issues": 0,
        "created_at": "2026-12-13T10:00:00Z",
        "updated_at": "2026-12-13T10:00:00Z",
        "closed_at": (state == "closed").then_some("2026-12-13T10:00:00Z"),
        "due_on": due_on,
    })
}

fn copy() -> CopyKey {
    CopyKey {
        key: "21".into(),
        number: None,
    }
}

fn update(milestone: ReplicaMilestone) -> WriteItem {
    WriteItem {
        action: Action::Update,
        replica: Some(replica()),
        copy: Some(copy()),
        parent: None,
        object: ReplicaObject::Milestone(milestone),
        mask: mask(),
    }
}

#[tokio::test]
async fn a_milestone_is_created_with_its_due_date_then_re_read() {
    let due = Date::constant(2026, 12, 24);
    let replay = Replay::new([
        respond(StatusCode::CREATED, milestone_json(21, "open", None)),
        respond(
            StatusCode::OK,
            milestone_json(21, "open", Some("2026-12-24T23:59:59Z")),
        ),
    ]);
    let written = forgejo(&replay)
        .write(vec![WriteItem {
            action: Action::Create,
            replica: Some(replica()),
            copy: None,
            parent: None,
            object: ReplicaObject::Milestone(milestone(MilestoneState::Open, Some(due))),
            mask: mask(),
        }])
        .await
        .remove(0)
        .unwrap();
    let request = replay.request(0);
    assert_eq!(request.method(), "POST");
    assert_eq!(
        request.uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets/milestones"
    );
    let body: serde_json::Value = serde_json::from_slice(request.body()).unwrap();
    assert_eq!(body["title"], "v1.0");
    assert_eq!(body["state"], "open");
    assert_eq!(body["due_on"], "2026-12-24T23:59:59Z");
    assert_eq!(
        replay.request(1).uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets/milestones/21"
    );
    assert_eq!(written.copy, Some(copy()));
    assert!(written.degraded.is_empty(), "{:?}", written.degraded);
    assert_eq!(
        written.fingerprint.as_deref(),
        Some(
            FieldMask::new(&mask())
                .fingerprint(&milestone(MilestoneState::Open, Some(due)))
                .as_str()
        )
    );
}

/// FJ-A7 (part): clearing a milestone's due date writes 9999-12-31, since an edit without
/// one leaves the date stored, and Forgejo's answer without one reads back as cleared.
#[tokio::test]
async fn clearing_a_due_date_writes_9999_12_31_and_reads_back_as_cleared() {
    let replay = Replay::new([
        respond(StatusCode::OK, milestone_json(21, "open", None)),
        respond(StatusCode::OK, milestone_json(21, "open", None)),
    ]);
    let cleared = milestone(MilestoneState::Open, None);
    let written = forgejo(&replay)
        .write(vec![update(cleared.clone())])
        .await
        .remove(0)
        .unwrap();
    let request = replay.request(0);
    assert_eq!(request.method(), "PATCH");
    assert_eq!(
        request.uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets/milestones/21"
    );
    let body: serde_json::Value = serde_json::from_slice(request.body()).unwrap();
    assert_eq!(body["due_on"], "9999-12-31T23:59:59Z");
    assert!(written.degraded.is_empty(), "{:?}", written.degraded);
    assert_eq!(
        written.fingerprint.as_deref(),
        Some(FieldMask::new(&mask()).fingerprint(&cleared).as_str())
    );

    // Read before write: the same "no date" is no date.
    let replay = Replay::new([respond(
        StatusCode::OK,
        milestone_json(21, "open", Some("9999-12-31T23:59:59Z")),
    )]);
    let read = forgejo(&replay)
        .read_copy(ReadCopy {
            kind: ObjectKind::Milestone,
            replica: replica(),
            copy: Some(copy()),
            parent: None,
        })
        .await;
    assert_eq!(read, Ok(ReplicaObject::Milestone(cleared)));
}

/// A milestone the source closed is created, then closed by an edit when Forgejo created
/// it open.
#[tokio::test]
async fn a_closed_milestone_created_open_is_closed_by_an_edit() {
    let replay = Replay::new([
        respond(StatusCode::CREATED, milestone_json(21, "open", None)),
        respond(StatusCode::OK, milestone_json(21, "closed", None)),
        respond(StatusCode::OK, milestone_json(21, "closed", None)),
    ]);
    let closed = milestone(MilestoneState::Closed, None);
    let written = forgejo(&replay)
        .write(vec![WriteItem {
            action: Action::Create,
            replica: Some(replica()),
            copy: None,
            parent: None,
            object: ReplicaObject::Milestone(closed),
            mask: mask(),
        }])
        .await
        .remove(0)
        .unwrap();
    let edit = replay.request(1);
    assert_eq!(edit.method(), "PATCH");
    let body: serde_json::Value = serde_json::from_slice(edit.body()).unwrap();
    assert_eq!(body["state"], "closed");
    assert!(
        body["title"].is_null() && body["due_on"].is_null(),
        "{body}"
    );
    assert_eq!(replay.request(2).method(), "GET");
    assert!(written.degraded.is_empty(), "{:?}", written.degraded);
}

/// A failed edit or re-read after the create still names the copy, never created again.
#[tokio::test]
async fn a_create_whose_re_read_fails_still_names_its_copy() {
    let replay = Replay::new([respond(
        StatusCode::CREATED,
        milestone_json(21, "open", None),
    )]);
    let written = forgejo(&replay)
        .write(vec![WriteItem {
            action: Action::Create,
            replica: Some(replica()),
            copy: None,
            parent: None,
            object: ReplicaObject::Milestone(milestone(MilestoneState::Open, None)),
            mask: mask(),
        }])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(written.copy, Some(copy()));
    assert!(written.unfinished.is_some());
}

/// FJ-28, FJ-29, FJ-33: Forgejo records when Strait closes a milestone and dates a release by
/// its tag, so the probe declares each degraded, for the engine to log once per capability
/// scope; an asset's label, which it has no field for, goes on the fields line.
#[tokio::test]
async fn the_probe_declares_what_forgejo_cant_hold() {
    let replay = probed([respond(StatusCode::OK, user_json(5, "ada"))]);
    let probe = forgejo(&replay)
        .probe(&namespace(NamespaceKind::User, "ada"))
        .await
        .unwrap();
    let of = |kind, fields: &[&str]| KindFields {
        kind,
        fields: fields.iter().map(|field| field.to_string()).collect(),
    };
    assert_eq!(
        probe.degraded,
        [
            of(ObjectKind::Milestone, &["closed_at"]),
            of(ObjectKind::Release, &["published_at"]),
            of(ObjectKind::Asset, &["content_type", "created_at"]),
        ]
    );
    assert_eq!(probe.rendered, [of(ObjectKind::Asset, &["label"])]);
}

/// FJ-A1 (part): a `403` on a milestone's due date is `validation`, not lost access (FJ-5),
/// on a create as on an edit.
#[tokio::test]
async fn a_403_on_a_due_date_is_validation() {
    let dated = milestone(MilestoneState::Open, Some(Date::constant(2026, 12, 24)));
    let mut create = update(dated.clone());
    create.action = Action::Create;
    create.copy = None;
    for item in [create, update(dated)] {
        let replay = Replay::new([respond(StatusCode::FORBIDDEN, serde_json::json!({}))]);
        let results = forgejo(&replay).write(vec![item]).await;
        assert_eq!(
            results,
            [Err(Outcome::Validation {
                field: Some("due".into())
            })]
        );
    }
}

/// A refusal that isn't about a date stays `refused`: a `403` naming a token scope, one on
/// a write that carries no due date, and a `423` from an archived replica.
#[tokio::test]
async fn a_refusal_that_isnt_about_the_date_stays_refused() {
    let dated = update(milestone(
        MilestoneState::Open,
        Some(Date::constant(2026, 12, 24)),
    ));
    let mut undated = dated.clone();
    undated.mask = vec!["title".into()];
    let scope = "token does not have at least one of required scope(s): [write:issue]";
    let cases = [
        (
            dated.clone(),
            StatusCode::FORBIDDEN,
            scope,
            Outcome::Refused {
                lacking: "a permission".into(),
                token_scopes: vec!["write:issue".into()],
            },
        ),
        (
            undated,
            StatusCode::FORBIDDEN,
            "",
            Outcome::refused("a permission"),
        ),
        (
            dated,
            StatusCode::LOCKED,
            "",
            Outcome::refused("an unarchived repository"),
        ),
    ];
    for (item, status, message, expected) in cases {
        let replay = Replay::new([respond(status, serde_json::json!({ "message": message }))]);
        let results = forgejo(&replay).write(vec![item]).await;
        assert_eq!(results, [Err(expected)], "{status} {message}");
    }
}

/// ENG-74: a milestone nothing native belongs to is deleted by its copy's id.
#[tokio::test]
async fn a_milestone_is_deleted_by_its_id() {
    let delete = WriteItem {
        action: Action::Delete,
        mask: Vec::new(),
        ..update(milestone(MilestoneState::Open, None))
    };
    let replay = Replay::new([respond(StatusCode::NO_CONTENT, serde_json::Value::Null)]);
    let written = forgejo(&replay).write(vec![delete]).await.remove(0);
    assert_eq!(written.unwrap().copy, None);
    let request = replay.request(0);
    assert_eq!(request.method(), "DELETE");
    assert_eq!(
        request.uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets/milestones/21"
    );
}

/// ENG-74: a milestone kept for the native issues that belong to it has its description alone
/// written: neither its state nor its due date.
#[tokio::test]
async fn a_milestone_s_description_is_written_alone() {
    let stored = || {
        respond(
            StatusCode::OK,
            milestone_json(copy().key.parse().unwrap(), "open", None),
        )
    };
    let replay = Replay::new([stored(), stored()]);
    let kept = WriteItem {
        mask: vec!["description".into()],
        ..update(ReplicaMilestone {
            description: "This milestone was deleted at the source.".into(),
            ..milestone(MilestoneState::Open, None)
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
        serde_json::json!({ "description": "This milestone was deleted at the source." })
    );
}
