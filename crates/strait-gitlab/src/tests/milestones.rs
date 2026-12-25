// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GL-A6 and GL-A7, the milestones' half: a milestone is the project's own, written by its
//! id, and a title its group's milestones hold is refused, never shared.

use jiff::civil::Date;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{MilestoneState, ObjectKind};
use strait_sdk::protocol::{CopyKey, ReadCopy, ReplicaMilestone};

use super::*;

const EVERY: [&str; 4] = ["title", "description", "state", "due"];
const POST: &str = "POST /projects/17/milestones";
const GET: &str = "GET /projects/17/milestones/12";
const PUT: &str = "PUT /projects/17/milestones/12";

fn milestone() -> ReplicaMilestone {
    ReplicaMilestone {
        title: "v1.0".into(),
        description: "First release".into(),
        state: MilestoneState::Open,
        due: Some(Date::constant(2026, 6, 30)),
    }
}

/// The milestone as GitLab answers it, `changes` made to its fields.
fn stored(status: u16, changes: Value) -> Response<Bytes> {
    let mut stored = json!({
        "id": 12,
        "iid": 3,
        "project_id": 17,
        "title": "v1.0",
        "description": "First release",
        "state": "active",
        "due_date": "2026-06-30",
        "start_date": null,
    });
    for (field, value) in changes.as_object().unwrap() {
        stored[field] = value.clone();
    }
    respond(status, stored)
}

fn copy() -> CopyKey {
    CopyKey {
        key: "12".into(),
        number: None,
    }
}

fn create(milestone: ReplicaMilestone, fields: &[&str]) -> WriteItem {
    WriteItem {
        action: Action::Create,
        replica: Some(widgets()),
        copy: None,
        parent: None,
        object: ReplicaObject::Milestone(milestone),
        mask: fields.iter().map(|field| field.to_string()).collect(),
    }
}

fn update(milestone: ReplicaMilestone, fields: &[&str]) -> WriteItem {
    WriteItem {
        action: Action::Update,
        copy: Some(copy()),
        ..create(milestone, fields)
    }
}

async fn read(replay: &Replay) -> Result<ReplicaObject, Outcome> {
    let copy = ReadCopy {
        kind: ObjectKind::Milestone,
        replica: widgets(),
        copy: Some(copy()),
        parent: None,
    };
    gitlab(replay).read_copy(copy).await
}

/// GL-35, GL-37: on the project, its fields native, and re-read for the result (GL-40).
#[tokio::test]
async fn a_milestone_is_created_on_the_project_and_read_back() {
    let replay = Replay::new([stored(201, json!({})), stored(200, json!({}))]);
    let written = write_one(&replay, create(milestone(), &EVERY))
        .await
        .unwrap();
    assert_eq!(replay.sent(), [POST, GET]);
    let sent = [
        ("title", "v1.0"),
        ("description", "First release"),
        ("due_date", "2026-06-30"),
    ];
    let sent = sent.map(|(field, value)| (field.to_string(), value.to_string()));
    assert_eq!(replay.form(0), sent);
    // GitLab's own number for it isn't the source's, and nothing reaches it by that.
    assert_eq!(written.copy, Some(copy()));
    let fields = EVERY.map(str::to_string);
    let fingerprint = FieldMask::new(&fields).fingerprint(&milestone());
    assert_eq!(written.fingerprint, Some(fingerprint));
    assert!(written.degraded.is_empty() && written.dropped.is_empty());

    let replay = Replay::new([stored(200, json!({}))]);
    let read = read(&replay).await.unwrap();
    assert_eq!(read, ReplicaObject::Milestone(milestone()));
}

#[tokio::test]
async fn a_closed_milestone_is_closed_once_created() {
    let closed = || stored(200, json!({ "state": "closed", "due_date": null }));
    let replay = Replay::new([stored(201, json!({ "due_date": null })), closed(), closed()]);
    let milestone = ReplicaMilestone {
        state: MilestoneState::Closed,
        due: None,
        ..milestone()
    };
    let written = write_one(&replay, create(milestone, &EVERY)).await.unwrap();
    assert_eq!(replay.sent(), [POST, PUT, GET]);
    assert!(replay.form(0).iter().all(|(field, _)| field != "due_date"));
    assert_eq!(replay.body(1), json!({ "state_event": "close" }));
    assert!(written.degraded.is_empty());

    // Created, then not closed: it is never created again (ENG-83).
    let replay = Replay::new([stored(201, json!({})), respond(403, json!({}))]);
    let closed = ReplicaMilestone {
        state: MilestoneState::Closed,
        ..self::milestone()
    };
    let written = write_one(&replay, create(closed, &EVERY)).await.unwrap();
    assert_eq!((written.copy, written.fingerprint), (Some(copy()), None));
    assert_eq!(written.unfinished, Some(Outcome::refused("a permission")));
}

#[tokio::test]
async fn an_update_writes_the_fields_of_its_mask_by_the_copys_id() {
    let edited = || stored(200, json!({ "due_date": null, "description": "" }));
    let replay = Replay::new([edited(), edited(), edited()]);
    let cleared = ReplicaMilestone {
        description: String::new(),
        due: None,
        ..milestone()
    };
    let written = write_one(&replay, update(cleared, &EVERY)).await.unwrap();
    assert_eq!(replay.sent(), [PUT, PUT, GET]);
    let fields = json!({ "title": "v1.0", "description": "", "due_date": "" });
    assert_eq!(replay.body(0), fields);
    assert_eq!(replay.body(1), json!({ "state_event": "activate" }));
    assert!(written.degraded.is_empty());

    let replay = Replay::new([stored(200, json!({})), stored(200, json!({}))]);
    write_one(&replay, update(milestone(), &["due"]))
        .await
        .unwrap();
    assert_eq!(replay.body(0), json!({ "due_date": "2026-06-30" }));
}

/// GitLab closes or reopens a milestone before it checks the rest of the request: the state
/// goes alone, once the rest is taken, so that a refused edit leaves the copy as it was.
#[tokio::test]
async fn a_refused_edit_leaves_the_state_as_it_was() {
    let closed = || ReplicaMilestone {
        state: MilestoneState::Closed,
        ..milestone()
    };
    let shown = r#"Failed to update milestone {title: ["already being used"]}"#;
    let replay = Replay::new([respond(400, json!({ "message": shown }))]);
    let outcome = write_one(&replay, update(closed(), &EVERY)).await;
    let field = Some("title".to_string());
    assert_eq!(outcome, Err(Outcome::Validation { field }));
    assert_eq!(replay.sent(), [PUT]);
    assert_eq!(replay.body(0).get("state_event"), None);

    // The rest taken and the state not: the copy holds what this write sent.
    let replay = Replay::new([stored(200, json!({})), respond(403, json!({}))]);
    let written = write_one(&replay, update(closed(), &EVERY)).await.unwrap();
    assert_eq!(written.unfinished, Some(Outcome::refused("a permission")));

    // The state alone is one request.
    let replay = Replay::new([stored(200, json!({})), stored(200, json!({}))]);
    write_one(&replay, update(closed(), &["state"]))
        .await
        .unwrap();
    assert_eq!(replay.sent(), [PUT, GET]);
    assert_eq!(replay.body(0), json!({ "state_event": "close" }));
}

/// GL-37: GitLab refuses a title a milestone of the project's groups holds, in one text that
/// shows its errors as Ruby does, 3.4's way or the one before. The ancestor's is never used.
#[tokio::test]
async fn a_title_an_ancestor_groups_milestone_holds_is_a_validation() {
    let error = "already being used for another group or project milestone.";
    for shown in [
        format!(r#"Failed to create milestone {{title: ["{error}"]}}"#),
        format!(r#"Failed to create milestone {{:title=>["{error}"]}}"#),
    ] {
        let replay = Replay::new([respond(400, json!({ "message": shown }))]);
        let outcome = write_one(&replay, create(milestone(), &EVERY)).await;
        let field = Some("title".to_string());
        assert_eq!(outcome, Err(Outcome::Validation { field }));
        assert_eq!(replay.sent(), [POST]);
    }
    let shown = r#"Failed to update milestone {due_date: ["date must not be after 9999-12-31"]}"#;
    let replay = Replay::new([respond(400, json!({ "message": shown }))]);
    let outcome = write_one(&replay, update(milestone(), &EVERY)).await;
    let field = Some("due".to_string());
    assert_eq!(outcome, Err(Outcome::Validation { field }));
}

/// GL-41.
#[tokio::test]
async fn a_milestone_that_is_gone_is_told_from_a_replica_that_is_lost() {
    let replay = Replay::new([not_found(), project(json!({}))]);
    assert_eq!(read(&replay).await, Err(Outcome::NotFound));
    let replay = Replay::new([not_found(), not_found()]);
    let outcome = write_one(&replay, update(milestone(), &EVERY)).await;
    assert_eq!(outcome, Err(Outcome::NoAccess));
}

#[tokio::test]
async fn a_milestone_item_that_misses_what_it_needs_sends_nothing() {
    let replay = Replay::default();
    let outcome = write_one(&replay, create(milestone(), &["due"])).await;
    let field = Some("title".to_string());
    assert_eq!(outcome, Err(Outcome::Validation { field }));
    let unnamed = WriteItem {
        copy: None,
        ..update(milestone(), &EVERY)
    };
    let outcome = write_one(&replay, unnamed).await;
    assert!(matches!(outcome, Err(Outcome::ProtocolError { .. })));
    assert!(replay.sent().is_empty());
}

/// ENG-74, GL-38: a milestone nothing native belongs to is deleted by its copy's id.
#[tokio::test]
async fn a_milestone_is_deleted_by_the_copys_id() {
    const DELETE: &str = "DELETE /projects/17/milestones/12";
    let delete = || WriteItem {
        action: Action::Delete,
        ..update(milestone(), &[])
    };
    let replay = Replay::new([no_content()]);
    let written = write_one(&replay, delete()).await.unwrap();
    assert_eq!(replay.sent(), [DELETE]);
    assert_eq!(written.copy, None);

    let replay = Replay::new([not_found(), project(json!({}))]);
    assert_eq!(write_one(&replay, delete()).await, Err(Outcome::NotFound));
    let replay = Replay::new([not_found(), not_found()]);
    assert_eq!(write_one(&replay, delete()).await, Err(Outcome::NoAccess));
}
