// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GitHub's `nodes(ids:)` over accounts: those its issues, comments and releases credit.

use base64::Engine as _;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use serde_json::{Value, json};

use super::Mock;

/// Each account asked for by its node id, null for one that nothing credits.
pub fn answer(mock: &Mock, ids: &Value) -> Value {
    let accounts = credited(mock);
    let nodes: Vec<Value> = ids
        .as_array()
        .unwrap()
        .iter()
        .map(|node_id| {
            let id = numeric(node_id.as_str().unwrap());
            let account = accounts.iter().find(|account| account["id"] == id);
            account.map_or(Value::Null, |account| {
                json!({
                    "__typename": account["type"],
                    "id": node_id,
                    "databaseId": id,
                    "login": account["login"],
                    "url": account["html_url"],
                })
            })
        })
        .collect();
    json!({ "data": { "nodes": nodes } })
}

fn credited(mock: &Mock) -> Vec<Value> {
    let issues = mock.issues.lock().unwrap();
    let releases = mock.releases.lock().unwrap();
    let issues = issues.values().flatten().flat_map(|issue| {
        let listed = |field: &str| issue[field].as_array().into_iter().flatten();
        let commenters = listed("listed_comments").map(|comment| &comment["user"]);
        let credits = listed("assignees").chain(commenters);
        credits.chain([&issue["user"], &issue["closed_by"]])
    });
    let authors = releases
        .values()
        .flatten()
        .map(|release| &release["author"]);
    let accounts = issues.chain(authors);
    accounts
        .filter(|account| account.is_object())
        .cloned()
        .collect()
}

/// The account a node id is of: `U_`, then base64url of the MessagePack array `[0, id]`.
fn numeric(node_id: &str) -> u64 {
    let packed = BASE64_URL_SAFE_NO_PAD
        .decode(node_id.strip_prefix("U_").unwrap())
        .unwrap();
    assert_eq!(packed[..2], [0x92, 0], "{node_id}");
    match &packed[2..] {
        [small @ 0..=0x7f] => u64::from(*small),
        [0xcc..=0xcf, bytes @ ..] => bytes.iter().fold(0, |id, byte| id << 8 | u64::from(*byte)),
        other => panic!("{node_id}: {other:?}"),
    }
}
