// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GL-A5, the releases' half: a release is created on its tag with the date the source
//! published it at, found by that tag, and deleted without it.

use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{CopyKey, ReadCopy, ReplicaRelease};

use super::*;

const EVERY: [&str; 3] = ["name", "body", "published_at"];
const POST: &str = "POST /projects/17/releases";
const GET: &str = "GET /projects/17/releases/release%2F1.0";
const PUT: &str = "PUT /projects/17/releases/release%2F1.0";
const DELETE: &str = "DELETE /projects/17/releases/release%2F1.0";
const LATEST: &str = "GET /projects/17/releases?order_by=released_at&sort=desc&per_page=1";

fn release() -> ReplicaRelease {
    ReplicaRelease {
        tag: "release/1.0".into(),
        name: "One".into(),
        body: "Notes".into(),
        prerelease: false,
        published_at: Some("2026-01-01T00:00:00Z".parse().unwrap()),
        latest: None,
    }
}

/// The release as GitLab answers it, `changes` made to its fields.
fn stored_json(changes: Value) -> Value {
    let mut stored = json!({
        "tag_name": "release/1.0",
        "name": "One",
        "description": "Notes",
        "created_at": "2026-05-02T03:04:05.678Z",
        "released_at": "2026-01-01T00:00:00.000Z",
        "upcoming_release": false,
        "assets": { "count": 4, "sources": [], "links": [] },
    });
    for (field, value) in changes.as_object().unwrap() {
        stored[field] = value.clone();
    }
    stored
}

fn stored(status: u16, changes: Value) -> Response<Bytes> {
    respond(status, stored_json(changes))
}

fn copy() -> CopyKey {
    CopyKey {
        key: "17/release/1.0".into(),
        number: None,
    }
}

fn item(action: Action, release: ReplicaRelease, fields: &[&str]) -> WriteItem {
    WriteItem {
        copy: (action != Action::Create).then(copy),
        action,
        replica: Some(widgets()),
        parent: None,
        object: ReplicaObject::Release(release),
        mask: fields.iter().map(|field| field.to_string()).collect(),
    }
}

async fn read(replay: &Replay) -> Result<ReplicaObject, Outcome> {
    let copy = ReadCopy {
        kind: ObjectKind::Release,
        replica: widgets(),
        copy: Some(copy()),
        parent: None,
    };
    gitlab(replay).read_copy(copy).await
}

/// GL-29: its date is the source's, written exactly; no ref is named, from which GitLab would
/// make a tag that isn't there. Re-read for the result (GL-40).
#[tokio::test]
async fn a_release_is_created_on_its_tag_with_the_date_of_the_source() {
    let replay = Replay::new([stored(201, json!({})), stored(200, json!({}))]);
    let written = write_one(&replay, item(Action::Create, release(), &EVERY))
        .await
        .unwrap();
    assert_eq!(replay.sent(), [POST, GET]);
    let sent = replay.body(0);
    let named = ["tag_name", "name", "description", "released_at"].map(|field| &sent[field]);
    assert_eq!(
        named,
        ["release/1.0", "One", "Notes", "2026-01-01T00:00:00Z"]
    );
    for field in ["ref", "tag_message"] {
        assert_eq!(sent.get(field), None, "{sent}");
    }
    // A tag is one project's: the key says which.
    assert_eq!(written.copy, Some(copy()));
    let fields = EVERY.map(str::to_string);
    let fingerprint = FieldMask::new(&fields).fingerprint(&release());
    assert_eq!(written.fingerprint, Some(fingerprint));
    assert_eq!(written.degraded, Vec::<String>::new());
}

#[tokio::test]
async fn a_create_says_what_it_was_refused_for() {
    let refused = |field: Option<&str>| Outcome::Validation {
        field: field.map(str::to_string),
    };
    let cases = [
        (409, json!("Release already exists"), refused(Some("tag"))),
        (422, json!("Ref is not specified"), refused(None)),
        (
            400,
            json!({ "name": ["is too long (maximum is 255 characters)"] }),
            refused(Some("name")),
        ),
        (
            429,
            json!("Too many releases"),
            Outcome::RateLimited { retry_after: None },
        ),
    ];
    for (status, message, expected) in cases {
        let replay = Replay::new([respond(status, json!({ "message": message }))]);
        let create = item(Action::Create, release(), &EVERY);
        assert_eq!(write_one(&replay, create).await, Err(expected), "{status}");
    }
}

/// ENG-83: once created, a release whose re-read fails is never created again.
#[tokio::test]
async fn a_release_whose_read_fails_after_its_create_is_unfinished() {
    let replay = Replay::new([stored(201, json!({}))]);
    let create = item(Action::Create, release(), &EVERY);
    let written = write_one(&replay, create).await.unwrap();
    assert_eq!(written.unfinished, Some(Outcome::Unavailable));
    assert_eq!(written.copy, Some(copy()));
}

#[tokio::test]
async fn an_edit_sends_the_fields_of_the_mask() {
    let changed = ReplicaRelease {
        body: "More notes".into(),
        ..release()
    };
    let answer = || stored(200, json!({ "description": "More notes" }));
    let replay = Replay::new([answer(), answer()]);
    let update = item(Action::Update, changed, &["body"]);
    let written = write_one(&replay, update).await.unwrap();
    assert_eq!(replay.sent(), [PUT, GET]);
    assert_eq!(replay.body(0), json!({ "description": "More notes" }));
    assert_eq!(written.copy, Some(copy()));
    assert_eq!(written.degraded, Vec::<String>::new());
}

/// ADR 0014, FJ-27's rule on GitLab: a read says whether GitLab shows the release as the
/// project's latest, which is the first by date.
#[tokio::test]
async fn a_read_tells_whether_the_release_is_the_latest() {
    let other = json!([stored_json(json!({ "tag_name": "v2" }))]);
    let itself = json!([stored_json(json!({}))]);
    for (latest, expected) in [(itself, true), (other, false), (json!([]), false)] {
        let replay = Replay::new([stored(200, json!({})), respond(200, latest)]);
        let expected = ReplicaRelease {
            latest: Some(expected),
            ..release()
        };
        assert_eq!(read(&replay).await, Ok(ReplicaObject::Release(expected)));
        assert_eq!(replay.sent(), [GET, LATEST]);
    }
}

/// GL-33, ADR 0004: the release goes, its tag stays.
#[tokio::test]
async fn a_release_is_deleted_by_its_tag_which_stays() {
    let replay = Replay::new([stored(200, json!({}))]);
    let delete = item(Action::Delete, release(), &[]);
    let written = write_one(&replay, delete).await.unwrap();
    assert_eq!(replay.sent(), [DELETE]);
    assert_eq!(written.copy, None);
}

/// GL-41: GitLab answers `403` to an edit or a deletion of a release that isn't there, as to
/// one the account can't change: a read tells which.
#[tokio::test]
async fn a_release_that_isnt_there_is_not_found_and_not_a_missing_right() {
    let forbidden = || respond(403, json!({ "message": "403 Forbidden" }));
    for action in [Action::Update, Action::Delete] {
        let request = match action {
            Action::Update => PUT,
            _ => DELETE,
        };
        let gone = Replay::new([forbidden(), not_found(), project(json!({}))]);
        let result = write_one(&gone, item(action, release(), &EVERY)).await;
        assert_eq!(result, Err(Outcome::NotFound));
        assert_eq!(gone.sent(), [request, GET, "GET /projects/17"]);

        let held = Replay::new([forbidden(), stored(200, json!({}))]);
        let result = write_one(&held, item(action, release(), &EVERY)).await;
        assert_eq!(result, Err(Outcome::refused("a permission")));
    }
    let lost = Replay::new([not_found(), not_found()]);
    assert_eq!(read(&lost).await, Err(Outcome::NoAccess));
}
