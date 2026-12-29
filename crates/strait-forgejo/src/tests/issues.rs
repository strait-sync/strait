// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Issue writes (FJ-20 to FJ-23, FJ-35): created and updated through REST, locked with a
//! second call, the fields outside the mask left alone, their result always from a re-read.

use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{IssueState, LockReason};
use strait_sdk::protocol::{CopyKey, ReplicaIssue, TextUnit};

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

fn issue(title: &str, state: IssueState) -> ReplicaIssue {
    ReplicaIssue {
        labels: Vec::new(),
        milestone: None,
        title: title.into(),
        body: "<!-- strait:attribution -->\\nbody".into(),
        state,
        locked: false,
        lock_reason: None,
        number: None,
        created_at: None,
    }
}

/// The same issue, locked with `reason`.
fn locked(mut issue: ReplicaIssue, reason: Option<LockReason>) -> ReplicaIssue {
    issue.locked = true;
    issue.lock_reason = reason;
    issue
}

/// The reason Forgejo is sent for a replica issue with none.
const SIGNPOST: &str = "Replica: comment on the source";

/// Every field of an issue the connector writes.
fn full_mask() -> Vec<String> {
    ["title", "body", "state", "locked"]
        .map(String::from)
        .to_vec()
}

fn create_issue(issue: ReplicaIssue) -> WriteItem {
    WriteItem {
        action: Action::Create,
        replica: Some(replica()),
        copy: None,
        parent: None,
        object: ReplicaObject::Issue(issue),
        mask: full_mask(),
    }
}

fn update_issue(issue: ReplicaIssue, mask: Vec<String>) -> WriteItem {
    WriteItem {
        action: Action::Update,
        replica: Some(replica()),
        copy: Some(CopyKey {
            key: "301".into(),
            number: Some(4),
        }),
        parent: None,
        object: ReplicaObject::Issue(issue),
        mask,
    }
}

/// The issue as [`issue_json`] answers it, locked or not.
fn with_lock(mut json: serde_json::Value, locked: bool) -> serde_json::Value {
    json["is_locked"] = locked.into();
    json
}

/// A lock or unlock call's answer: `204`, no body.
fn no_content() -> Response<Bytes> {
    Response::builder()
        .status(StatusCode::NO_CONTENT)
        .body(Bytes::new())
        .unwrap()
}

/// An issue as Forgejo returns it, trimmed to the fields that matter here.
fn issue_json(id: i64, number: i64, title: &str, state: &str, date: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "number": number,
        "title": title,
        "body": "<!-- strait:attribution -->\\nbody",
        "state": state,
        "is_locked": false,
        "created_at": date,
        "updated_at": date,
    })
}

/// The fields a JSON option sets: forgejo-api writes `null` for the others, which Forgejo
/// reads as unchanged.
fn set_fields(body: &serde_json::Value) -> usize {
    body.as_object()
        .unwrap()
        .values()
        .filter(|value| !value.is_null())
        .count()
}

const EPOCH: &str = "1970-01-01T00:00:00Z";
const NOW: &str = "2026-12-13T10:00:00Z";

#[tokio::test]
async fn an_issue_is_created_then_re_read_for_its_key_number_and_fingerprint() {
    let replay = Replay::new([
        // The create response's dates are the Unix epoch, and its title isn't what was
        // stored: none of it is trusted.
        respond(
            StatusCode::CREATED,
            issue_json(301, 4, "not what was stored", "open", EPOCH),
        ),
        respond(
            StatusCode::OK,
            issue_json(301, 4, "Widgets break", "closed", NOW),
        ),
    ]);
    let written = forgejo(&replay)
        .write(vec![create_issue(issue(
            "Widgets break",
            IssueState::Closed,
        ))])
        .await
        .remove(0)
        .unwrap();

    let create = replay.request(0);
    assert_eq!(create.method(), "POST");
    assert_eq!(
        create.uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets/issues"
    );
    let body: serde_json::Value = serde_json::from_slice(create.body()).unwrap();
    assert_eq!(body["title"], "Widgets break");
    assert_eq!(body["body"], "<!-- strait:attribution -->\\nbody");
    // A closed issue is created closed, with no reason: Forgejo holds none (FJ-23).
    assert_eq!(body["closed"], true);
    assert_eq!(set_fields(&body), 3, "{body}");

    let reread = replay.request(1);
    assert_eq!(reread.method(), "GET");
    assert_eq!(
        reread.uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets/issues/4"
    );

    assert_eq!(written.key, replica());
    assert_eq!(
        written.copy,
        Some(CopyKey {
            key: "301".into(),
            number: Some(4),
        })
    );
    // Stored as sent: nothing dropped or changed.
    assert!(written.degraded.is_empty(), "{:?}", written.degraded);
    // The fingerprint is of the re-read, not of the create response, over the mask.
    assert_eq!(
        written.fingerprint.as_deref(),
        Some(
            FieldMask::new(&full_mask())
                .fingerprint(&issue("Widgets break", IssueState::Closed))
                .as_str()
        )
    );
}

#[tokio::test]
async fn an_issue_update_patches_title_body_and_state_then_re_reads() {
    let replay = Replay::new([
        respond(
            StatusCode::CREATED,
            issue_json(301, 4, "New", "open", EPOCH),
        ),
        respond(StatusCode::OK, issue_json(301, 4, "New", "open", NOW)),
    ]);
    let written = forgejo(&replay)
        .write(vec![update_issue(
            issue("New", IssueState::Open),
            full_mask(),
        )])
        .await
        .remove(0)
        .unwrap();

    let edit = replay.request(0);
    assert_eq!(edit.method(), "PATCH");
    assert_eq!(
        edit.uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets/issues/4"
    );
    let body: serde_json::Value = serde_json::from_slice(edit.body()).unwrap();
    assert_eq!(body["title"], "New");
    assert_eq!(body["state"], "open");
    assert_eq!(set_fields(&body), 3, "{body}");
    assert_eq!(replay.request(1).method(), "GET");
    assert_eq!(written.copy.unwrap().number, Some(4));
}

#[tokio::test]
async fn an_update_without_a_copy_number_is_refused_before_any_call() {
    let replay = Replay::new([]);
    let outcome = forgejo(&replay)
        .write(vec![WriteItem {
            action: Action::Update,
            replica: Some(replica()),
            copy: None,
            parent: None,
            object: ReplicaObject::Issue(issue("New", IssueState::Open)),
            mask: full_mask(),
        }])
        .await
        .remove(0)
        .unwrap_err();
    assert!(matches!(outcome, Outcome::ProtocolError { .. }));
    assert!(replay.requests.lock().unwrap().is_empty());
}

/// An update whose re-read fails fails the write: the copy exists either way, and the
/// next pass updates it again.
#[tokio::test]
async fn a_failed_re_read_fails_an_update() {
    let replay = Replay::new([
        respond(
            StatusCode::OK,
            with_lock(issue_json(301, 4, "A", "open", NOW), false),
        ),
        respond(StatusCode::NOT_FOUND, serde_json::json!({})),
    ]);
    let outcome = forgejo(&replay)
        .write(vec![update_issue(
            issue("A", IssueState::Open),
            full_mask(),
        )])
        .await
        .remove(0)
        .unwrap_err();
    assert_eq!(outcome, Outcome::NotFound);
}

#[tokio::test]
async fn the_probe_reports_forgejos_title_limit() {
    let replay = probed([
        respond(StatusCode::OK, user_json(7, "strait")),
        respond(
            StatusCode::OK,
            serde_json::json!({ "id": 11, "name": "replicas", "username": "replicas" }),
        ),
        respond(StatusCode::OK, serde_json::json!({ "is_owner": true })),
    ]);
    let probe = forgejo(&replay)
        .probe(&namespace(NamespaceKind::Organization, "replicas"))
        .await
        .unwrap();
    let limit = probe.title_limit.unwrap();
    assert_eq!((limit.max.get(), limit.unit), (255, TextUnit::Bytes));
}

#[tokio::test]
async fn a_field_forgejo_stored_otherwise_than_sent_is_reported() {
    let replay = Replay::new([
        respond(StatusCode::CREATED, issue_json(301, 4, "A", "open", EPOCH)),
        // Created open although sent closed.
        respond(StatusCode::OK, issue_json(301, 4, "A", "open", NOW)),
    ]);
    let written = forgejo(&replay)
        .write(vec![create_issue(issue("A", IssueState::Closed))])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(written.degraded, ["state"]);
}

#[tokio::test]
async fn a_created_issue_is_locked_with_a_second_call_giving_its_reason() {
    let replay = Replay::new([
        respond(StatusCode::CREATED, issue_json(301, 4, "A", "open", EPOCH)),
        no_content(),
        respond(
            StatusCode::OK,
            with_lock(issue_json(301, 4, "A", "open", NOW), true),
        ),
    ]);
    let sent = locked(issue("A", IssueState::Open), None);
    let written = forgejo(&replay)
        .write(vec![create_issue(sent.clone())])
        .await
        .remove(0)
        .unwrap();

    // The create can't lock: a second call does, with the reason Forgejo requires (FJ-22).
    let create: serde_json::Value = serde_json::from_slice(replay.request(0).body()).unwrap();
    assert!(create.get("is_locked").is_none_or(|value| value.is_null()));
    let lock = replay.request(1);
    assert_eq!(lock.method(), "PUT");
    assert_eq!(
        lock.uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets/issues/4/lock"
    );
    let body: serde_json::Value = serde_json::from_slice(lock.body()).unwrap();
    assert_eq!(body, serde_json::json!({ "reason": SIGNPOST }));
    assert_eq!(replay.request(2).method(), "GET");

    assert!(written.degraded.is_empty(), "{:?}", written.degraded);
    // The reason is never part of the fingerprint: Forgejo shows it only in a timeline
    // comment, so it is never compared (FJ-22).
    let mut other_reason = sent.clone();
    other_reason.lock_reason = Some(LockReason::Spam);
    assert_eq!(
        written.fingerprint,
        Some(FieldMask::new(&full_mask()).fingerprint(&other_reason))
    );
}

/// ENG-83: once Forgejo took the create, the copy is reported whatever a later call of the
/// item meets, so that it is never created again: its lock or its re-read failing leaves
/// the item unfinished, with no written fingerprint, for the next pass to update.
#[tokio::test]
async fn a_create_whose_lock_or_re_read_fails_still_names_its_copy() {
    let sent = locked(issue("A", IssueState::Open), None);
    // The lock call fails: the transport has no answer, `unavailable`.
    let lock_fails = Replay::new([respond(
        StatusCode::CREATED,
        issue_json(301, 4, "A", "open", EPOCH),
    )]);
    // The lock lands, and the re-read fails.
    let re_read_fails = Replay::new([
        respond(StatusCode::CREATED, issue_json(301, 4, "A", "open", EPOCH)),
        no_content(),
    ]);
    for replay in [lock_fails, re_read_fails] {
        let written = forgejo(&replay)
            .write(vec![create_issue(sent.clone())])
            .await
            .remove(0)
            .unwrap();
        assert_eq!(
            written.copy,
            Some(CopyKey {
                key: "301".into(),
                number: Some(4)
            })
        );
        assert_eq!(written.fingerprint, None);
        assert_eq!(written.unfinished, Some(Outcome::Unavailable));
    }

    // A create Forgejo refused created nothing: that is the item's outcome.
    let refused = Replay::new([respond(
        StatusCode::UNPROCESSABLE_ENTITY,
        serde_json::json!({}),
    )]);
    let outcome = forgejo(&refused)
        .write(vec![create_issue(sent.clone())])
        .await
        .remove(0)
        .unwrap_err();
    assert!(matches!(outcome, Outcome::Validation { .. }), "{outcome:?}");
}

/// With the lock protection off, the source's reason is sent in GitHub's words (FJ-22).
#[tokio::test]
async fn a_lock_gives_githubs_words_for_the_sources_reason() {
    for (reason, words) in [
        (LockReason::OffTopic, "off-topic"),
        (LockReason::TooHeated, "too heated"),
        (LockReason::Resolved, "resolved"),
        (LockReason::Spam, "spam"),
    ] {
        let replay = Replay::new([
            respond(StatusCode::CREATED, issue_json(301, 4, "A", "open", EPOCH)),
            no_content(),
            respond(
                StatusCode::OK,
                with_lock(issue_json(301, 4, "A", "open", NOW), true),
            ),
        ]);
        forgejo(&replay)
            .write(vec![create_issue(locked(
                issue("A", IssueState::Open),
                Some(reason),
            ))])
            .await
            .remove(0)
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(replay.request(1).body()).unwrap();
        assert_eq!(body, serde_json::json!({ "reason": words }));
    }
}

#[tokio::test]
async fn an_unlocked_copy_is_created_with_no_lock_call() {
    let replay = Replay::new([
        respond(StatusCode::CREATED, issue_json(301, 4, "A", "open", EPOCH)),
        respond(StatusCode::OK, issue_json(301, 4, "A", "open", NOW)),
    ]);
    forgejo(&replay)
        .write(vec![create_issue(issue("A", IssueState::Open))])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(replay.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_locked_copy_is_never_locked_again_to_change_its_reason() {
    let replay = Replay::new([
        respond(
            StatusCode::CREATED,
            with_lock(issue_json(301, 4, "A", "open", EPOCH), true),
        ),
        respond(
            StatusCode::OK,
            with_lock(issue_json(301, 4, "A", "open", NOW), true),
        ),
    ]);
    let written = forgejo(&replay)
        .write(vec![update_issue(
            locked(issue("A", IssueState::Open), Some(LockReason::TooHeated)),
            full_mask(),
        )])
        .await
        .remove(0)
        .unwrap();
    let requests = replay.requests.lock().unwrap();
    let methods: Vec<_> = requests
        .iter()
        .map(|request| request.method().as_str())
        .collect();
    assert_eq!(methods, ["PATCH", "GET"]);
    assert!(written.degraded.is_empty(), "{:?}", written.degraded);
}

#[tokio::test]
async fn an_update_locks_an_unlocked_copy_and_unlocks_one_the_source_unlocked() {
    let replay = Replay::new([
        respond(StatusCode::CREATED, issue_json(301, 4, "A", "open", EPOCH)),
        no_content(),
        respond(
            StatusCode::OK,
            with_lock(issue_json(301, 4, "A", "open", NOW), true),
        ),
    ]);
    forgejo(&replay)
        .write(vec![update_issue(
            locked(issue("A", IssueState::Open), None),
            full_mask(),
        )])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(replay.request(1).method(), "PUT");

    let replay = Replay::new([
        respond(
            StatusCode::CREATED,
            with_lock(issue_json(301, 4, "A", "open", EPOCH), true),
        ),
        no_content(),
        respond(StatusCode::OK, issue_json(301, 4, "A", "open", NOW)),
    ]);
    let written = forgejo(&replay)
        .write(vec![update_issue(
            issue("A", IssueState::Open),
            full_mask(),
        )])
        .await
        .remove(0)
        .unwrap();
    let unlock = replay.request(1);
    assert_eq!(unlock.method(), "DELETE");
    assert_eq!(
        unlock.uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets/issues/4/lock"
    );
    assert!(written.degraded.is_empty(), "{:?}", written.degraded);
}

#[tokio::test]
async fn a_field_outside_the_mask_is_left_alone() {
    let replay = Replay::new([
        respond(
            StatusCode::CREATED,
            with_lock(issue_json(301, 4, "New", "open", EPOCH), true),
        ),
        respond(
            StatusCode::OK,
            with_lock(issue_json(301, 4, "New", "closed", NOW), true),
        ),
    ]);
    let mask = vec!["title".to_string()];
    // Neither the state nor the lock is in the mask: a copy closed and locked stays so.
    let written = forgejo(&replay)
        .write(vec![update_issue(
            issue("New", IssueState::Open),
            mask.clone(),
        )])
        .await
        .remove(0)
        .unwrap();
    let edit: serde_json::Value = serde_json::from_slice(replay.request(0).body()).unwrap();
    assert_eq!(edit["title"], "New");
    assert_eq!(set_fields(&edit), 1, "{edit}");
    assert_eq!(replay.requests.lock().unwrap().len(), 2);
    // The fingerprint and the fields stored otherwise cover the mask alone.
    assert!(written.degraded.is_empty(), "{:?}", written.degraded);
    assert_eq!(
        written.fingerprint,
        Some(FieldMask::new(&mask).fingerprint(&issue("New", IssueState::Open)))
    );
}

#[tokio::test]
async fn a_lock_forgejo_didnt_keep_is_reported() {
    let replay = Replay::new([
        respond(StatusCode::CREATED, issue_json(301, 4, "A", "open", EPOCH)),
        no_content(),
        respond(StatusCode::OK, issue_json(301, 4, "A", "open", NOW)),
    ]);
    let written = forgejo(&replay)
        .write(vec![create_issue(locked(
            issue("A", IssueState::Open),
            None,
        ))])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(written.degraded, ["locked"]);
}

/// An issue's labels and milestone in the mask, as the engine sends them once their copies
/// exist.
fn labelled(mut issue: ReplicaIssue, labels: &[&str], milestone: Option<&str>) -> ReplicaIssue {
    issue.labels = labels.iter().map(|label| label.to_string()).collect();
    issue.milestone = milestone.map(String::from);
    issue
}

/// Every field of an issue the connector writes, its labels and milestone included.
fn with_collections() -> Vec<String> {
    let mut mask = full_mask();
    mask.extend(["labels".to_string(), "milestone".to_string()]);
    mask
}

/// The issue as [`issue_json`] answers it, carrying these labels and milestone.
fn carrying(
    mut json: serde_json::Value,
    labels: &[i64],
    milestone: Option<i64>,
) -> serde_json::Value {
    json["labels"] = labels
        .iter()
        .map(|id| serde_json::json!({ "id": id, "name": format!("label {id}"), "color": "ededed" }))
        .collect();
    json["milestone"] = match milestone {
        Some(id) => serde_json::json!({ "id": id, "title": "v1.0", "state": "open" }),
        None => serde_json::Value::Null,
    };
    json
}

/// FJ-23: an issue is created carrying its labels and milestone natively, by their copies'
/// ids, and they are read back from the issue.
#[tokio::test]
async fn an_issue_is_created_with_its_labels_and_milestone_by_id() {
    let mask = with_collections();
    let sent = labelled(issue("A", IssueState::Open), &["11", "12"], Some("21"));
    let replay = Replay::new([
        respond(
            StatusCode::CREATED,
            carrying(issue_json(301, 4, "A", "open", EPOCH), &[11, 12], Some(21)),
        ),
        respond(
            StatusCode::OK,
            carrying(issue_json(301, 4, "A", "open", NOW), &[12, 11], Some(21)),
        ),
    ]);
    let written = forgejo(&replay)
        .write(vec![WriteItem {
            mask: mask.clone(),
            ..create_issue(sent.clone())
        }])
        .await
        .remove(0)
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(replay.request(0).body()).unwrap();
    assert_eq!(body["labels"], serde_json::json!([11, 12]));
    assert_eq!(body["milestone"], 21);
    // Read back in Forgejo's order, held sorted: stored as sent.
    assert!(written.degraded.is_empty(), "{:?}", written.degraded);
    assert_eq!(
        written.fingerprint.as_deref(),
        Some(FieldMask::new(&mask).fingerprint(&sent).as_str())
    );
}

/// FJ-23: an update replaces the labels, all of them, by id, when the edit's answer carries
/// others, and clears the milestone with `0`.
#[tokio::test]
async fn an_update_replaces_the_labels_and_clears_the_milestone() {
    let mask = with_collections();
    let sent = labelled(issue("A", IssueState::Open), &["12"], None);
    let replay = Replay::new([
        respond(
            StatusCode::CREATED,
            carrying(issue_json(301, 4, "A", "open", NOW), &[11], None),
        ),
        respond(StatusCode::OK, serde_json::json!([])),
        respond(
            StatusCode::OK,
            carrying(issue_json(301, 4, "A", "open", NOW), &[12], None),
        ),
    ]);
    let written = forgejo(&replay)
        .write(vec![update_issue(sent.clone(), mask.clone())])
        .await
        .remove(0)
        .unwrap();
    let edit: serde_json::Value = serde_json::from_slice(replay.request(0).body()).unwrap();
    assert_eq!(edit["milestone"], 0);
    let replace = replay.request(1);
    assert_eq!(replace.method(), "PUT");
    assert_eq!(
        replace.uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets/issues/4/labels"
    );
    let body: serde_json::Value = serde_json::from_slice(replace.body()).unwrap();
    assert_eq!(body["labels"], serde_json::json!([12]));
    assert!(written.degraded.is_empty(), "{:?}", written.degraded);
}

/// Labels the edit's answer already carries take no call of their own.
#[tokio::test]
async fn labels_already_carried_are_not_replaced() {
    let mask = with_collections();
    let sent = labelled(issue("A", IssueState::Open), &["11"], Some("21"));
    let replay = Replay::new([
        respond(
            StatusCode::OK,
            carrying(issue_json(301, 4, "A", "open", NOW), &[11], Some(21)),
        ),
        respond(
            StatusCode::OK,
            carrying(issue_json(301, 4, "A", "open", NOW), &[11], Some(21)),
        ),
    ]);
    forgejo(&replay)
        .write(vec![update_issue(sent, mask)])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(replay.request(1).method(), "GET");
    assert_eq!(replay.requests.lock().unwrap().len(), 2);
}

/// FJ-25, FJ-A4 (part): a stub written over a copy closes and locks it, replaces its title and
/// body, and clears its labels and its milestone.
#[tokio::test]
async fn a_stub_closes_and_locks_the_copy_and_clears_its_labels_and_milestone() {
    let mask = with_collections();
    let sent = locked(issue("Deleted at the source", IssueState::Closed), None);
    let stored = |labels: &[i64], locked| {
        let json = issue_json(301, 4, "Deleted at the source", "closed", NOW);
        respond(
            StatusCode::OK,
            with_lock(carrying(json, labels, None), locked),
        )
    };
    let replay = Replay::new([
        stored(&[11, 12], false),
        respond(StatusCode::OK, serde_json::json!([])),
        no_content(),
        stored(&[], true),
    ]);
    let written = forgejo(&replay)
        .write(vec![update_issue(sent, mask)])
        .await
        .remove(0)
        .unwrap();
    let body = |call| -> serde_json::Value {
        serde_json::from_slice(replay.request(call).body()).unwrap()
    };
    let calls: Vec<_> = (0..3)
        .map(|call| {
            let request = replay.request(call);
            let path = request.uri().path().to_string();
            let path = path.strip_prefix("/api/v1/repos/replicas/widgets").unwrap();
            format!("{} {path}", request.method())
        })
        .collect();
    assert_eq!(
        calls,
        [
            "PATCH /issues/4",
            "PUT /issues/4/labels",
            "PUT /issues/4/lock"
        ]
    );
    let edit = body(0);
    assert_eq!(
        (&edit["title"], &edit["state"], &edit["milestone"]),
        (&"Deleted at the source".into(), &"closed".into(), &0.into())
    );
    assert!(edit["body"].as_str().unwrap().ends_with("body"));
    assert_eq!(body(1)["labels"], serde_json::json!([]));
    assert!(written.degraded.is_empty(), "{:?}", written.degraded);
}
