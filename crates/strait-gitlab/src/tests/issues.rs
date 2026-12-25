// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GL-A4 and GL-A7, the issues' half: how an issue is created, updated, reopened, stubbed
//! and read back, and what its answers mean.

use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{IssueState, ObjectKind};
use strait_sdk::protocol::{CopyKey, ReadCopy, ReplicaIssue};

use super::*;

const CREATED: &str = "2024-03-01T10:00:00Z";
const EVERY: [&str; 6] = ["title", "body", "state", "locked", "labels", "milestone"];

fn issue() -> ReplicaIssue {
    ReplicaIssue {
        title: "It breaks".into(),
        body: "On Tuesdays.".into(),
        state: IssueState::Open,
        locked: true,
        lock_reason: None,
        labels: Vec::new(),
        milestone: None,
        number: None,
        created_at: None,
    }
}

fn numbered() -> ReplicaIssue {
    ReplicaIssue {
        number: Some(5),
        created_at: Some(CREATED.parse().unwrap()),
        ..issue()
    }
}

/// The issue as a listing answers it, `changes` made to its fields.
fn stored_json(changes: Value) -> Value {
    let mut stored = json!({
        "id": 301,
        "iid": 5,
        "title": "It breaks",
        "description": "On Tuesdays.",
        "state": "opened",
        "labels": [],
        "milestone": null,
        "discussion_locked": true,
        "created_at": "2024-03-01T10:00:00.000Z",
        "issue_type": "issue",
        "confidential": false,
    });
    for (field, value) in changes.as_object().unwrap() {
        stored[field] = value.clone();
    }
    stored
}

/// GitLab's answer to a write of it, whose labels are their names alone.
fn answered(status: u16, changes: Value) -> Response<Bytes> {
    let mut answer = stored_json(changes);
    answer["labels"] = json!(["bug"]);
    respond(status, answer)
}

fn listed(changes: Value) -> Response<Bytes> {
    respond(200, json!([stored_json(changes)]))
}

fn copy() -> CopyKey {
    CopyKey {
        key: "301".into(),
        number: Some(5),
    }
}

fn mask(fields: &[&str]) -> Vec<String> {
    fields.iter().map(|field| field.to_string()).collect()
}

fn create(issue: ReplicaIssue, fields: &[&str]) -> WriteItem {
    WriteItem {
        action: Action::Create,
        replica: Some(widgets()),
        copy: None,
        parent: None,
        object: ReplicaObject::Issue(issue),
        mask: mask(fields),
    }
}

fn update(issue: ReplicaIssue, fields: &[&str]) -> WriteItem {
    WriteItem {
        action: Action::Update,
        copy: Some(copy()),
        ..create(issue, fields)
    }
}

const LIST: &str = "GET /projects/17/issues?iids%5B%5D=5&with_labels_details=true";
const PUT: &str = "PUT /projects/17/issues/5";

fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

#[tokio::test]
async fn an_issue_is_created_whole_in_one_request_and_read_back() {
    let replay = Replay::new([answered(201, json!({})), listed(json!({}))]);
    let every = [&EVERY[..], &["number", "created_at"]].concat();
    let written = write_one(&replay, create(numbered(), &every))
        .await
        .unwrap();
    assert_eq!(replay.sent(), ["POST /projects/17/issues", LIST]);
    // Neither its type nor whether it is confidential is written (GL-25).
    assert_eq!(
        replay.body(0),
        json!({
            "title": "It breaks",
            "description": "On Tuesdays.",
            "discussion_locked": true,
            "iid": 5,
            "created_at": CREATED,
        })
    );
    assert_eq!(written.copy, Some(copy()));
    assert_eq!(written.key, widgets());
    let fields = mask(&every);
    let fingerprint = FieldMask::new(&fields).fingerprint(&issue());
    assert_eq!(written.fingerprint, Some(fingerprint));
    assert_eq!((written.dropped, written.degraded), (vec![], vec![]));
    assert_eq!((written.unfinished, written.failed_escapes), (None, vec![]));
}

#[tokio::test]
async fn an_issue_without_a_number_or_a_date_in_its_mask_asks_for_neither() {
    let replay = Replay::new([answered(201, json!({})), listed(json!({}))]);
    let written = write_one(&replay, create(numbered(), &EVERY))
        .await
        .unwrap();
    let body = replay.body(0);
    assert!(body.get("iid").is_none() && body.get("created_at").is_none());
    assert!(written.dropped.is_empty());
}

#[tokio::test]
async fn a_closed_issue_is_closed_once_created() {
    let closed = json!({ "state": "closed" });
    let replay = Replay::new([
        answered(201, json!({})),
        answered(200, closed.clone()),
        listed(closed),
    ]);
    let issue = ReplicaIssue {
        state: IssueState::Closed,
        ..issue()
    };
    let written = write_one(&replay, create(issue, &EVERY)).await.unwrap();
    assert_eq!(replay.sent(), ["POST /projects/17/issues", PUT, LIST]);
    assert_eq!(replay.form(1), pairs(&[("state_event", "close")]));
    assert!(written.degraded.is_empty());
}

#[tokio::test]
async fn a_number_a_native_issue_holds_gives_way_to_the_next_free_one() {
    let duplicated = respond(409, json!({ "message": "Duplicated issue" }));
    let taken = json!({ "id": 302, "iid": 9 });
    let replay = Replay::new([duplicated, answered(201, taken.clone()), listed(taken)]);
    let fields = [&EVERY[..], &["number", "created_at"]].concat();
    let written = write_one(&replay, create(numbered(), &fields))
        .await
        .unwrap();
    assert_eq!(replay.body(0)["iid"], 5);
    assert_eq!(replay.body(1).get("iid"), None);
    assert_eq!(replay.body(1)["created_at"], CREATED);
    let copy = written.copy.unwrap();
    assert_eq!((copy.key.as_str(), copy.number), ("302", Some(9)));
    // Held by another issue, it isn't a field GitLab drops.
    assert!(written.dropped.is_empty());

    let twice = || respond(409, json!({ "message": "Duplicated issue" }));
    let replay = Replay::new([twice(), twice()]);
    let refused = write_one(&replay, create(numbered(), &fields)).await;
    assert_eq!(refused, Err(Outcome::Validation { field: None }));
    assert_eq!(replay.sent().len(), 2);
}

#[tokio::test]
async fn fields_gitlab_dropped_are_named_on_the_read_back() {
    let stored = json!({
        "iid": 9,
        "created_at": "2026-12-23T08:00:00.123Z",
        "discussion_locked": null,
        "title": "It",
    });
    let replay = Replay::new([answered(201, stored.clone()), listed(stored)]);
    let fields = [&EVERY[..], &["number", "created_at"]].concat();
    let written = write_one(&replay, create(numbered(), &fields))
        .await
        .unwrap();
    assert_eq!(written.dropped, ["locked", "number", "created_at"]);
    assert_eq!(written.degraded, ["title"]);
}

#[tokio::test]
async fn an_issue_is_never_created_twice_when_a_later_request_fails() {
    let replay = Replay::new([answered(201, json!({})), respond(403, json!({}))]);
    let written = write_one(&replay, create(issue(), &EVERY)).await.unwrap();
    assert_eq!(written.copy, Some(copy()));
    assert_eq!(written.fingerprint, None);
    assert_eq!(written.unfinished, Some(Outcome::refused("a permission")));
}

/// GL-40: what GitLab dropped is named even when the issue isn't read back, or a command ran
/// in its body, which changes neither its number nor its date.
#[tokio::test]
async fn a_number_and_a_date_gitlab_dropped_are_named_whatever_comes_after() {
    let theirs = json!({ "iid": 9, "created_at": "2026-12-23T08:00:00.123Z" });
    let fields = [&EVERY[..], &["number", "created_at"]].concat();
    let replay = Replay::new([answered(201, theirs.clone()), respond(500, json!({}))]);
    let written = write_one(&replay, create(numbered(), &fields))
        .await
        .unwrap();
    assert!(written.unfinished.is_some());
    assert_eq!(written.dropped, ["number", "created_at"]);

    let mut ran = theirs;
    ran["description"] = json!("On");
    ran["discussion_locked"] = json!(false);
    let replay = Replay::new([answered(201, ran.clone()), listed(ran)]);
    let written = write_one(&replay, create(numbered(), &fields))
        .await
        .unwrap();
    assert_eq!(written.failed_escapes, ["body"]);
    assert_eq!(written.dropped, ["number", "created_at"]);
    assert!(written.degraded.is_empty());

    // One another issue holds is no field GitLab drops, read back or not.
    let duplicated = respond(409, json!({ "message": "Duplicated issue" }));
    let taken = json!({ "id": 302, "iid": 9 });
    let replay = Replay::new([duplicated, answered(201, taken), respond(500, json!({}))]);
    let written = write_one(&replay, create(numbered(), &fields))
        .await
        .unwrap();
    assert!(written.unfinished.is_some() && written.dropped.is_empty());
}

#[tokio::test]
async fn a_refused_field_is_named_as_the_protocol_does() {
    for (gitlab, protocol) in [("title", Some("title")), ("description", Some("body"))] {
        let refused = respond(400, json!({ "message": { gitlab: ["is too long"] } }));
        let replay = Replay::new([refused]);
        let outcome = write_one(&replay, create(issue(), &EVERY)).await;
        let field = protocol.map(str::to_string);
        assert_eq!(outcome, Err(Outcome::Validation { field }));
    }
}

#[tokio::test]
async fn an_update_writes_the_fields_of_its_mask_alone_in_one_request() {
    let edited = json!({ "title": "New", "state": "closed" });
    let replay = Replay::new([listed(json!({})), answered(200, json!({})), listed(edited)]);
    let issue = ReplicaIssue {
        title: "New".into(),
        state: IssueState::Closed,
        ..issue()
    };
    let written = write_one(&replay, update(issue, &["title", "state", "locked"]))
        .await
        .unwrap();
    assert_eq!(replay.sent(), [LIST, PUT, LIST]);
    assert_eq!(
        replay.form(1),
        pairs(&[
            ("title", "New"),
            ("state_event", "close"),
            ("discussion_locked", "true")
        ])
    );
    assert!(written.degraded.is_empty() && written.dropped.is_empty());
}

#[tokio::test]
async fn a_reopen_is_three_writes() {
    let closed = json!({ "state": "closed" });
    let replay = Replay::new([
        listed(closed.clone()),
        answered(200, closed),
        answered(200, json!({})),
        answered(200, json!({})),
        listed(json!({})),
    ]);
    let written = write_one(&replay, update(issue(), &["body", "state", "locked"]))
        .await
        .unwrap();
    assert_eq!(replay.sent(), [LIST, PUT, PUT, PUT, LIST]);
    let unlocked = [
        ("description", "On Tuesdays."),
        ("discussion_locked", "false"),
    ];
    assert_eq!(replay.form(1), pairs(&unlocked));
    assert_eq!(replay.form(2), pairs(&[("state_event", "reopen")]));
    assert_eq!(replay.form(3), pairs(&[("discussion_locked", "true")]));
    assert!(written.degraded.is_empty() && written.dropped.is_empty());
}

/// ENG-57, GL-24: the restore of a reopen a command stopped finds the issue unlocked, and
/// locks it as well.
#[tokio::test]
async fn a_reopen_locks_an_issue_found_unlocked() {
    let unlocked = json!({ "state": "closed", "discussion_locked": false });
    let replay = Replay::new([
        listed(unlocked.clone()),
        answered(200, unlocked),
        answered(200, json!({})),
        answered(200, json!({})),
        listed(json!({})),
    ]);
    let written = write_one(&replay, update(issue(), &["body", "state", "locked"]))
        .await
        .unwrap();
    assert_eq!(replay.sent(), [LIST, PUT, PUT, PUT, LIST]);
    assert_eq!(replay.form(1), pairs(&[("description", "On Tuesdays.")]));
    assert_eq!(replay.form(2), pairs(&[("state_event", "reopen")]));
    assert_eq!(replay.form(3), pairs(&[("discussion_locked", "true")]));
    assert!(written.degraded.is_empty() && written.dropped.is_empty());
}

/// ENG-57, GL-24: a lock the mask doesn't name is no one's to put back once a command stopped
/// the reopen: it is lifted only after the texts were written with none found in them.
#[tokio::test]
async fn a_lock_the_mask_does_not_name_outlives_a_command() {
    let closed = json!({ "state": "closed" });
    let replay = Replay::new([
        listed(closed.clone()),
        answered(200, closed.clone()),
        answered(200, json!({})),
        answered(200, json!({})),
        answered(200, json!({})),
        listed(json!({})),
    ]);
    let written = write_one(&replay, update(issue(), &["body", "state"]))
        .await
        .unwrap();
    assert_eq!(replay.sent(), [LIST, PUT, PUT, PUT, PUT, LIST]);
    assert_eq!(replay.form(1), pairs(&[("description", "On Tuesdays.")]));
    assert_eq!(replay.form(2), pairs(&[("discussion_locked", "false")]));
    assert_eq!(replay.form(3), pairs(&[("state_event", "reopen")]));
    assert_eq!(replay.form(4), pairs(&[("discussion_locked", "true")]));
    assert!(written.degraded.is_empty() && written.dropped.is_empty());

    let ran = json!({ "state": "closed", "description": "On" });
    let replay = Replay::new([listed(closed), answered(200, ran.clone()), listed(ran)]);
    let written = write_one(&replay, update(issue(), &["body", "state"]))
        .await
        .unwrap();
    assert_eq!(written.failed_escapes, ["body"]);
    assert_eq!(replay.form(1), pairs(&[("description", "On Tuesdays.")]));
    assert_eq!(replay.sent(), [LIST, PUT, LIST]);
}

#[tokio::test]
async fn an_issue_that_cannot_be_reopened_is_locked_again() {
    let closed = json!({ "state": "closed" });
    let replay = Replay::new([
        listed(closed.clone()),
        answered(200, closed.clone()),
        respond(403, json!({})),
        answered(200, closed),
    ]);
    let outcome = write_one(&replay, update(issue(), &["state", "locked"])).await;
    assert_eq!(outcome, Err(Outcome::refused("a permission")));
    assert_eq!(replay.form(3), pairs(&[("discussion_locked", "true")]));
}

#[tokio::test]
async fn a_stub_is_closed_and_locked_with_no_label_and_no_milestone() {
    let stub =
        json!({ "title": "Deleted at the source", "state": "closed", "description": "Gone." });
    let before = json!({ "labels": [{ "id": 7, "name": "bug" }], "milestone": { "id": 3 } });
    let replay = Replay::new([listed(before), answered(200, stub.clone()), listed(stub)]);
    let issue = ReplicaIssue {
        title: "Deleted at the source".into(),
        body: "Gone.\n".into(),
        state: IssueState::Closed,
        ..issue()
    };
    let written = write_one(&replay, update(issue, &EVERY)).await.unwrap();
    assert_eq!(
        replay.form(1),
        pairs(&[
            ("title", "Deleted at the source"),
            ("description", "Gone."),
            ("milestone_id", "0"),
            ("labels", ""),
            ("state_event", "close"),
            ("discussion_locked", "true"),
        ])
    );
    assert!(written.degraded.is_empty() && written.failed_escapes.is_empty());
}

#[tokio::test]
async fn labels_are_written_by_the_names_their_copies_have_now() {
    let label = |id: u64, name: &str| {
        let of_project = json!({
            "id": id,
            "name": name,
            "color": "#c5def5",
            "is_project_label": true,
        });
        respond(200, of_project)
    };
    let held = json!({
        "labels": [{ "id": 12, "name": "a & b" }, { "id": 7, "name": "bug" }],
        "milestone": { "id": 3, "iid": 1 },
    });
    let labelled = ReplicaIssue {
        labels: vec!["12".into(), "7".into()],
        milestone: Some("3".into()),
        ..issue()
    };
    let replay = Replay::new([
        label(12, "a & b"),
        label(7, "bug"),
        answered(201, json!({})),
        listed(held),
    ]);
    let written = write_one(&replay, create(labelled.clone(), &EVERY))
        .await
        .unwrap();
    assert_eq!(replay.sent()[0], "GET /projects/17/labels/12");
    assert_eq!(replay.body(2)["labels"], json!(["a & b", "bug"]));
    assert_eq!(replay.body(2)["milestone_id"], 3);
    assert!(written.degraded.is_empty());

    // One gone, and one whose id another label's title is, are left out.
    let replay = Replay::new([
        listed(json!({})),
        not_found(),
        label(99, "7"),
        answered(200, json!({})),
        listed(json!({ "milestone": { "id": 3 } })),
    ]);
    let written = write_one(&replay, update(labelled, &["labels", "milestone"]))
        .await
        .unwrap();
    let cleared = pairs(&[("milestone_id", "3"), ("labels", "")]);
    assert_eq!(replay.form(3), cleared);
    assert_eq!(written.degraded, ["labels"]);
}

/// NEU-21: GitLab takes the lines it ran out of the text it answers.
#[tokio::test]
async fn a_body_answered_otherwise_is_a_failed_escape() {
    let ran = json!({ "description": "On", "state": "closed", "labels": [{ "id": 7 }] });
    let replay = Replay::new([answered(201, ran.clone()), listed(ran.clone())]);
    let written = write_one(&replay, create(issue(), &EVERY)).await.unwrap();
    assert_eq!(written.failed_escapes, ["body"]);
    // What the command changed is no field GitLab can't hold.
    assert_eq!((written.degraded, written.dropped), (vec![], vec![]));

    let replay = Replay::new([answered(201, ran.clone()), respond(500, json!({}))]);
    let written = write_one(&replay, create(issue(), &EVERY)).await.unwrap();
    assert!(written.unfinished.is_some());
    assert_eq!(written.failed_escapes, ["body"]);

    let replay = Replay::new([listed(json!({})), answered(200, ran.clone()), listed(ran)]);
    let written = write_one(&replay, update(issue(), &["body"]))
        .await
        .unwrap();
    assert_eq!(written.failed_escapes, ["body"]);

    // Nothing is written after it (NEU-21), no close, no reopen and no lock, and a read back
    // that fails doesn't hide it.
    let closed = json!({ "description": "On", "state": "closed", "discussion_locked": true });
    let closing = ReplicaIssue {
        state: IssueState::Closed,
        ..issue()
    };
    let open = json!({ "description": "On" });
    let fields = ["title", "body", "state", "locked"];
    for (before, item) in [
        (vec![answered(201, open.clone())], create(closing, &fields)),
        (
            vec![listed(closed.clone()), answered(200, closed.clone())],
            update(issue(), &fields),
        ),
    ] {
        let writes = before.len();
        let read = before.into_iter().chain([respond(403, json!({}))]);
        let replay = Replay::new(read);
        let written = write_one(&replay, item).await.unwrap();
        assert_eq!(written.failed_escapes, ["body"]);
        assert_eq!(written.unfinished, Some(Outcome::refused("a permission")));
        assert_eq!((written.copy, written.fingerprint), (Some(copy()), None));
        let requests = replay.requests.lock().unwrap();
        let methods = requests[writes..].iter().map(Request::method);
        assert_eq!(methods.collect::<Vec<_>>(), [http::Method::GET]);
    }

    // The `\r` and the spaces at the end it takes out of any body are no command.
    let replay = Replay::new([answered(201, json!({})), listed(json!({}))]);
    let spaced = ReplicaIssue {
        body: "On Tuesdays.\r\n \n".into(),
        ..issue()
    };
    let written = write_one(&replay, create(spaced, &EVERY)).await.unwrap();
    assert!(written.failed_escapes.is_empty() && written.degraded.is_empty());
}

fn read(copy: CopyKey) -> ReadCopy {
    ReadCopy {
        kind: ObjectKind::Issue,
        replica: widgets(),
        copy: Some(copy),
        parent: None,
    }
}

#[tokio::test]
async fn a_copy_read_back_matches_its_written_fingerprint() {
    let held = json!({ "labels": [{ "id": 12 }, { "id": 7 }], "milestone": { "id": 3 } });
    let replay = Replay::new([answered(200, json!({})), listed(held.clone())]);
    let labelled = ReplicaIssue {
        labels: vec!["12".into(), "7".into()],
        milestone: Some("3".into()),
        ..issue()
    };
    let fields = ["title", "body", "state", "locked"];
    let written = write_one(&replay, create(labelled.clone(), &fields))
        .await
        .unwrap();
    let replay = Replay::new([listed(held)]);
    let read = gitlab(&replay).read_copy(read(copy())).await.unwrap();
    assert_eq!(replay.sent(), [LIST]);
    let fields = mask(&fields);
    let ReplicaObject::Issue(stored) = read else {
        panic!("an issue is read");
    };
    let fingerprint = FieldMask::new(&fields).fingerprint(&stored);
    assert_eq!(written.fingerprint, Some(fingerprint));
    assert_eq!(
        (&stored.labels, &stored.milestone),
        (&labelled.labels, &labelled.milestone)
    );
    assert_eq!(stored.number, Some(5));
}

/// GL-41: GitLab answers `404` for a project it has lost sight of too, and an empty listing
/// for an issue that is gone. Another issue may hold the number of a deleted one.
#[tokio::test]
async fn an_issue_that_is_gone_is_told_from_a_replica_that_is_lost() {
    let none = || respond(200, json!([]));
    let another = || listed(json!({ "id": 999 }));
    let gone = [
        (vec![none(), project(json!({}))], Outcome::NotFound),
        (vec![another(), project(json!({}))], Outcome::NotFound),
        (vec![not_found(), not_found()], Outcome::NoAccess),
        (vec![not_found(), respond(429, json!({}))], {
            Outcome::RateLimited { retry_after: None }
        }),
    ];
    for (answers, expected) in gone {
        let replay = Replay::new(answers);
        let outcome = gitlab(&replay).read_copy(read(copy())).await;
        assert_eq!(outcome, Err(expected));
        assert_eq!(replay.sent()[1], "GET /projects/17");
    }
    // Nothing is written over it.
    let replay = Replay::new([another(), project(json!({}))]);
    let outcome = write_one(&replay, update(issue(), &EVERY)).await;
    assert_eq!(outcome, Err(Outcome::NotFound));
    assert_eq!(replay.sent().len(), 2);
}

#[tokio::test]
async fn an_item_that_misses_what_it_needs_sends_nothing() {
    let unnamed = WriteItem {
        copy: Some(CopyKey {
            number: None,
            ..copy()
        }),
        ..update(issue(), &EVERY)
    };
    let replay = Replay::default();
    let outcome = write_one(&replay, unnamed).await;
    assert!(matches!(outcome, Err(Outcome::ProtocolError { .. })));
    let untitled = write_one(&replay, create(issue(), &["body"])).await;
    let field = Some("title".to_string());
    assert_eq!(untitled, Err(Outcome::Validation { field }));
    assert!(replay.sent().is_empty());
}
