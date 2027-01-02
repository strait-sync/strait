// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GL-44, GL-A8 (part): the keys of what a replica holds, native objects among them, with
//! their update stamps, through GraphQL with selected fields only.

use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{KeysFound, KeysIn, ObjectKey};

use super::*;

const STAMP: &str = "2026-12-01T10:30:00Z";

async fn held(replay: &Replay, kind: ObjectKind) -> Result<KeysFound, Outcome> {
    let replica = widgets();
    gitlab(replay).keys_in(KeysIn { kind, replica }).await
}

/// A connection holding `nodes`, whole unless `after` says where its next page starts.
fn connection(nodes: Value, after: Option<&str>) -> Value {
    json!({
        "pageInfo": { "hasNextPage": after.is_some(), "endCursor": after },
        "nodes": nodes,
    })
}

/// A page of what the replica holds.
fn page(nodes: Value, after: Option<&str>) -> Response<Bytes> {
    listing(connection(nodes, after))
}

fn listing(held: Value) -> Response<Bytes> {
    respond(
        200,
        json!({ "data": { "projects": { "nodes": [{ "held": held }] } } }),
    )
}

fn stamped(kind: &str, id: u64) -> Value {
    json!({ "id": format!("gid://gitlab/{kind}/{id}"), "updatedAt": STAMP })
}

fn key(key: &str) -> ObjectKey {
    ObjectKey {
        key: key.into(),
        updated_at: Some(STAMP.parse().unwrap()),
        number: None,
    }
}

/// The query and the variables of each GraphQL request.
fn asked(replay: &Replay) -> Vec<(String, Value)> {
    let requests = replay.requests.lock().unwrap();
    requests
        .iter()
        .filter(|request| request.method() == "POST")
        .map(|request| {
            assert_eq!(request.uri(), "https://gitlab.example/api/graphql");
            assert!(request.extensions().get::<Check>().is_none());
            assert_eq!(request.headers()["content-type"], "application/json");
            let body: Value = serde_json::from_slice(request.body()).unwrap();
            (
                body["query"].as_str().unwrap().into(),
                body["variables"].clone(),
            )
        })
        .collect()
}

#[tokio::test]
async fn each_kind_is_listed_in_full_by_key_and_stamp_and_never_its_content() {
    for (kind, field, node) in [
        (ObjectKind::Issue, "issues(", "Issue"),
        (ObjectKind::Label, "labels(", "ProjectLabel"),
        (ObjectKind::Milestone, "milestones(", "Milestone"),
    ] {
        let replay = Replay::new([
            page(
                json!([stamped(node, 900), stamped(node, 901)]),
                Some("next"),
            ),
            page(json!([stamped(node, 902)]), None),
        ]);
        let found = held(&replay, kind).await.unwrap();
        assert_eq!(found.keys, [key("900"), key("901"), key("902")], "{kind}");
        assert!(found.relations.is_empty() && found.incomplete.is_empty());

        let asked = asked(&replay);
        assert_eq!(asked.len(), 2);
        for (query, variables) in &asked {
            assert!(query.contains(field), "{query}");
            for content in ["title", "description", "body", "author", "name"] {
                assert!(!query.contains(content), "asks for no {content}: {query}");
            }
            // By its id, wherever its path is now.
            assert_eq!(variables["ids"], json!(["gid://gitlab/Project/17"]));
        }
        assert_eq!(asked[0].1["after"], Value::Null);
        assert_eq!(asked[1].1["after"], "next");
    }
}

/// A release has no id but its tag, by which its copy is known, and GitLab says nothing of
/// when it was last updated.
#[tokio::test]
async fn a_release_is_listed_by_its_project_and_tag() {
    let replay = Replay::new([page(
        json!([{ "tagName": "v1.0" }, { "tagName": "rel/2" }]),
        None,
    )]);
    let found = held(&replay, ObjectKind::Release).await.unwrap();
    let keys: Vec<_> = found.keys.iter().map(|key| key.key.as_str()).collect();
    assert_eq!(keys, ["17/v1.0", "17/rel/2"]);
    assert!(found.keys.iter().all(|key| key.updated_at.is_none()));
}

/// GitLab lists the group's labels with the project's, and the replica holds its own.
#[tokio::test]
async fn a_label_of_the_group_isn_t_the_replica_s() {
    let replay = Replay::new([page(
        json!([stamped("GroupLabel", 900), stamped("ProjectLabel", 901)]),
        None,
    )]);
    let found = held(&replay, ObjectKind::Label).await.unwrap();
    assert_eq!(found.keys, [key("901")]);
}

/// The comments come issue by issue, those past an issue's first hundred page by page.
#[tokio::test]
async fn comments_are_listed_with_their_issues_to_each_one_s_last() {
    let issue =
        |id: u64, notes: Value| json!({ "id": format!("gid://gitlab/Issue/{id}"), "notes": notes });
    let replay = Replay::new([
        listing(connection(
            json!([
                issue(1, connection(json!([stamped("Note", 900)]), Some("more"))),
                issue(2, connection(json!([]), None)),
            ]),
            Some("next"),
        )),
        listing(connection(
            json!([issue(3, connection(json!([stamped("Note", 902)]), None))]),
            None,
        )),
        respond(
            200,
            json!({ "data": { "issue": {
                "notes": connection(json!([stamped("DiscussionNote", 901)]), None),
            } } }),
        ),
    ]);
    let found = held(&replay, ObjectKind::Comment).await.unwrap();
    assert_eq!(found.keys, [key("900"), key("901"), key("902")]);
    let asked = asked(&replay);
    // What GitLab writes on an issue itself, on a label added say, is no comment.
    assert!(
        asked
            .iter()
            .all(|(query, _)| query.contains("ONLY_COMMENTS"))
    );
    assert!(asked.iter().all(|(query, _)| !query.contains("body")));
    assert_eq!(asked[1].1["after"], "next");
    assert_eq!(
        asked[2].1,
        json!({ "id": "gid://gitlab/Issue/1", "after": "more" })
    );
}

/// A listing cut off is never a shorter one.
#[tokio::test]
async fn a_listing_of_keys_cut_off_is_incomplete() {
    let first = || page(json!([stamped("Issue", 900)]), Some("next"));
    let errors = respond(
        200,
        json!({ "data": null, "errors": [{ "message": "SENTINEL" }] }),
    );
    let partial = respond(
        200,
        json!({
            "data": { "projects": { "nodes": [{ "held": null }] } },
            "errors": [{ "message": "SENTINEL" }],
        }),
    );
    let mut nowhere = connection(json!([stamped("Issue", 901)]), Some("x"));
    nowhere["pageInfo"]["endCursor"] = Value::Null;
    for cut in [
        errors,
        partial,
        listing(Value::Null),
        page(json!([null]), None),
        listing(nowhere),
    ] {
        let replay = Replay::new([first(), cut]);
        let found = held(&replay, ObjectKind::Issue).await;
        assert!(
            matches!(found, Err(Outcome::Incomplete { .. })),
            "{found:?}"
        );
        assert!(!format!("{found:?}").contains("SENTINEL"));
    }
    let replay = Replay::new([first(), respond(503, json!({}))]);
    assert!(held(&replay, ObjectKind::Issue).await.is_err());
}

/// GL-41: GraphQL lists no project the account can't see, and doesn't say why.
#[tokio::test]
async fn a_replica_out_of_reach_is_no_access() {
    let none = || respond(200, json!({ "data": { "projects": { "nodes": [] } } }));
    let replay = Replay::new([none(), not_found()]);
    let found = held(&replay, ObjectKind::Issue).await;
    assert_eq!(found, Err(Outcome::NoAccess));
    // One that REST still answers is there: nothing is said of what it holds.
    let replay = Replay::new([none(), project(json!({}))]);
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
