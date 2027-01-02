// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The listings of a repository's issue keys, by their ids alone for the fast path (ADR 0008,
//! ENG-20) and with their stamps and relations for the reconciliation pass (GH-24), against
//! scripted responses.

use serde_json::{Value, json};
use strait_sdk::model::{Origin, RelationKind};
use strait_sdk::protocol::{Keys, KeysFound, ObjectKey};

use super::*;

fn keys() -> Keys {
    Keys {
        kind: ObjectKind::Issue,
        repository: Origin {
            instance: "gh".into(),
            kind: ObjectKind::Repository,
            key: "4242".into(),
        },
        path: RepositoryPath {
            owner: "acme".into(),
            name: "widgets".into(),
        },
        reconciling: None,
    }
}

/// A page of the issues of the repository `id`, the last one unless `after` says where the
/// next starts. GitHub answers a `BigInt` as a string.
fn page(id: u64, issues: &[u64], after: Option<&str>) -> Response<Bytes> {
    let nodes: Vec<_> = issues
        .iter()
        .map(|id| json!({ "fullDatabaseId": id.to_string() }))
        .collect();
    ok(&json!({
        "data": {
            "repository": {
                "databaseId": id,
                "issues": {
                    "pageInfo": { "hasNextPage": after.is_some(), "endCursor": after },
                    "nodes": nodes,
                },
            },
        },
    })
    .to_string())
}

async fn listed(
    responses: impl IntoIterator<Item = Response<Bytes>>,
) -> (Result<Vec<String>, Outcome>, Vec<Value>) {
    let replay = Replay::new(responses);
    let found = connector(&replay, "https://github.com").keys(keys()).await;
    let keys = found.map(|found| found.keys.into_iter().map(|key| key.key).collect());
    let requests = replay.requests.lock().unwrap();
    let asked = requests.iter().map(|(request, bucket)| {
        assert_eq!(*bucket, Some(GRAPHQL));
        serde_json::from_slice(request.body()).unwrap()
    });
    (keys, asked.collect())
}

#[tokio::test]
async fn every_issue_is_listed_by_its_id_alone_page_by_page() {
    // An id past 32 bits, as GitHub's are now.
    let (keys, asked) = listed([
        page(4242, &[900001, 6754242878], Some("next")),
        page(4242, &[900003], None),
    ])
    .await;
    assert_eq!(keys.unwrap(), ["900001", "6754242878", "900003"]);
    let query = asked[0]["query"].as_str().unwrap();
    for content in ["title", "body", "author"] {
        assert!(!query.contains(content), "asks for no {content}: {query}");
    }
    assert_eq!(asked[0]["variables"]["owner"], "acme");
    assert_eq!(asked[0]["variables"]["name"], "widgets");
    assert_eq!(asked[0]["variables"]["after"], Value::Null);
    assert_eq!(asked[1]["variables"]["after"], "next");
}

/// GH-36: the engine takes what a listing leaves out for missing.
#[tokio::test]
async fn a_listing_cut_off_or_of_another_repository_is_never_a_shorter_one() {
    let no_repository = r#"{"data":{"repository":null},"errors":[{"type":"NOT_FOUND"}]}"#;
    let node_missing = r#"{"data":{"repository":{"databaseId":4242,"issues":{"pageInfo":
        {"hasNextPage":false,"endCursor":null},"nodes":[null]}}}}"#;
    for responses in [
        vec![page(4242, &[900001], Some("next")), ok(no_repository)],
        vec![page(4242, &[900001], Some("next")), page(4343, &[1], None)],
        vec![page(4343, &[900001], None)],
        vec![ok(node_missing)],
    ] {
        let (keys, _) = listed(responses).await;
        assert!(matches!(keys, Err(Outcome::Incomplete { .. })), "{keys:?}");
    }
    let (keys, _) = listed([ok(no_repository)]).await;
    assert_eq!(keys, Err(Outcome::NotFound));
}

#[tokio::test]
async fn only_issues_are_listed_by_key() {
    let replay = Replay::new([]);
    let labels = Keys {
        kind: ObjectKind::Label,
        ..keys()
    };
    let refused = connector(&replay, "https://github.com").keys(labels).await;
    assert!(matches!(refused, Err(Outcome::Refused { .. })));
}

fn reconciling() -> Keys {
    Keys {
        reconciling: Some(true),
        ..keys()
    }
}

/// An issue at the end of a relation, in `repository`, whose id is `900000` and its number.
fn end(number: u64, repository: &str) -> Value {
    json!({
        "fullDatabaseId": (900_000 + number).to_string(),
        "number": number,
        "repository": { "databaseId": 4242, "name": repository, "owner": { "login": "acme" } },
    })
}

/// A connection holding `nodes`, whole unless `after` says where its next page starts.
fn connection(nodes: Value, after: Option<&str>) -> Value {
    json!({
        "pageInfo": { "hasNextPage": after.is_some(), "endCursor": after },
        "nodes": nodes,
    })
}

/// An issue of a reconciling listing, updated `number` minutes past ten, with no relation.
fn issue(number: u64) -> Value {
    json!({
        "id": format!("I_{number}"),
        "fullDatabaseId": (900_000 + number).to_string(),
        "number": number,
        "updatedAt": format!("2026-12-01T10:{number:02}:00Z"),
        "parent": null,
        "duplicateOf": null,
        "blockedBy": connection(json!([]), None),
        "relatesTo": connection(json!([]), None),
    })
}

fn reconciling_page(issues: Value, after: Option<&str>) -> Value {
    json!({ "data": { "repository": {
        "databaseId": 4242,
        "issues": connection(issues, after),
    } } })
}

fn key(number: u64) -> ObjectKey {
    ObjectKey {
        key: (900_000 + number).to_string(),
        updated_at: Some(format!("2026-12-01T10:{number:02}:00Z").parse().unwrap()),
        number: Some(number),
    }
}

/// What a reconciling listing finds in these answers, and what it asked for, a query and its
/// variables each.
async fn reconciled(
    answers: impl IntoIterator<Item = Value>,
) -> (Result<KeysFound, Outcome>, Vec<Value>) {
    let replay = Replay::new(answers.into_iter().map(|answer| ok(&answer.to_string())));
    let found = connector(&replay, "https://github.com")
        .keys(reconciling())
        .await;
    let requests = replay.requests.lock().unwrap();
    let asked = requests.iter().map(|(request, bucket)| {
        assert_eq!(*bucket, Some(GRAPHQL));
        serde_json::from_slice(request.body()).unwrap()
    });
    (found, asked.collect())
}

/// The relations found, by the numbers of the issue each was read from and of its ends.
fn related(found: &KeysFound) -> Vec<(u64, RelationKind, u64, u64)> {
    let number = |origin: &Origin| origin.key.parse::<u64>().unwrap() - 900_000;
    let relations = found.relations.iter().flat_map(|read| {
        let of = number(&read.issue);
        read.relations.iter().map(move |relation| {
            (
                of,
                relation.kind,
                number(&relation.from),
                number(&relation.to),
            )
        })
    });
    relations.collect()
}

/// GH-A8: issue and relation keys with stamps and the issues' numbers, and no titles or bodies.
#[tokio::test]
async fn the_reconciliation_pass_lists_keys_stamps_and_relations_and_no_content() {
    let mut second = issue(2);
    second["parent"] = end(1, "widgets");
    second["duplicateOf"] = end(7, "gadgets");
    // One the token can't read is answered null.
    second["blockedBy"] = connection(json!([end(3, "widgets"), null]), None);
    second["relatesTo"] = connection(json!([end(1, "widgets")]), None);
    let (found, asked) = reconciled([
        reconciling_page(json!([issue(1), second]), Some("next")),
        reconciling_page(json!([issue(3)]), None),
    ])
    .await;
    let found = found.unwrap();
    assert_eq!(found.keys, [key(1), key(2), key(3)]);
    assert_eq!(found.incomplete, []);
    assert_eq!(
        related(&found),
        [
            (2, RelationKind::Parent, 2, 1),
            (2, RelationKind::DuplicateOf, 2, 7),
            (2, RelationKind::Blocks, 3, 2),
            (2, RelationKind::RelatesTo, 1, 2),
        ]
    );
    // One without any is read too: it may have lost its last.
    assert_eq!(found.relations.len(), 3);
    assert_eq!(found.relations[1].ends.len(), 3);

    assert_eq!(asked.len(), 2);
    for asked in &asked {
        let query = asked["query"].as_str().unwrap();
        assert!(query.contains(" number updatedAt "), "{query}");
        for content in ["title", "body", "author", "comments", "labels"] {
            assert!(!query.contains(content), "asks for no {content}: {query}");
        }
        assert_eq!(asked["variables"]["first"], 100);
    }
    assert_eq!(asked[0]["variables"]["after"], Value::Null);
    assert_eq!(asked[1]["variables"]["after"], "next");
}

/// GH-24: the same pagination past 100 relations as a relation read.
#[tokio::test]
async fn an_issue_past_100_relations_is_paged_to_its_end() {
    let mut first = issue(1);
    first["blockedBy"] = connection(json!([end(2, "widgets")]), Some("more"));
    let more = json!({ "data": { "node": {
        "connection": connection(json!([end(3, "widgets")]), None),
    } } });
    let (found, asked) = reconciled([reconciling_page(json!([first]), None), more]).await;
    assert_eq!(
        related(&found.unwrap()),
        [
            (1, RelationKind::Blocks, 2, 1),
            (1, RelationKind::Blocks, 3, 1),
        ]
    );
    assert_eq!(
        asked[1]["variables"],
        json!({ "id": "I_1", "after": "more" })
    );
}

/// GH-36: an issue whose relations were cut off is listed, so that it isn't taken for missing,
/// and is incomplete, so that those it has aren't taken for all.
#[tokio::test]
async fn an_issue_whose_relations_are_cut_off_is_listed_and_incomplete() {
    let mut cut = issue(1);
    cut["relatesTo"] = connection(json!([end(2, "widgets")]), Some("more"));
    let gone = json!({ "data": { "node": null } });
    let mut unread = reconciling_page(json!([cut, issue(2), issue(3)]), None);
    unread["errors"] = json!([{
        "type": "SERVICE_UNAVAILABLE",
        "message": "x",
        "path": ["repository", "issues", "nodes", 1, "blockedBy"],
    }]);
    let (found, _) = reconciled([unread, gone]).await;
    let found = found.unwrap();
    assert_eq!(found.keys, [key(1), key(2), key(3)]);
    let issues: Vec<_> = found
        .incomplete
        .iter()
        .map(|issue| &issue.origin.key)
        .collect();
    assert_eq!(issues, ["900001", "900002"]);
    assert!(
        found
            .incomplete
            .iter()
            .all(|issue| issue.fields == ["relations"])
    );
    let read: Vec<_> = found.relations.iter().map(|read| &read.issue.key).collect();
    assert_eq!(read, ["900003"]);
}

/// GH-36: a listing of stamps cut off is never a shorter one either.
#[tokio::test]
async fn a_reconciling_listing_cut_off_is_incomplete() {
    let gone = json!({ "data": { "repository": null }, "errors": [{ "type": "NOT_FOUND" }] });
    let mut other = reconciling_page(json!([issue(2)]), None);
    other["data"]["repository"]["databaseId"] = json!(4343);
    let first = || reconciling_page(json!([issue(1)]), Some("next"));
    for answers in [
        vec![first(), gone],
        vec![first(), other],
        vec![reconciling_page(json!([issue(1), null]), None)],
    ] {
        let (found, _) = reconciled(answers).await;
        assert!(
            matches!(found, Err(Outcome::Incomplete { .. })),
            "{found:?}"
        );
    }
}

/// ADR 0008: a listing that times out is asked again at half the page, like a relation read.
#[tokio::test(start_paused = true)]
async fn a_reconciling_page_that_times_out_is_asked_again_for_half() {
    let mut timed_out = status(StatusCode::BAD_GATEWAY);
    timed_out
        .headers_mut()
        .insert("x-replay-delay-ms", "10000".parse().unwrap());
    let page = reconciling_page(json!([issue(1)]), None);
    let replay = Replay::new([timed_out, ok(&page.to_string())]);
    let found = connector_here(&replay, "https://github.com")
        .keys(reconciling())
        .await;
    assert_eq!(found.unwrap().keys, [key(1)]);
    let requests = replay.requests.lock().unwrap();
    let sizes: Vec<_> = requests
        .iter()
        .map(|(request, _)| {
            let body: Value = serde_json::from_slice(request.body()).unwrap();
            body["variables"]["first"].clone()
        })
        .collect();
    assert_eq!(sizes, [100, 50]);
}
