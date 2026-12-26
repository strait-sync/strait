// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The ids-only listing of a repository's issues (ADR 0008, ENG-20), against scripted
//! responses.

use strait_sdk::model::Origin;
use strait_sdk::protocol::Keys;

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
        .map(|id| serde_json::json!({ "fullDatabaseId": id.to_string() }))
        .collect();
    ok(&serde_json::json!({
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
) -> (Result<Vec<String>, Outcome>, Vec<serde_json::Value>) {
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
    assert_eq!(asked[0]["variables"]["after"], serde_json::Value::Null);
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
