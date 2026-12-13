// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Issue writes (FJ-20 to FJ-23, FJ-35): created and updated through REST, their result
//! always from a re-read.

use strait_sdk::model::IssueState;
use strait_sdk::protocol::{CopyKey, ReplicaIssue};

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
        title: title.into(),
        body: "<!-- strait:attribution -->\\nbody".into(),
        state,
    }
}

fn create_issue(issue: ReplicaIssue) -> WriteItem {
    WriteItem {
        action: Action::Create,
        replica: Some(replica()),
        copy: None,
        object: ReplicaObject::Issue(issue),
    }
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
    // The fingerprint is of the re-read, not of the create response.
    assert_eq!(
        written.fingerprint.as_deref(),
        Some(strait_sdk::fingerprint::of(&issue("Widgets break", IssueState::Closed)).as_str())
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
        .write(vec![WriteItem {
            action: Action::Update,
            replica: Some(replica()),
            copy: Some(CopyKey {
                key: "301".into(),
                number: Some(4),
            }),
            object: ReplicaObject::Issue(issue("New", IssueState::Open)),
        }])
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
            object: ReplicaObject::Issue(issue("New", IssueState::Open)),
        }])
        .await
        .remove(0)
        .unwrap_err();
    assert!(matches!(outcome, Outcome::ProtocolError { .. }));
    assert!(replay.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_failed_re_read_fails_the_write() {
    let replay = Replay::new([
        respond(StatusCode::CREATED, issue_json(301, 4, "A", "open", EPOCH)),
        respond(StatusCode::NOT_FOUND, serde_json::json!({})),
    ]);
    let outcome = forgejo(&replay)
        .write(vec![create_issue(issue("A", IssueState::Open))])
        .await
        .remove(0)
        .unwrap_err();
    assert_eq!(outcome, Outcome::NotFound);
}

#[tokio::test]
async fn the_probe_reports_forgejos_title_limit() {
    let replay = Replay::new([
        respond(StatusCode::OK, user_json(7, "strait")),
        respond(
            StatusCode::OK,
            serde_json::json!({ "id": 11, "name": "replicas", "username": "replicas" }),
        ),
    ]);
    let probe = forgejo(&replay)
        .probe(&namespace(NamespaceKind::Organization, "replicas"))
        .await
        .unwrap();
    assert_eq!(probe.title_limit.map(|limit| limit.get()), Some(255));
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
