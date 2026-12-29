// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The connector's requests to the forge, which the engine sends (PROTO-22), and what the
//! forge leaves unanswered, which the engine alone calls `unavailable` (PROTO-25, PROTO-A2).

use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{Request, Response};
use serde_json::{Value, json};
use strait_sdk::Connector;
use strait_sdk::protocol::{Action, DerivePath, Outcome, WriteItem, Written};
use strait_sdk::transport::{Bucket, Cost, Held, Meter, Redirected, TransportError};
use tower::service_fn;
use tower::util::BoxCloneSyncService;

use crate::support::{Peer, forge, offline, plugin};

fn status(status: u16) -> Result<Response<Bytes>, TransportError> {
    let answer = Response::builder().status(status);
    Ok(answer.body(Bytes::from_static(b"down")).unwrap())
}

/// A batch of deletions, one for each key.
fn batch(keys: &[&str]) -> Vec<WriteItem> {
    let item = |key: &&str| {
        serde_json::from_value(json!({
            "action": Action::Delete,
            "replica": { "key": key, "path": { "owner": "acme", "name": "widgets" } },
            "object": { "tag": "replica_settings", "data": { "features_off": false } }
        }))
        .unwrap()
    };
    keys.iter().map(item).collect()
}

fn written(key: &str) -> Value {
    let key = json!({ "key": key, "path": { "owner": "acme", "name": "widgets" } });
    json!({ "kind": "written", "written": { "key": key } })
}

fn failed(outcome: Value) -> Value {
    json!({ "kind": "failed", "failure": { "kind": "outcome", "outcome": outcome } })
}

fn unanswered() -> Value {
    json!({ "kind": "failed", "failure": { "kind": "unanswered" } })
}

/// A request of the peer's for `call`, and the engine's answer to it.
async fn ask(peer: &mut Peer, call: &Value, path: &str, more: Value) -> Value {
    let mut params = json!({
        "call": call["id"],
        "method": "POST",
        "url": format!("https://forge.example/{path}"),
        "bucket": "api"
    });
    for (name, value) in more.as_object().unwrap() {
        params[name] = value.clone();
    }
    let request = json!({
        "jsonrpc": "2.0", "id": path, "method": "http.request", "params": params
    });
    peer.send(request).await;
    let answer = peer.line().await.unwrap();
    assert!(!answer.contains("unavailable"), "{answer}");
    let answer: Value = serde_json::from_str(&answer).unwrap();
    assert_eq!(answer["id"], path);
    answer
}

/// Writes `keys` on `connector`, whose peer asks for the path of each and answers what
/// `answer` makes of what it got.
async fn write(
    connector: &Arc<dyn Connector>,
    peer: &mut Peer,
    keys: &[&str],
    more: Value,
    answer: impl Fn(&str, &Value) -> Value,
) -> Vec<Result<Written, Outcome>> {
    let (results, ()) = tokio::join!(connector.write(batch(keys)), async {
        let line = peer.line().await.unwrap();
        assert!(!line.contains("unavailable"), "{line}");
        let call: Value = serde_json::from_str(&line).unwrap();
        let mut items = Vec::new();
        for key in keys {
            let got = ask(peer, &call, key, more.clone()).await;
            items.push(answer(key, &got));
        }
        peer.answer(&call, json!({ "items": items })).await;
    });
    results
}

/// PROTO-A2: a plugin of the minor before `unavailable` meets a timeout, a reset connection
/// and a `503`, and never the word.
#[tokio::test]
async fn what_the_forge_leaves_unanswered_is_unavailable_and_never_crosses_as_that() {
    // The engine's transport answers a timeout and a reset connection alike.
    let transport = forge(|request| match request.uri().path() {
        "/timeout" | "/reset" => Err(TransportError::Unavailable),
        "/down" => status(503),
        _ => status(200),
    });
    let (connector, _session, mut peer) = plugin(transport).await;
    let keys = ["timeout", "reset", "down", "fine"];
    let results = write(&connector, &mut peer, &keys, json!({}), |key, got| {
        match key {
            "timeout" | "reset" => {
                assert_eq!(got["error"]["data"], json!({ "kind": "unanswered" }));
                unanswered()
            }
            // An answer, whatever its status.
            "down" => {
                assert_eq!(got["result"]["status"], 503);
                assert_eq!(
                    got["result"]["body"],
                    json!({ "kind": "text", "text": "down" })
                );
                unanswered()
            }
            _ => written(key),
        }
    })
    .await;
    assert_eq!(results[..3], [const { Err(Outcome::Unavailable) }; 3]);
    assert_eq!(results[3].as_ref().unwrap().key.key, "fine");
}

/// A whole call fails so too, an item created before the forge went away included.
#[tokio::test]
async fn a_call_or_the_rest_of_an_item_can_be_what_is_unanswered() {
    let transport = forge(|_| Err(TransportError::Unavailable));
    let (connector, _session, mut peer) = plugin(transport).await;
    let results = write(&connector, &mut peer, &["9"], json!({}), |key, _| {
        let mut created = written(key);
        created["unanswered"] = json!(true);
        created
    })
    .await;
    let created = results[0].as_ref().unwrap();
    assert_eq!(created.unfinished, Some(Outcome::Unavailable));

    let (derived, ()) = tokio::join!(
        connector.derive_path(DerivePath { name: "a".into() }),
        async {
            let call = peer.message().await;
            ask(&mut peer, &call, "a", json!({})).await;
            let error = json!({
                "code": -32000, "message": "no result", "data": { "kind": "unanswered" }
            });
            peer.send(json!({ "jsonrpc": "2.0", "id": call["id"], "error": error }))
                .await;
        }
    );
    assert_eq!(derived, Err(Outcome::Unavailable));
}

fn is_protocol_error(result: &Result<Written, Outcome>) -> bool {
    matches!(result, Err(Outcome::ProtocolError { .. }))
}

/// `unavailable` is the engine's alone to assign, and so is saying that no answer came.
#[tokio::test]
async fn a_connector_that_answers_unavailable_gets_a_protocol_error() {
    let (connector, _session, mut peer) = plugin(forge(|_| status(200))).await;
    let results = write(
        &connector,
        &mut peer,
        &["said", "unfinished", "claimed", "fine"],
        json!({}),
        |key, _| match key {
            "said" => failed(json!({ "kind": "unavailable" })),
            "unfinished" => {
                let mut created = written(key);
                created["written"]["unfinished"] = json!({ "kind": "unavailable" });
                created
            }
            "claimed" => unanswered(),
            _ => written(key),
        },
    )
    .await;
    assert!(is_protocol_error(&results[0]), "{results:?}");
    let unfinished = results[1].as_ref().unwrap().unfinished.as_ref();
    assert!(
        matches!(unfinished, Some(Outcome::ProtocolError { .. })),
        "{results:?}"
    );
    assert!(is_protocol_error(&results[2]), "{results:?}");
    assert!(results[3].is_ok());
}

/// A `5xx` is `validation` only where the request pins it as the forge refusing its body.
#[tokio::test]
async fn a_5xx_is_a_refusal_only_where_it_is_pinned() {
    let refused = || failed(json!({ "kind": "validation", "field": "title" }));
    let (connector, _session, mut peer) = plugin(forge(|_| status(500))).await;
    let pinned = json!({ "refused_body": [500] });
    let results = write(&connector, &mut peer, &["1"], pinned, |_, got| {
        assert_eq!(got["result"]["status"], 500);
        refused()
    })
    .await;
    let validation = Outcome::Validation {
        field: Some("title".into()),
    };
    assert_eq!(results, [Err(validation)]);

    // Elsewhere it is the engine's to name, whatever the connector makes of it: an outage must
    // never read as a deletion.
    for outcome in [
        json!({ "kind": "validation", "field": "title" }),
        json!({ "kind": "not_found" }),
        json!({ "kind": "deleted" }),
        json!({ "kind": "no_access" }),
        json!({ "kind": "protocol_error", "detail": "its answer isn't JSON" }),
    ] {
        let results = write(&connector, &mut peer, &["1"], json!({}), |_, _| {
            failed(outcome.clone())
        })
        .await;
        assert_eq!(results, [Err(Outcome::Unavailable)], "{outcome}");
    }
}

/// PROTO-25: the engine makes the read itself after a `500` whose request names one, and tells
/// the connector what came of the two. One of them never counts as unanswered.
#[tokio::test]
async fn a_checked_500_is_failed_alone_or_unanswered() {
    let check = json!({ "check": { "url": "https://forge.example/user", "bucket": "api" } });
    let transport = |read: u16| {
        forge(move |request| match request.uri().path() {
            "/user" => status(read),
            "/fine" => status(200),
            _ => status(500),
        })
    };
    let (connector, _session, mut peer) = plugin(transport(200)).await;
    let keys = ["repository", "label", "fine"];
    let answer = |key: &str, got: &Value| match key {
        "fine" => written(key),
        _ => {
            assert_eq!(got["error"]["data"], json!({ "kind": "failed_alone" }));
            match key {
                "repository" => failed(json!({ "kind": "namespace_full" })),
                _ => failed(json!({ "kind": "failed_alone" })),
            }
        }
    };
    let results = write(&connector, &mut peer, &keys, check.clone(), answer).await;
    assert_eq!(results[0], Err(Outcome::NamespaceFull));
    assert_eq!(results[1], Err(Outcome::FailedAlone));
    assert!(results[2].is_ok(), "{results:?}");

    let (connector, _session, mut peer) = plugin(transport(503)).await;
    let results = write(&connector, &mut peer, &["label"], check, |_, got| {
        assert_eq!(got["error"]["data"], json!({ "kind": "unanswered" }));
        unanswered()
    })
    .await;
    assert_eq!(results, [Err(Outcome::Unavailable)]);
}

/// Whether the forge failed on a request alone is the engine's to have seen.
#[tokio::test]
async fn a_connector_that_makes_up_failed_alone_gets_a_protocol_error() {
    let (connector, _session, mut peer) = plugin(forge(|_| status(200))).await;
    let results = write(&connector, &mut peer, &["1"], json!({}), |_, _| {
        failed(json!({ "kind": "failed_alone" }))
    })
    .await;
    assert!(is_protocol_error(&results[0]), "{results:?}");

    // With no check to tell its cause, a `500` is the outage it always was.
    let (connector, _session, mut peer) = plugin(forge(|_| status(500))).await;
    let results = write(&connector, &mut peer, &["1"], json!({}), |_, _| {
        failed(json!({ "kind": "failed_alone" }))
    })
    .await;
    assert_eq!(results, [Err(Outcome::Unavailable)]);
}

/// The engine sees requests, not which item each is for: an outcome stands next to an item
/// that owns up to the outage, and not when more requests went unanswered than items say.
#[tokio::test]
async fn an_outcome_stands_where_other_items_account_for_the_outage() {
    let transport = forge(|request| match request.uri().path() {
        "/refused" => status(422),
        _ => status(503),
    });
    let (connector, _session, mut peer) = plugin(transport).await;
    let refused = || failed(json!({ "kind": "validation" }));
    let answer = |key: &str, _: &Value| match key {
        "down" => unanswered(),
        _ => refused(),
    };
    let validation = Err(Outcome::Validation { field: None });
    let keys = ["down", "refused"];
    let results = write(&connector, &mut peer, &keys, json!({}), answer).await;
    assert_eq!(results, [Err(Outcome::Unavailable), validation]);

    let keys = ["down", "claims"];
    let results = write(&connector, &mut peer, &keys, json!({}), answer).await;
    assert_eq!(results, [const { Err(Outcome::Unavailable) }; 2]);
}

/// A connector in another language may have nothing better to say of a request that failed.
#[tokio::test]
async fn a_call_that_fails_without_a_reason_after_an_outage_is_unavailable() {
    for (transport, expected) in [
        (forge(|_| Err(TransportError::Unavailable)), true),
        (forge(|_| status(200)), false),
    ] {
        let (connector, _session, mut peer) = plugin(transport).await;
        let (derived, ()) = tokio::join!(
            connector.derive_path(DerivePath { name: "a".into() }),
            async {
                let call = peer.message().await;
                ask(&mut peer, &call, "a", json!({})).await;
                let error = json!({ "code": -32603, "message": "http.request failed" });
                peer.send(json!({ "jsonrpc": "2.0", "id": call["id"], "error": error }))
                    .await;
            }
        );
        assert_eq!(
            derived == Err(Outcome::Unavailable),
            expected,
            "{derived:?}"
        );
        assert!(expected || matches!(derived, Err(Outcome::ProtocolError { .. })));
    }
}

/// ADR 0012: the item alone.
#[tokio::test]
async fn an_item_that_doesnt_read_fails_alone() {
    let (connector, _session, mut peer) = plugin(forge(|_| status(200))).await;
    let results = write(&connector, &mut peer, &["1", "2"], json!({}), |key, _| {
        let mut item = written(key);
        if key == "1" {
            item["written"]["key"]["key"] = json!(17);
        }
        item
    })
    .await;
    assert_eq!(
        results[0],
        Err(Outcome::ProtocolError {
            detail: "`written.key.key` in item 0 of the connector's answer to `write` isn't \
                     what the schema takes"
                .into()
        })
    );
    assert!(results[1].is_ok());

    // One item too few says nothing of which.
    let (results, ()) = tokio::join!(connector.write(batch(&["1", "2"])), async {
        let call = peer.message().await;
        peer.answer(&call, json!({ "items": [written("1")] })).await;
    });
    assert!(results.iter().all(is_protocol_error), "{results:?}");
    assert_eq!(results.len(), 2);

    // What is around the items is nobody's.
    let (results, ()) = tokio::join!(connector.write(batch(&["1"])), async {
        let call = peer.message().await;
        peer.answer(&call, json!({ "items": [written("1")], "more": 1 }))
            .await;
    });
    assert_eq!(
        results,
        [Err(Outcome::ProtocolError {
            detail: "`more` in the connector's answer to `write` isn't what the schema takes"
                .into()
        })]
    );
}

/// What a request carries, and what its answer brings back.
#[tokio::test]
async fn a_request_crosses_whole_and_so_does_its_answer() {
    type Seen = Arc<Mutex<Vec<(Request<Bytes>, Vec<Cost>)>>>;
    let seen: Seen = Arc::default();
    let forge = {
        let seen = seen.clone();
        forge(move |request| {
            request
                .extensions()
                .get::<Held>()
                .unwrap()
                .record(std::time::Duration::from_millis(1200));
            let index = seen.lock().unwrap().len();
            seen.lock().unwrap().push((request, Vec::new()));
            let costs = seen.clone();
            let answer = Response::builder()
                .status(200)
                .header("etag", "\"x\"")
                .extension(Redirected("https://forge.example/moved".parse().unwrap()))
                .extension(Meter::new(move |cost| {
                    costs.lock().unwrap()[index].1.push(cost);
                }));
            Ok(answer.body(Bytes::from_static(b"\xff\xfe")).unwrap())
        })
    };
    let (connector, _session, mut peer) = plugin(forge).await;
    let more = json!({
        "headers": [{ "name": "accept", "value": "application/json" }],
        "body": { "kind": "text", "text": "{\"a\":\n1}" }
    });
    let results = write(&connector, &mut peer, &["1"], more, |key, got| {
        assert_eq!(
            got["result"],
            json!({
                "exchange": 1,
                "status": 200,
                "headers": [{ "name": "etag", "value": "\"x\"" }],
                "body": { "kind": "base64", "base64": "//4=" },
                "redirected": "https://forge.example/moved",
                "held_ms": 1200
            })
        );
        written(key)
    })
    .await;
    assert!(results[0].is_ok());
    let (request, _) = &seen.lock().unwrap()[0];
    assert_eq!(request.method(), "POST");
    assert_eq!(request.uri(), "https://forge.example/1");
    assert_eq!(request.headers()["accept"], "application/json");
    assert_eq!(request.body(), "{\"a\":\n1}");
    assert_eq!(request.extensions().get::<Bucket>(), Some(&Bucket("api")));
}

#[tokio::test]
async fn a_cost_reaches_the_meter_of_the_answer_it_names() {
    let seen: Arc<Mutex<Vec<Cost>>> = Arc::default();
    let forge = {
        let seen = seen.clone();
        forge(move |_| {
            let seen = seen.clone();
            let meter = Meter::new(move |cost| seen.lock().unwrap().push(cost));
            let mut answer = status(200).unwrap();
            answer.extensions_mut().insert(meter);
            Ok(answer)
        })
    };
    let (connector, _session, mut peer) = plugin(forge).await;
    let (derived, ()) = tokio::join!(
        connector.derive_path(DerivePath { name: "a".into() }),
        async {
            let call = peer.message().await;
            let answer = ask(&mut peer, &call, "a", json!({})).await;
            let exchange = &answer["result"]["exchange"];
            for exchange in [exchange, &json!(99)] {
                let cost = json!({
                    "call": call["id"], "exchange": exchange, "spent": 2, "remaining": 40
                });
                peer.send(json!({ "jsonrpc": "2.0", "method": "http.cost", "params": cost }))
                    .await;
            }
            peer.answer(&call, json!({ "name": "a" })).await;
        }
    );
    assert!(derived.is_ok());
    let cost = Cost {
        spent: Some(2),
        remaining: Some(40),
        ..Cost::default()
    };
    assert_eq!(*seen.lock().unwrap(), [cost]);
}

/// ENG-23: the engine held the request back past the time its work has, and says for how long.
#[tokio::test]
async fn a_request_the_budget_holds_back_says_until_when() {
    let held = forge(|_| Err(TransportError::Held { retry_after: 3600 }));
    let (connector, _session, mut peer) = plugin(held).await;
    let limited = json!({ "kind": "rate_limited", "retry_after": 3600 });
    let results = write(&connector, &mut peer, &["1"], json!({}), |_, got| {
        let data = json!({ "kind": "held", "retry_after": 3600 });
        assert_eq!(got["error"]["data"], data);
        failed(limited.clone())
    })
    .await;
    assert_eq!(
        results,
        [Err(Outcome::RateLimited {
            retry_after: Some(3600)
        })]
    );
}

/// What the engine doesn't send, it says why, and none of it is the forge's silence.
#[tokio::test]
async fn a_request_the_engine_doesnt_send_is_refused() {
    let (connector, _session, mut peer) = plugin(offline()).await;
    let cases = [
        (
            json!({ "bucket": "graphql" }),
            "its bucket isn't one of the manifest",
        ),
        (
            json!({ "method": "GE T" }),
            "its method or its URL can't be one",
        ),
        (
            json!({ "headers": [{ "name": "a b", "value": "c" }] }),
            "one of its headers can't be one",
        ),
    ];
    for (more, reason) in cases {
        write(&connector, &mut peer, &["1"], more, |key, got| {
            let refused = json!({ "kind": "refused", "reason": reason });
            assert_eq!(got["error"]["data"], refused);
            written(key)
        })
        .await;
    }
}

/// A request the schema rejects ends the call it serves: the engine can't tell what it lacks.
#[tokio::test]
async fn a_request_that_doesnt_read_fails_its_call() {
    let (connector, _session, mut peer) = plugin(offline()).await;
    for (more, field) in [
        (json!({ "url": 3 }), "url"),
        (json!({ "refused_body": [404] }), "refused_body[0]"),
        (
            json!({ "body": { "kind": "base64", "base64": "?" } }),
            "body.base64",
        ),
    ] {
        let (derived, ()) = tokio::join!(
            connector.derive_path(DerivePath { name: "a".into() }),
            async {
                let call = peer.message().await;
                let answer = ask(&mut peer, &call, "a", more).await;
                assert_eq!(answer["error"]["code"], -32602);
                // The call is over: what it still says of it is ignored.
                peer.answer(&call, json!({ "name": "a" })).await;
            }
        );
        let Err(Outcome::ProtocolError { detail }) = derived else {
            panic!("a protocol error, not {derived:?}");
        };
        assert!(
            detail.starts_with(&format!("`{field}` in an `http.request` of `derive_path`")),
            "{detail}"
        );
    }
}

/// PROTO-26: nothing but `http.request` is called back, and only for a call in flight.
#[tokio::test]
async fn the_engine_serves_no_other_method_and_no_call_that_ended() {
    let (_connector, _session, mut peer) = plugin(offline()).await;
    peer.send(json!({ "jsonrpc": "2.0", "id": 1, "method": "state.read", "params": {} }))
        .await;
    assert_eq!(peer.message().await["error"]["code"], -32601);
    let params = json!({
        "call": 1, "method": "GET", "url": "https://forge.example/", "bucket": "api"
    });
    peer.send(json!({ "jsonrpc": "2.0", "id": 2, "method": "http.request", "params": params }))
        .await;
    assert_eq!(peer.message().await["error"]["code"], -32600);
}

/// JSON-RPC answers every request: a plugin that waits for one isn't left waiting because the
/// engine gave its call up, or because it answered the call without it.
#[tokio::test]
async fn a_request_whose_call_ended_is_answered() {
    let never = BoxCloneSyncService::new(service_fn(|_| std::future::pending()));
    let (connector, _session, mut peer) = plugin(never).await;
    let request = |call: &Value, id: &str| {
        json!({
            "jsonrpc": "2.0", "id": id, "method": "http.request",
            "params": {
                "call": call["id"], "method": "GET", "url": "https://forge.example/",
                "bucket": "api"
            }
        })
    };
    let arguments = || DerivePath { name: "a".into() };

    let mut given_up = connector.derive_path(arguments());
    let call = tokio::select! {
        _ = &mut given_up => unreachable!("it isn't answered"),
        call = peer.message() => call,
    };
    for id in ["first", "second"] {
        peer.send(request(&call, id)).await;
    }
    let time = std::time::Duration::from_millis(50);
    assert!(tokio::time::timeout(time, given_up).await.is_err());
    for id in ["first", "second"] {
        let refused = peer.message().await;
        assert_eq!(
            (&refused["id"], &refused["error"]["code"]),
            (&json!(id), &json!(-32600))
        );
    }

    let (derived, ()) = tokio::join!(connector.derive_path(arguments()), async {
        let call = peer.message().await;
        peer.send(request(&call, "ignored")).await;
        peer.answer(&call, json!({ "name": "a" })).await;
    });
    assert!(derived.is_ok());
    let refused = peer.message().await;
    assert_eq!(refused["id"], "ignored");
    assert_eq!(refused["error"]["code"], -32600);
}
