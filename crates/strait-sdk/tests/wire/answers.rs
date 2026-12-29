// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What the engine takes of a connector's answers (PROTO-7, PROTO-A5): the schema and the
//! types, and never a value in what it says is wrong (ADR 0016).

use std::sync::Arc;

use serde_json::{Value, json};
use strait_sdk::Connector;
use strait_sdk::protocol::{
    Compose, ComposeText, DerivePath, List, Outcome, RepositoryPath, Side, TextKind,
};

use crate::support::{Peer, offline, plugin};

fn issues() -> List {
    serde_json::from_value(json!({
        "kind": "issue",
        "repository": { "instance": "example", "kind": "repository", "key": "7" },
        "path": { "owner": "acme", "name": "widgets" }
    }))
    .unwrap()
}

fn listed(number: Value) -> Value {
    json!({
        "snapshots": [{ "tag": "issue", "data": {
            "origin": { "instance": "example", "kind": "issue", "key": "9" },
            "repository": { "instance": "example", "kind": "repository", "key": "7" },
            "number": number,
            "title": "It breaks",
            "state": "open",
            "locked": false,
            "author": {
                "instance": "example",
                "id": 1,
                "login": "ada",
                "url": "https://forge.example/ada",
                "kind": "user"
            },
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z"
        } }],
        "cursor": "next"
    })
}

/// What `connector` makes of a `list` its peer answers with `answer`.
async fn list(
    connector: &Arc<dyn Connector>,
    peer: &mut Peer,
    answer: Value,
) -> Result<strait_sdk::protocol::Listed, Outcome> {
    let (listed, ()) = tokio::join!(connector.list(issues()), async {
        let call = peer.message().await;
        assert_eq!(call["method"], "list");
        peer.answer(&call, answer).await;
    });
    listed
}

fn detail(outcome: Outcome) -> String {
    match outcome {
        Outcome::ProtocolError { detail } => detail,
        other => panic!("a protocol error, not {other:?}"),
    }
}

#[tokio::test]
async fn a_message_the_schema_takes_and_the_types_dont_is_a_protocol_error_naming_the_field() {
    let (connector, _session, mut peer) = plugin(offline()).await;
    let read = list(&connector, &mut peer, listed(json!(7))).await.unwrap();
    assert_eq!(read.snapshots.len(), 1);

    // JSON Schema has 7.0 an integer, and serde doesn't.
    let refused = list(&connector, &mut peer, listed(json!(7.0))).await;
    assert_eq!(
        detail(refused.unwrap_err()),
        "`snapshots[0].data.number` in the connector's answer to `list` is what the schema \
         takes, and not the types generated from it"
    );
    // The call failed, and not the connector.
    let read = list(&connector, &mut peer, listed(json!(8))).await;
    assert!(read.is_ok());
}

#[tokio::test]
async fn what_the_schema_rejects_is_a_protocol_error_naming_the_field_and_never_its_value() {
    let secret = "s3cret text";
    let with = |field: &str, value: Value| {
        let mut answer = listed(json!(7));
        answer["snapshots"][0]["data"][field] = value;
        answer
    };
    let cases = [
        (listed(json!(secret)), "snapshots[0].data.number"),
        (listed(json!(-1)), "snapshots[0].data.number"),
        // A format, asserted.
        (
            with("created_at", json!(secret)),
            "snapshots[0].data.created_at",
        ),
        // A value outside an enum.
        (with("state", json!(secret)), "snapshots[0].data.state"),
        // `null` where a field is absent when it has no value (PROTO-9).
        (
            with("milestone", Value::Null),
            "snapshots[0].data.milestone",
        ),
        // A field the protocol doesn't have, whose name is the peer's to choose.
        (
            {
                let mut answer = listed(json!(7));
                answer["note"] = json!(secret);
                answer
            },
            "note",
        ),
        (
            {
                let mut answer = listed(json!(7));
                answer[secret] = json!(1);
                answer
            },
            "?",
        ),
        // A missing one, and a union's variant.
        (json!({ "snapshots": [] }), "cursor"),
        (
            json!({ "cursor": "a", "snapshots": [{ "tag": secret, "data": {} }] }),
            "snapshots[0].tag",
        ),
    ];
    let (connector, _session, mut peer) = plugin(offline()).await;
    for (answer, field) in cases {
        let refused = list(&connector, &mut peer, answer).await;
        assert_eq!(
            detail(refused.unwrap_err()),
            format!("`{field}` in the connector's answer to `list` isn't what the schema takes")
        );
    }
    let refused = list(&connector, &mut peer, json!([])).await;
    assert_eq!(
        detail(refused.unwrap_err()),
        "the connector's answer to `list` isn't what the schema takes"
    );
}

/// PROTO-7: a URL the schema's format rejects, which the generated types hold as text.
#[tokio::test]
async fn a_format_the_types_dont_check_is_checked() {
    let (connector, _session, mut peer) = plugin(offline()).await;
    let widgets = RepositoryPath {
        owner: "acme".into(),
        name: "widgets".into(),
    };
    let (remote, ()) = tokio::join!(connector.git_remote(&widgets, Side::Source), async {
        let call = peer.message().await;
        let remote = json!({ "url": "acme/widgets", "presentation": { "kind": "bearer" } });
        peer.answer(&call, remote).await;
    });
    assert_eq!(
        detail(remote.unwrap_err()),
        "`url` in the connector's answer to `git_remote` isn't what the schema takes"
    );
}

#[tokio::test]
async fn a_text_too_few_is_a_protocol_error() {
    let (connector, _session, mut peer) = plugin(offline()).await;
    let text = ComposeText {
        kind: TextKind::Body,
        text: "a".into(),
        spans: vec![],
        blocks: vec![],
    };
    let compose = Compose {
        texts: vec![text],
        external_tracker: None,
        command_ran: None,
        techniques: vec![],
    };
    let (composed, ()) = tokio::join!(connector.compose(compose), async {
        let call = peer.message().await;
        peer.answer(&call, json!({ "texts": [] })).await;
    });
    assert_eq!(
        detail(composed.unwrap_err()),
        "the connector's answer to `compose` doesn't hold one result per text"
    );
}

/// What went wrong is the connector's to write, so none of it is repeated.
#[tokio::test]
async fn an_error_that_names_no_failure_is_a_protocol_error() {
    let (connector, _session, mut peer) = plugin(offline()).await;
    let refused = tokio::join!(connector.list(issues()), async {
        let call = peer.message().await;
        let error = json!({ "code": -32603, "message": "token s3cret leaked" });
        peer.send(json!({ "jsonrpc": "2.0", "id": call["id"], "error": error }))
            .await;
    });
    assert_eq!(
        detail(refused.0.unwrap_err()),
        "the connector answered `list` with -32603"
    );
}

/// PROTO-26: each call names its instance and credential, so one process serves them all, and
/// a method is an operation's name.
#[tokio::test]
async fn a_call_is_the_operations_name_with_its_connection_and_its_arguments() {
    let (connector, _session, mut peer) = plugin(offline()).await;
    let (_, call) = tokio::join!(
        connector.derive_path(DerivePath { name: "a".into() }),
        async {
            let call = peer.message().await;
            peer.answer(&call, json!({ "name": "a" })).await;
            call
        }
    );
    assert_eq!(
        call,
        json!({
            "jsonrpc": "2.0",
            "id": call["id"],
            "method": "derive_path",
            "params": {
                "connection": {
                    "instance": "example",
                    "url": "https://forge.example/",
                    "credential": "bot",
                    "credential_kind": "token"
                },
                "arguments": { "name": "a" }
            }
        })
    );
}
