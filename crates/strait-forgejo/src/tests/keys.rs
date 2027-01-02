// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! FJ-39, FJ-A9 (part): the keys of what a replica holds, native objects among them, with
//! their update stamps and never their content.

use std::collections::BTreeMap;

use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{KeysFound, KeysIn, ObjectKey};

use super::*;

async fn held(replay: &Replay, kind: ObjectKind) -> Result<KeysFound, Outcome> {
    let replica = ReplicaKey {
        key: "17".into(),
        path: RepositoryPath {
            owner: "replicas".into(),
            name: "widgets".into(),
        },
    };
    forgejo(replay).keys_in(KeysIn { kind, replica }).await
}

/// What Forgejo lists of an object of any kind, content included.
fn listed(id: i64) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "number": id - 896,
        "title": "SENTINEL-TITLE",
        "name": "SENTINEL-NAME",
        "body": "SENTINEL-BODY",
        "description": "SENTINEL-DESCRIPTION",
        "state": "closed",
        "color": "c5def5",
        "tag_name": "v1",
        "issue_url": "https://forgejo.example/replicas/widgets/issues/4",
        "pull_request_url": "",
        "pull_request": null,
        "created_at": "2026-12-01T10:00:00+01:00",
        "updated_at": "2026-12-01T11:30:00+01:00",
    })
}

fn page(objects: &[serde_json::Value]) -> Response<Bytes> {
    respond(StatusCode::OK, serde_json::Value::from(objects.to_vec()))
}

fn key(id: &str, updated_at: Option<&str>) -> ObjectKey {
    ObjectKey {
        key: id.into(),
        updated_at: updated_at.map(|at| at.parse().unwrap()),
        number: None,
    }
}

/// The path and the query of the `index`th request.
fn asked(replay: &Replay, index: usize) -> (String, BTreeMap<String, String>) {
    let request = replay.request(index);
    assert_eq!(request.method(), "GET");
    let url = Url::parse(&request.uri().to_string()).unwrap();
    (
        url.path().to_string(),
        url.query_pairs().into_owned().collect(),
    )
}

#[tokio::test]
async fn each_kind_is_listed_in_full_by_key_and_stamp_and_never_its_content() {
    let stamp = Some("2026-12-01T10:30:00Z");
    for (kind, path, updated_at) in [
        (ObjectKind::Issue, "issues", stamp),
        (ObjectKind::Comment, "issues/comments", stamp),
        (ObjectKind::Milestone, "milestones", stamp),
        // Forgejo says of neither when it was last updated.
        (ObjectKind::Label, "labels", None),
        (ObjectKind::Release, "releases", None),
    ] {
        let mut first = listed(900);
        if updated_at.is_none() {
            first.as_object_mut().unwrap().remove("updated_at");
        }
        let mut second = first.clone();
        second["id"] = 902.into();
        // The instance's own maximum may cut a page short, so an empty one is the last.
        let replay = Replay::new([page(&[first]), page(&[second]), page(&[])]);
        let found = held(&replay, kind).await.unwrap();
        assert_eq!(
            found.keys,
            [key("900", updated_at), key("902", updated_at)],
            "{kind}"
        );
        assert!(found.relations.is_empty() && found.incomplete.is_empty());
        let answer = serde_json::to_string(&found).unwrap();
        assert!(!answer.contains("SENTINEL"), "{answer}");

        for number in 1..=3 {
            let (asked_path, query) = asked(&replay, number - 1);
            assert_eq!(asked_path, format!("/api/v1/repos/replicas/widgets/{path}"));
            assert_eq!(query["page"], number.to_string(), "{kind}");
            assert_eq!(query["limit"], "50", "{kind}");
        }
        let (_, query) = asked(&replay, 0);
        // Forgejo lists the open ones alone unless asked for all.
        if [ObjectKind::Issue, ObjectKind::Milestone].contains(&kind) {
            assert_eq!(query["state"], "all", "{kind}");
        }
    }
}

/// A pull request is no issue, nor is what is said on one a comment of an issue.
#[tokio::test]
async fn pull_requests_and_their_comments_are_left_out() {
    let mut pull = listed(901);
    pull["pull_request"] = serde_json::json!({ "merged": false, "draft": false });
    let replay = Replay::new([page(&[listed(900), pull]), page(&[])]);
    let found = held(&replay, ObjectKind::Issue).await.unwrap();
    assert_eq!(found.keys.len(), 1);
    assert_eq!(asked(&replay, 0).1["type"], "issues");

    let mut on_pull = listed(901);
    on_pull["pull_request_url"] = "https://forgejo.example/replicas/widgets/pulls/5".into();
    // A page of nothing but them isn't the last.
    let replay = Replay::new([page(&[on_pull]), page(&[listed(902)]), page(&[])]);
    let found = held(&replay, ObjectKind::Comment).await.unwrap();
    let keys: Vec<_> = found.keys.iter().map(|key| key.key.as_str()).collect();
    assert_eq!(keys, ["902"]);
}

/// An object shown on two pages, as one before it moved, is one key.
#[tokio::test]
async fn an_object_shown_twice_is_listed_once() {
    let replay = Replay::new([
        page(&[listed(900), listed(901)]),
        page(&[listed(901), listed(902)]),
        page(&[]),
    ]);
    let found = held(&replay, ObjectKind::Issue).await.unwrap();
    assert_eq!(found.keys.len(), 3);
}

/// A listing cut off says nothing of what is on the pages it never read.
#[tokio::test]
async fn a_listing_of_keys_that_fails_is_never_a_shorter_one() {
    let gone = || respond(StatusCode::NOT_FOUND, serde_json::json!({}));
    let replay = Replay::new([
        page(&[listed(900)]),
        respond(StatusCode::SERVICE_UNAVAILABLE, serde_json::json!({})),
    ]);
    let found = held(&replay, ObjectKind::Issue).await;
    assert!(found.is_err(), "{found:?}");

    // The replica out of the token's reach, or a listing it doesn't have.
    let replay = Replay::new([page(&[listed(900)]), gone(), gone()]);
    let found = held(&replay, ObjectKind::Issue).await;
    assert_eq!(found, Err(Outcome::NoAccess));
    let replay = Replay::new([gone(), located()]);
    let found = held(&replay, ObjectKind::Issue).await;
    assert!(matches!(found, Err(Outcome::Refused { .. })), "{found:?}");
}

#[tokio::test]
async fn only_the_kinds_a_replica_holds_copies_of_are_listed_by_key() {
    for kind in [
        ObjectKind::Asset,
        ObjectKind::Relation,
        ObjectKind::Repository,
    ] {
        let replay = Replay::default();
        let found = held(&replay, kind).await;
        assert!(matches!(found, Err(Outcome::Refused { .. })), "{found:?}");
        assert!(replay.requests.lock().unwrap().is_empty());
    }
}
