// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! FJ-34, FJ-A7 (part): what carries a label or a milestone, issues and pull requests, in
//! every state.

use std::collections::BTreeMap;

use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{Carrier, CarrierKind, Carriers, CarriersFound, CopyKey};

use super::*;

fn carriers(kind: ObjectKind, key: &str) -> Carriers {
    Carriers {
        kind,
        replica: ReplicaKey {
            key: "17".into(),
            path: RepositoryPath {
                owner: "replicas".into(),
                name: "widgets".into(),
            },
        },
        copy: CopyKey {
            key: key.into(),
            number: None,
        },
    }
}

fn label(id: i64, name: &str) -> serde_json::Value {
    serde_json::json!({ "id": id, "name": name, "color": "c5def5", "description": "" })
}

fn milestone(id: i64, title: &str) -> serde_json::Value {
    serde_json::json!({ "id": id, "title": title, "description": "", "state": "open" })
}

/// An issue as the listing holds one, carrying the label 11 and the milestone 21.
fn issue(id: i64, number: i64) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "number": number,
        "title": "Rotor drifts",
        "body": "",
        "state": "open",
        "is_locked": false,
        "labels": [label(12, "bug"), label(11, "area/ui")],
        "milestone": milestone(21, "1.0"),
        "pull_request": null,
    })
}

fn pull_request(id: i64, number: i64) -> serde_json::Value {
    let mut pull = issue(id, number);
    pull["state"] = "closed".into();
    pull["pull_request"] = serde_json::json!({ "merged": true, "draft": false });
    pull
}

fn page(issues: &[serde_json::Value]) -> Response<Bytes> {
    respond(StatusCode::OK, serde_json::Value::from(issues.to_vec()))
}

fn carrier(kind: CarrierKind, key: &str, number: u64) -> Carrier {
    Carrier {
        kind,
        object: CopyKey {
            key: key.into(),
            number: Some(number),
        },
    }
}

/// The query a request sent, once its path is the issue listing's.
fn listed(replay: &Replay, index: usize) -> BTreeMap<String, String> {
    let request = replay.request(index);
    let url = Url::parse(&request.uri().to_string()).unwrap();
    assert_eq!(request.method(), "GET");
    assert_eq!(url.path(), "/api/v1/repos/replicas/widgets/issues");
    url.query_pairs().into_owned().collect()
}

#[tokio::test]
async fn what_carries_a_label_is_listed_in_every_state_page_after_page() {
    let replay = Replay::new([
        respond(StatusCode::OK, label(11, "area/ui")),
        page(&[issue(900, 4), pull_request(901, 5)]),
        page(&[issue(902, 6)]),
        page(&[]),
    ]);
    let found = forgejo(&replay)
        .carriers(carriers(ObjectKind::Label, "11"))
        .await
        .unwrap();
    assert_eq!(
        found,
        CarriersFound {
            carriers: vec![
                carrier(CarrierKind::Issue, "900", 4),
                carrier(CarrierKind::ChangeRequest, "901", 5),
                carrier(CarrierKind::Issue, "902", 6),
            ],
        }
    );

    let first = replay.request(0);
    assert_eq!(
        first.uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets/labels/11"
    );
    let asked = listed(&replay, 1);
    assert_eq!(asked["state"], "all");
    assert_eq!(asked["labels"], "area/ui");
    assert_eq!(asked["page"], "1");
    // Neither the issues alone nor the pull requests.
    assert!(!asked.contains_key("type"));
    assert_eq!(listed(&replay, 2)["page"], "2");
    assert_eq!(listed(&replay, 3)["page"], "3");
}

/// The listing filters by names, and leaves out one that is no label: what it answers then
/// doesn't carry the copy.
#[tokio::test]
async fn an_issue_that_doesnt_carry_the_copy_is_left_out() {
    let mut other = issue(900, 4);
    other["labels"] = serde_json::json!([label(12, "bug")]);
    other["milestone"] = milestone(22, "21");
    let mut bare = issue(901, 5);
    bare["labels"] = serde_json::Value::Null;
    bare["milestone"] = serde_json::Value::Null;
    for (kind, key, read) in [
        (ObjectKind::Label, "11", label(11, "area/ui")),
        (ObjectKind::Milestone, "21", milestone(21, "1.0")),
    ] {
        let replay = Replay::new([
            respond(StatusCode::OK, read),
            page(&[other.clone(), bare.clone()]),
            page(&[]),
        ]);
        let found = forgejo(&replay).carriers(carriers(kind, key)).await;
        assert_eq!(found.unwrap().carriers, [], "{kind}");
    }
}

/// Forgejo cuts the filter at its commas, so a name that holds one can't be in it: every issue
/// is read instead.
#[tokio::test]
async fn a_label_whose_name_holds_a_comma_is_looked_for_in_every_issue() {
    let mut carrying = issue(900, 4);
    carrying["labels"] = serde_json::json!([label(11, "ui, web")]);
    let replay = Replay::new([
        respond(StatusCode::OK, label(11, "ui, web")),
        page(&[carrying]),
        page(&[]),
    ]);
    let found = forgejo(&replay)
        .carriers(carriers(ObjectKind::Label, "11"))
        .await
        .unwrap();
    assert_eq!(found.carriers, [carrier(CarrierKind::Issue, "900", 4)]);
    let asked = listed(&replay, 1);
    assert_eq!(asked["state"], "all");
    assert!(!asked.contains_key("labels"), "{asked:?}");
}

/// Forgejo takes a milestone's title before its id, so that another one titled `21` would be
/// listed for the id alone: it is asked for by both.
#[tokio::test]
async fn what_belongs_to_a_milestone_is_listed_by_its_title_and_its_id() {
    let replay = Replay::new([
        respond(StatusCode::OK, milestone(21, "1.0")),
        page(&[issue(900, 4), pull_request(901, 5)]),
        page(&[]),
    ]);
    let found = forgejo(&replay)
        .carriers(carriers(ObjectKind::Milestone, "21"))
        .await
        .unwrap();
    assert_eq!(
        found.carriers,
        [
            carrier(CarrierKind::Issue, "900", 4),
            carrier(CarrierKind::ChangeRequest, "901", 5),
        ]
    );
    let first = replay.request(0);
    assert_eq!(
        first.uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets/milestones/21"
    );
    let asked = listed(&replay, 1);
    assert_eq!(asked["state"], "all");
    assert_eq!(asked["milestones"], "1.0,21");
}

/// A listing cut off says nothing of what is on the pages it never read.
#[tokio::test]
async fn a_listing_that_fails_is_never_a_shorter_one() {
    let replay = Replay::new([
        respond(StatusCode::OK, label(11, "area/ui")),
        page(&[issue(900, 4)]),
        respond(StatusCode::SERVICE_UNAVAILABLE, serde_json::json!({})),
    ]);
    let found = forgejo(&replay)
        .carriers(carriers(ObjectKind::Label, "11"))
        .await;
    assert!(found.is_err(), "{found:?}");
}

#[tokio::test]
async fn a_listing_forgejo_doesnt_find_isnt_the_copys_404() {
    let gone = || respond(StatusCode::NOT_FOUND, serde_json::json!({}));
    let read = || respond(StatusCode::OK, label(11, "area/ui"));
    let replay = Replay::new([read(), gone(), located()]);
    let found = forgejo(&replay)
        .carriers(carriers(ObjectKind::Label, "11"))
        .await;
    assert!(matches!(found, Err(Outcome::Refused { .. })), "{found:?}");
    let replay = Replay::new([read(), gone(), gone()]);
    let found = forgejo(&replay)
        .carriers(carriers(ObjectKind::Label, "11"))
        .await;
    assert_eq!(found, Err(Outcome::NoAccess));
}

/// FJ-36: a copy's `404` is `not_found` only while its replica answers.
#[tokio::test]
async fn a_label_gone_from_its_replica_is_not_found() {
    let gone = || respond(StatusCode::NOT_FOUND, serde_json::json!({}));
    let replay = Replay::new([gone(), located()]);
    let found = forgejo(&replay)
        .carriers(carriers(ObjectKind::Label, "11"))
        .await;
    assert_eq!(found, Err(Outcome::NotFound));

    let replay = Replay::new([gone(), gone()]);
    let found = forgejo(&replay)
        .carriers(carriers(ObjectKind::Label, "11"))
        .await;
    assert_eq!(found, Err(Outcome::NoAccess));
}

#[tokio::test]
async fn what_carries_another_kind_isnt_asked_for() {
    let replay = Replay::default();
    let found = forgejo(&replay)
        .carriers(carriers(ObjectKind::Release, "51"))
        .await;
    assert!(matches!(found, Err(Outcome::Refused { .. })), "{found:?}");
    assert!(replay.requests.lock().unwrap().is_empty());
}
