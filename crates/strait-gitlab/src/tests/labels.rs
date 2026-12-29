// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GL-A6 and GL-A7, the labels' half: a label is the project's own, its `::` is written so
//! that no tier scopes it, and it is read back as its source names it.

use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{CopyKey, ReadCopy, ReplicaLabel};

use super::*;

const EVERY: [&str; 3] = ["name", "color", "description"];
const POST: &str = "POST /projects/17/labels";
const GET: &str = "GET /projects/17/labels/12";
const PUT: &str = "PUT /projects/17/labels/12";
/// `priority::high` as GitLab holds it.
const UNSCOPED: &str = "priority:\u{200B}:high";

fn label(name: &str) -> ReplicaLabel {
    ReplicaLabel {
        name: name.into(),
        color: "#c5def5".into(),
        description: "How soon".into(),
    }
}

/// The label as GitLab answers it, `changes` made to its fields.
fn stored(status: u16, changes: Value) -> Response<Bytes> {
    let mut stored = json!({
        "id": 12,
        "name": "bug",
        "description": "How soon",
        "color": "#c5def5",
        "text_color": "#1F1E24",
        "is_project_label": true,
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

fn create(label: ReplicaLabel, fields: &[&str]) -> WriteItem {
    WriteItem {
        action: Action::Create,
        replica: Some(widgets()),
        copy: None,
        parent: None,
        object: ReplicaObject::Label(label),
        mask: fields.iter().map(|field| field.to_string()).collect(),
    }
}

fn update(label: ReplicaLabel, fields: &[&str]) -> WriteItem {
    WriteItem {
        action: Action::Update,
        copy: Some(copy()),
        ..create(label, fields)
    }
}

async fn read(replay: &Replay) -> Result<ReplicaObject, Outcome> {
    let copy = ReadCopy {
        kind: ObjectKind::Label,
        replica: widgets(),
        copy: Some(copy()),
        parent: None,
    };
    gitlab(replay).read_copy(copy).await
}

fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

/// GL-35: on the project, and re-read for the result (GL-40).
#[tokio::test]
async fn a_label_is_created_on_the_project_and_read_back() {
    let replay = Replay::new([stored(201, json!({})), stored(200, json!({}))]);
    let written = write_one(&replay, create(label("bug"), &EVERY))
        .await
        .unwrap();
    assert_eq!(replay.sent(), [POST, GET]);
    assert_eq!(
        replay.form(0),
        pairs(&[
            ("name", "bug"),
            ("color", "#c5def5"),
            ("description", "How soon"),
        ])
    );
    assert_eq!(written.copy, Some(copy()));
    let fields = EVERY.map(str::to_string);
    let fingerprint = FieldMask::new(&fields).fingerprint(&label("bug"));
    assert_eq!(written.fingerprint, Some(fingerprint));
    assert!(written.degraded.is_empty() && written.dropped.is_empty());
}

/// GL-42, GL-A7 (part): a `500` to a write is told by one read of the account, whatever the
/// method: `failed_alone` where the instance answers it, `unavailable` where it doesn't.
/// A `500` to a read gets none.
#[tokio::test]
async fn a_500_on_a_write_is_told_by_one_read_of_the_account() {
    let failed = || respond(500, json!({ "message": "500 Internal Server Error" }));
    let account = || respond(200, json!({ "id": 3, "username": "strait" }));
    let delete = WriteItem {
        action: Action::Delete,
        ..update(label("bug"), &[])
    };
    for (item, before, write) in [
        (create(label("bug"), &EVERY), None, POST),
        (update(label("bug"), &EVERY), Some(GET), PUT),
        (delete, Some(GET), "DELETE /projects/17/labels/12"),
    ] {
        for (read, expected) in [
            (Some(account()), Outcome::FailedAlone),
            (
                Some(respond(403, json!({ "error": "insufficient_scope" }))),
                Outcome::FailedAlone,
            ),
            (Some(failed()), Outcome::Unavailable),
            (None, Outcome::Unavailable),
        ] {
            // Each but a create reads the label first.
            let found = before.map(|_| stored(200, json!({})));
            let answers = found.into_iter().chain([failed()]).chain(read);
            let replay = Replay::new(answers);
            assert_eq!(write_one(&replay, item.clone()).await, Err(expected));
            let asked: Vec<_> = before.into_iter().chain([write, "GET /user"]).collect();
            assert_eq!(replay.sent(), asked);
        }
    }

    let replay = Replay::new([failed(), account()]);
    assert_eq!(self::read(&replay).await, Err(Outcome::Unavailable));
    assert_eq!(replay.sent(), [GET]);
}

/// GL-36: written with the zero-width space, read back as the source has it, and degraded,
/// since a filter on the source's name finds nothing.
#[tokio::test]
async fn a_scoped_name_is_written_unscoped_and_read_back_as_it_was() {
    let held = json!({ "name": UNSCOPED });
    let replay = Replay::new([stored(201, held.clone()), stored(200, held.clone())]);
    let written = write_one(&replay, create(label("priority::high"), &EVERY))
        .await
        .unwrap();
    assert_eq!(replay.form(0)[0], ("name".into(), UNSCOPED.into()));
    assert_eq!(written.degraded, ["name"]);
    let fields = EVERY.map(str::to_string);
    let expected = FieldMask::new(&fields).fingerprint(&label("priority::high"));
    assert_eq!(written.fingerprint, Some(expected));

    // Read before the next write, it is what Strait wrote: no drift.
    let replay = Replay::new([stored(200, held.clone())]);
    let read = read(&replay).await.unwrap();
    assert_eq!(read, ReplicaObject::Label(label("priority::high")));

    // A rename is written the same way; an edit of the rest leaves the name alone.
    let answers = || [(); 3].map(|()| stored(200, held.clone()));
    let replay = Replay::new(answers());
    let written = write_one(&replay, update(label("priority::high"), &EVERY))
        .await
        .unwrap();
    assert_eq!(replay.body(1)["new_name"], UNSCOPED);
    assert_eq!(written.degraded, ["name"]);
    let replay = Replay::new(answers());
    let written = write_one(&replay, update(label("priority::high"), &["color"]))
        .await
        .unwrap();
    assert_eq!(replay.body(1), json!({ "color": "#c5def5" }));
    assert!(written.degraded.is_empty());
}

/// GL-36: GitLab scopes a label on any `::` in its name, one of a longer run too.
#[tokio::test]
async fn no_run_of_colons_leaves_a_scope() {
    for (name, held) in [
        ("a::b::c", "a:\u{200B}:b:\u{200B}:c"),
        ("a:::b", "a:\u{200B}:\u{200B}:b"),
        ("::", ":\u{200B}:"),
        ("a:b", "a:b"),
    ] {
        let answers = [201, 200].map(|status| stored(status, json!({ "name": held })));
        let replay = Replay::new(answers);
        let written = write_one(&replay, create(label(name), &EVERY))
            .await
            .unwrap();
        assert_eq!(replay.form(0)[0], ("name".into(), held.into()));
        let degraded = if name == held { vec![] } else { vec!["name"] };
        assert_eq!(written.degraded, degraded, "{name}");
    }
}

/// GitLab keeps a colour in the case it was given, and strips a name.
#[tokio::test]
async fn a_label_is_read_as_the_model_writes_one() {
    let held = json!({ "color": "#C5DEF5", "description": null });
    let replay = Replay::new([stored(200, held)]);
    let expected = ReplicaLabel {
        description: String::new(),
        ..label("bug")
    };
    assert_eq!(read(&replay).await.unwrap(), ReplicaObject::Label(expected));

    let replay = Replay::new([stored(201, json!({})), stored(200, json!({}))]);
    let written = write_one(&replay, create(label(" bug "), &EVERY))
        .await
        .unwrap();
    assert_eq!(replay.form(0)[0], ("name".into(), "bug".into()));
    assert!(written.degraded.is_empty());
}

#[tokio::test]
async fn an_update_writes_the_fields_of_its_mask_by_the_copys_id() {
    let edited = json!({ "color": "#ff0000", "description": "" });
    let replay = Replay::new([
        stored(200, json!({})),
        stored(200, edited.clone()),
        stored(200, edited),
    ]);
    let red = ReplicaLabel {
        color: "#ff0000".into(),
        description: String::new(),
        ..label("bug")
    };
    let written = write_one(&replay, update(red, &["color", "description"]))
        .await
        .unwrap();
    assert_eq!(replay.sent(), [GET, PUT, GET]);
    let sent = json!({ "color": "#ff0000", "description": "" });
    assert_eq!(replay.body(1), sent);
    assert!(written.degraded.is_empty());

    // The description alone: a field outside the mask is left alone.
    let held = || stored(200, json!({ "name": UNSCOPED }));
    let replay = Replay::new([held(), held(), held()]);
    let written = write_one(&replay, update(label("priority::high"), &["description"]))
        .await
        .unwrap();
    assert_eq!(replay.body(1), json!({ "description": "How soon" }));
    assert!(written.degraded.is_empty());
}

/// GL-35, GL-41: GitLab finds a label by its title where no id is, and answers its group's
/// labels on the project's route, one a person promoted under the id of the copy it was:
/// neither is the copy, and nothing is written to it.
#[tokio::test]
async fn a_label_that_is_not_the_projects_copy_is_never_written_to() {
    let another = json!({ "id": 99, "name": "12" });
    let promoted = json!({ "is_project_label": false });
    for answer in [
        stored(200, another),
        stored(200, promoted.clone()),
        not_found(),
    ] {
        let replay = Replay::new([answer, project(json!({}))]);
        let outcome = write_one(&replay, update(label("bug"), &EVERY)).await;
        assert_eq!(outcome, Err(Outcome::NotFound));
        assert_eq!(replay.sent(), [GET, "GET /projects/17"]);
    }
    let replay = Replay::new([stored(200, promoted), project(json!({}))]);
    assert_eq!(read(&replay).await, Err(Outcome::NotFound));
    let replay = Replay::new([not_found(), not_found()]);
    assert_eq!(read(&replay).await, Err(Outcome::NoAccess));
}

/// ADR 0015: a name another label holds, the project's or its group's, is `path_taken`; any
/// other refusal names its field as the protocol does.
#[tokio::test]
async fn a_refused_label_says_why() {
    let refused = |field: &str, error: &str| respond(400, json!({ "message": { field: [error] } }));
    let field = |field: &str| Outcome::Validation {
        field: Some(field.into()),
    };
    let exists = respond(409, json!({ "message": "Label already exists" }));
    let taken = refused("title", "has already been taken");
    for (answer, expected) in [
        (exists, Outcome::PathTaken),
        (taken, Outcome::PathTaken),
        (refused("title", "is invalid"), field("name")),
        (
            refused("color", "must be a valid color code"),
            field("color"),
        ),
        (refused("description", "is too long"), field("description")),
        (respond(403, json!({})), Outcome::refused("a permission")),
    ] {
        let replay = Replay::new([answer]);
        let outcome = write_one(&replay, create(label("bug"), &EVERY)).await;
        assert_eq!(outcome, Err(expected));
    }
    // A rename GitLab refuses for the project's own label, then for its group's.
    let of_group = "already exists at group level for acme. Please choose another one.";
    for error in ["has already been taken", of_group] {
        let replay = Replay::new([stored(200, json!({})), refused("title", error)]);
        let outcome = write_one(&replay, update(label("a"), &EVERY)).await;
        assert_eq!(outcome, Err(Outcome::PathTaken));
    }
}

#[tokio::test]
async fn a_label_is_never_created_twice_when_its_read_back_fails() {
    let replay = Replay::new([stored(201, json!({})), respond(403, json!({}))]);
    let written = write_one(&replay, create(label("bug"), &EVERY))
        .await
        .unwrap();
    assert_eq!(written.copy, Some(copy()));
    assert_eq!(written.fingerprint, None);
    assert_eq!(written.unfinished, Some(Outcome::refused("a permission")));
    assert!(written.degraded.is_empty());

    // The next pass finds it as it was sent and writes nothing: its loss is told now (GL-36).
    let replay = Replay::new([stored(201, json!({})), respond(403, json!({}))]);
    let written = write_one(&replay, create(label("priority::high"), &EVERY))
        .await
        .unwrap();
    assert!(written.unfinished.is_some());
    assert_eq!(written.degraded, ["name"]);
}

#[tokio::test]
async fn a_label_item_that_misses_what_it_needs_sends_nothing() {
    let replay = Replay::default();
    for (missing, fields) in [("name", ["color"]), ("color", ["name"])] {
        let outcome = write_one(&replay, create(label("bug"), &fields)).await;
        let field = Some(missing.to_string());
        assert_eq!(outcome, Err(Outcome::Validation { field }));
    }
    let unnamed = WriteItem {
        copy: None,
        ..update(label("bug"), &EVERY)
    };
    let outcome = write_one(&replay, unnamed).await;
    assert!(matches!(outcome, Err(Outcome::ProtocolError { .. })));
    assert!(replay.sent().is_empty());
}

/// ENG-74, GL-38: a label nothing native carries is deleted by its copy's id, once it is known
/// for the copy: GitLab would delete another by its title.
#[tokio::test]
async fn a_label_is_deleted_by_the_copys_id() {
    let delete = || WriteItem {
        action: Action::Delete,
        ..update(label("bug"), &[])
    };
    let replay = Replay::new([stored(200, json!({})), no_content()]);
    let written = write_one(&replay, delete()).await.unwrap();
    assert_eq!(replay.sent(), [GET, "DELETE /projects/17/labels/12"]);
    assert_eq!(written.copy, None);

    let another = json!({ "id": 99, "name": "12" });
    let promoted = json!({ "is_project_label": false });
    for answer in [stored(200, another), stored(200, promoted), not_found()] {
        let replay = Replay::new([answer, project(json!({}))]);
        assert_eq!(write_one(&replay, delete()).await, Err(Outcome::NotFound));
        assert_eq!(replay.sent(), [GET, "GET /projects/17"]);
    }
}
