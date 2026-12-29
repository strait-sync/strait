// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! A Rust connector behind the SDK's harness (PROTO-21), called by the engine's client: it is
//! given what it is given in process, and answers the same.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use http::{Request, Response, StatusCode};
use serde_json::{Value, json};
use strait_sdk::blob::BlobBody;
use strait_sdk::protocol::{
    Blob, Cursor, CursorNow, DerivePath, DerivedPath, EngineCapabilities, Handshake, Manifest,
    ObjectPath, Outcome, SurfaceVersions,
};
use strait_sdk::transport::{
    Bucket, Check, Cost, Held, HttpService, Meter, Redirected, RefusedBody, TransportError, report,
    send,
};
use strait_sdk::wire::{Crash, Session, serve};
use strait_sdk::{Connector, ConnectorContext};
use tokio::io::{duplex, split};
use tokio::task::JoinHandle;
use url::Url;

use crate::support::{self, Peer, context, forge, offline};

/// A connector whose `derive_path` does what the name says, and answers what came of it.
struct Sample(ConnectorContext);

impl Sample {
    async fn get(&self, prepare: impl FnOnce(&mut Request<Bytes>)) -> Result<String, Outcome> {
        let mut request = Request::get("https://forge.example/version")
            .body(Bytes::new())
            .unwrap();
        request.extensions_mut().insert(Bucket("api"));
        prepare(&mut request);
        let answer = send(&self.0.transport, request).await?;
        report(
            &answer,
            Cost {
                spent: Some(3),
                ..Cost::default()
            },
        );
        let from = answer.extensions().get::<Redirected>();
        let from = from.map_or("where it was asked", |from| from.0.path());
        let status = answer.status().as_u16();
        let body = String::from_utf8_lossy(answer.body()).into_owned();
        Ok(format!("{status} {body} from {from}"))
    }
}

#[async_trait]
impl Connector for Sample {
    fn manifest(&self) -> Manifest {
        manifest()
    }

    async fn derive_path(&self, arguments: DerivePath) -> Result<DerivedPath, Outcome> {
        let name = match &arguments.name[..] {
            "context" => {
                let ConnectorContext {
                    instance,
                    url,
                    credential,
                    credential_kind,
                    engine,
                    ..
                } = &self.0;
                format!(
                    "{instance} {url} {credential} {credential_kind} {:?}",
                    engine.costs
                )
            }
            "get" => self.get(|_| ()).await?,
            "pinned" => {
                let pinned = RefusedBody(vec![StatusCode::BAD_GATEWAY].into());
                self.get(|request| drop(request.extensions_mut().insert(pinned)))
                    .await?
            }
            "checked" => {
                let mut read = Request::get("https://forge.example/user")
                    .header("accept", "application/json")
                    .body(Bytes::new())
                    .unwrap();
                read.extensions_mut().insert(Bucket("api"));
                self.get(|request| drop(request.extensions_mut().insert(Check(read))))
                    .await?
            }
            "held" => {
                let held = Held::new();
                let extension = held.clone();
                self.get(|request| drop(request.extensions_mut().insert(extension)))
                    .await?;
                format!("{:?}", held.get())
            }
            "query" => {
                self.get(|request| {
                    *request.uri_mut() = "https://forge.example/a?labels[]=b".parse().unwrap();
                })
                .await?
            }
            "upload" => {
                let upload = BlobBody {
                    before: Bytes::from_static(b"\r\n--b"),
                    blob: Blob {
                        id: "5f".into(),
                        size: 10,
                    },
                    after: Bytes::from_static(b"\xff"),
                };
                self.get(|request| drop(request.extensions_mut().insert(upload)))
                    .await?
            }
            "elsewhere" => {
                let transport = self.0.transport.clone();
                let sent = tokio::spawn(async move {
                    let request = Request::get("https://forge.example/");
                    let mut request = request.body(Bytes::new()).unwrap();
                    request.extensions_mut().insert(Bucket("api"));
                    send(&transport, request).await
                });
                format!("{}", sent.await.unwrap().unwrap_err())
            }
            "made up" => return Err(Outcome::Unavailable),
            "never" => std::future::pending().await,
            "panic" => panic!("on purpose"),
            other => other.to_string(),
        };
        Ok(DerivedPath { name })
    }

    async fn url_of(&self, _: &ObjectPath) -> Result<Url, Outcome> {
        Ok("https://forge.example/pages/[slug].tsx".parse().unwrap())
    }

    async fn cursor_now(&self, _: CursorNow) -> Result<Cursor, Outcome> {
        Err(Outcome::CursorUnusable)
    }
}

fn manifest() -> Manifest {
    serde_json::from_value(support::manifest(&SurfaceVersions::current())).unwrap()
}

type Served = JoinHandle<Result<(), Crash>>;

/// The sample behind the harness, with the contexts it was started with.
fn harness() -> (tokio::io::DuplexStream, Served, Arc<Mutex<Vec<String>>>) {
    let (ours, theirs) = duplex(64 * 1024);
    let started: Arc<Mutex<Vec<String>>> = Arc::default();
    let starts = started.clone();
    let start = move |context: ConnectorContext| -> Arc<dyn Connector> {
        starts.lock().unwrap().push(context.credential.clone());
        Arc::new(Sample(context))
    };
    let (input, output) = split(theirs);
    let served = tokio::spawn(serve(manifest(), start, input, output));
    (ours, served, started)
}

async fn session() -> (Session, Served, Arc<Mutex<Vec<String>>>) {
    let (stream, served, started) = harness();
    let (input, output) = split(stream);
    let session = Session::connect(input, output, Handshake::current()).await;
    (session.unwrap(), served, started)
}

async fn ask(connector: &Arc<dyn Connector>, name: &str) -> Result<String, Outcome> {
    let derived = connector
        .derive_path(DerivePath { name: name.into() })
        .await;
    derived.map(|derived| derived.name)
}

/// What the sample answers when its forge does as `transport`.
async fn asked(transport: HttpService, name: &str) -> Result<String, Outcome> {
    let (session, _served, _) = session().await;
    ask(&session.connector(context(transport)), name).await
}

fn answers(status: u16) -> HttpService {
    forge(move |_| {
        let answer = Response::builder().status(status);
        Ok(answer.body(Bytes::from_static(b"body")).unwrap())
    })
}

/// PROTO-A10: the engine's capabilities with the rest of what a connector is started with.
#[tokio::test]
async fn a_connector_is_started_once_for_each_instance_and_credential() {
    let (session, served, started) = session().await;
    assert_eq!(session.manifest(), &manifest());
    let bot = session.connector(context(offline()));
    let admin = session.connector(ConnectorContext {
        credential: "admin".into(),
        ..context(offline())
    });
    let shown = "example https://forge.example/ bot token Some(true)";
    assert_eq!(ask(&bot, "context").await.unwrap(), shown);
    for _ in 0..2 {
        assert!(ask(&admin, "context").await.unwrap().contains(" admin "));
        assert!(ask(&bot, "context").await.unwrap().contains(" bot "));
    }
    assert_eq!(*started.lock().unwrap(), ["bot", "admin"]);

    drop((session, bot, admin));
    assert_eq!(served.await.unwrap(), Ok(()), "it ends with its input");
}

#[tokio::test]
async fn a_connectors_requests_and_their_answers_are_what_they_are_in_process() {
    let get = asked(answers(200), "get").await;
    assert_eq!(get.unwrap(), "200 body from where it was asked");
    let client_error = asked(answers(404), "get").await;
    assert_eq!(client_error.unwrap(), "404 body from where it was asked");

    // PROTO-25: a `5xx` is the engine's to judge, but where the request pins it.
    assert_eq!(asked(answers(502), "get").await, Err(Outcome::Unavailable));
    let pinned = asked(answers(502), "pinned").await;
    assert_eq!(pinned.unwrap(), "502 body from where it was asked");
    let unpinned = asked(answers(503), "pinned").await;
    assert_eq!(unpinned, Err(Outcome::Unavailable));

    let silent = forge(|_| Err(TransportError::Unavailable));
    assert_eq!(asked(silent, "get").await, Err(Outcome::Unavailable));
    let held = forge(|_| Err(TransportError::Held { retry_after: 9 }));
    assert_eq!(
        asked(held, "get").await,
        Err(Outcome::RateLimited {
            retry_after: Some(9)
        })
    );
    let refused = forge(|_| Err(TransportError::Invalid("no such host".into())));
    let Err(Outcome::ProtocolError { detail }) = asked(refused, "get").await else {
        panic!("a request the engine won't send is no answer of the forge");
    };
    assert!(detail.contains("no such host"), "{detail}");

    let redirected = forge(|_| {
        let from = Redirected("https://forge.example/moved".parse().unwrap());
        Ok(Response::builder()
            .extension(from)
            .body(Bytes::new())
            .unwrap())
    });
    assert_eq!(asked(redirected, "get").await.unwrap(), "200  from /moved");

    let slow = forge(|request| {
        let held = request.extensions().get::<Held>().unwrap();
        held.record(Duration::from_millis(1200));
        Ok(Response::new(Bytes::new()))
    });
    assert_eq!(asked(slow, "held").await.unwrap(), "1.2s");
}

/// PROTO-25: the read after a `500` is what it is in process, and the engine makes it.
#[tokio::test]
async fn a_checked_500_comes_to_the_same_as_in_process() {
    for (write, read, expected) in [
        (500, 200, Err(Outcome::FailedAlone)),
        (500, 404, Err(Outcome::FailedAlone)),
        (500, 502, Err(Outcome::Unavailable)),
        // Unavailable at once, with no read after it.
        (503, 200, Err(Outcome::Unavailable)),
        (201, 200, Ok("201 body from where it was asked".to_string())),
    ] {
        let seen: Arc<Mutex<Vec<Request<Bytes>>>> = Arc::default();
        let recorder = seen.clone();
        let answering = move |request: Request<Bytes>| {
            let status = match request.uri().path() {
                "/user" => read,
                _ => write,
            };
            recorder.lock().unwrap().push(request);
            let answer = Response::builder().status(status);
            Ok(answer.body(Bytes::from_static(b"body")).unwrap())
        };
        let answered = asked(forge(answering), "checked").await;
        assert_eq!(answered, expected, "{write} then {read}");
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), if write == 500 { 2 } else { 1 }, "{write}");
        if let Some(read) = seen.get(1) {
            assert_eq!(read.uri(), "https://forge.example/user");
            assert_eq!(read.headers()["accept"], "application/json");
            assert_eq!(read.extensions().get(), Some(&Bucket("api")));
        }
    }
}

/// PROTO-7: a URL is written as the schema's `uri` is, whatever Rust's own parsers let through.
#[tokio::test]
async fn a_url_crosses_as_a_uri() {
    let forge = forge(|request| {
        assert_eq!(request.uri(), "https://forge.example/a?labels%5B%5D=b");
        let from = Redirected("https://forge.example/[moved]".parse().unwrap());
        Ok(Response::builder()
            .extension(from)
            .body(Bytes::new())
            .unwrap())
    });
    let (session, _served, _) = session().await;
    let connector = session.connector(ConnectorContext {
        url: "https://forge.example/[a]/".parse().unwrap(),
        ..context(forge)
    });
    let asked = ask(&connector, "query").await;
    assert_eq!(asked.unwrap(), "200  from /%5Bmoved%5D");
    let page = ObjectPath::Account {
        login: "ada".into(),
    };
    let page = connector.url_of(&page).await.unwrap();
    assert_eq!(page.as_str(), "https://forge.example/pages/%5Bslug%5D.tsx");
}

/// PROTO-24: the handle crosses, and the engine reads the bytes where it holds them.
#[tokio::test]
async fn an_upload_names_its_bytes() {
    let uploaded: Arc<Mutex<Option<BlobBody>>> = Arc::default();
    let seen = uploaded.clone();
    let forge = forge(move |request| {
        *seen.lock().unwrap() = request.extensions().get::<BlobBody>().cloned();
        Ok(Response::new(Bytes::new()))
    });
    asked(forge, "upload").await.unwrap();
    let uploaded = uploaded.lock().unwrap().clone().unwrap();
    assert_eq!(uploaded.before, "\r\n--b");
    assert_eq!(uploaded.after, &b"\xff"[..]);
    assert_eq!((&uploaded.blob.id[..], uploaded.blob.size), ("5f", 10));
}

/// PROTO-22: to an engine that takes it, and to no other.
#[tokio::test]
async fn a_cost_is_reported_to_an_engine_that_takes_it() {
    for (costs, reported) in [(Some(true), 1), (None, 0)] {
        let seen: Arc<Mutex<Vec<Cost>>> = Arc::default();
        let costs_seen = seen.clone();
        let forge = forge(move |_| {
            let seen = costs_seen.clone();
            let meter = Meter::new(move |cost| seen.lock().unwrap().push(cost));
            Ok(Response::builder()
                .extension(meter)
                .body(Bytes::new())
                .unwrap())
        });
        let (stream, _served, _) = harness();
        let (input, output) = split(stream);
        let offer = Handshake {
            capabilities: EngineCapabilities { costs },
            ..Handshake::current()
        };
        let session = Session::connect(input, output, offer).await.unwrap();
        ask(&session.connector(context(forge)), "get")
            .await
            .unwrap();
        assert_eq!(seen.lock().unwrap().len(), reported, "{costs:?}");
    }
}

/// Saying that no answer came is for a request that met none.
#[tokio::test]
async fn an_unavailable_a_connector_makes_up_is_a_protocol_error() {
    let made_up = asked(offline(), "made up").await;
    assert!(
        matches!(made_up, Err(Outcome::ProtocolError { .. })),
        "{made_up:?}"
    );
}

#[tokio::test]
async fn a_request_outside_a_call_is_not_sent() {
    let sent = asked(offline(), "elsewhere").await.unwrap();
    assert!(sent.contains("it serves no call in flight"), "{sent}");
}

#[tokio::test]
async fn a_call_that_panics_or_never_ends_leaves_the_others_alone() {
    let (session, served, _) = session().await;
    let connector = session.connector(context(offline()));
    let never = ask(&connector, "never");
    let (never, ()) = tokio::join!(
        tokio::time::timeout(Duration::from_millis(50), never),
        async {
            let panicked = ask(&connector, "panic").await;
            assert!(matches!(panicked, Err(Outcome::ProtocolError { .. })));
            assert_eq!(ask(&connector, "still here").await.unwrap(), "still here");
        }
    );
    assert!(never.is_err());
    // The engine leaves with a call in flight.
    drop((session, connector));
    let ended = tokio::time::timeout(Duration::from_secs(5), served).await;
    assert_eq!(ended.expect("it ends").unwrap(), Ok(()));
}

/// An operation outside the connector's roles, and an outcome of its own.
#[tokio::test]
async fn an_outcome_crosses_as_it_is() {
    let (session, _served, _) = session().await;
    let connector = session.connector(context(offline()));
    let now = serde_json::from_value(json!({
        "kind": "issue",
        "repository": { "instance": "example", "kind": "repository", "key": "7" },
        "path": { "owner": "acme", "name": "widgets" }
    }));
    let unusable = connector.cursor_now(now.unwrap()).await;
    assert_eq!(unusable, Err(Outcome::CursorUnusable));
    let refused = connector.write(Vec::new()).await;
    assert_eq!(refused, []);
}

/// PROTO-26: there is no escape hatch.
#[tokio::test]
async fn a_method_outside_the_operations_is_refused() {
    let (stream, _served, _) = harness();
    let mut engine = Peer::new(stream);
    let mut error = async |method: &str, params: Value| {
        engine
            .send(json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }))
            .await;
        engine.message().await["error"]["code"].take()
    };
    let connection = json!({
        "instance": "example", "url": "https://forge.example/",
        "credential": "bot", "credential_kind": "token"
    });
    let call = |arguments: Value| json!({ "connection": connection, "arguments": arguments });
    let derive = call(json!({ "name": "a" }));
    assert_eq!(
        error("derive_path", derive.clone()).await,
        -32600,
        "no handshake yet"
    );
    let handshake = serde_json::to_value(Handshake::current()).unwrap();
    assert_eq!(error("handshake", handshake).await, Value::Null);
    for method in [
        "raw_request",
        "probe_container",
        "http.request",
        "Derive_path",
    ] {
        assert_eq!(error(method, derive.clone()).await, -32601, "{method}");
    }
    assert_eq!(error("derive_path", call(json!({}))).await, -32602);
    assert_eq!(
        error("derive_path", json!({ "arguments": { "name": "a" } })).await,
        -32602
    );
    assert_eq!(error("derive_path", derive).await, Value::Null);
}

/// A newer engine may say more of itself than this harness knows.
#[tokio::test]
async fn a_handshake_with_more_in_it_is_answered() {
    let (stream, served, _) = harness();
    let mut engine = Peer::new(stream);
    let mut shaking = serde_json::to_value(Handshake::current()).unwrap();
    shaking["capabilities"]["streams"] = json!({ "deep": true });
    engine
        .send(json!({ "jsonrpc": "2.0", "id": "a", "method": "handshake", "params": shaking }))
        .await;
    let answer = engine.message().await;
    assert_eq!(answer["id"], "a");
    assert_eq!(answer["result"]["id"], "org.example.forge");

    engine.write(b"not a message\n").await;
    assert_eq!(served.await.unwrap(), Err(Crash::NotAMessage));
}

/// A call the engine gave up ends here too, once the request it waits for is refused.
#[tokio::test]
async fn a_call_ends_with_the_refusal_of_its_request() {
    let (stream, _served, _) = harness();
    let mut engine = Peer::new(stream);
    let handshake = serde_json::to_value(Handshake::current()).unwrap();
    let call = json!({
        "connection": {
            "instance": "example", "url": "https://forge.example/",
            "credential": "bot", "credential_kind": "token"
        },
        "arguments": { "name": "get" }
    });
    for (id, method, params) in [(1, "handshake", handshake), (2, "derive_path", call)] {
        engine
            .send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await;
    }
    engine.message().await;
    let request = engine.message().await;
    assert_eq!(request["method"], "http.request");
    let refused = json!({ "code": -32600, "message": "it serves no call in flight" });
    engine
        .send(json!({ "jsonrpc": "2.0", "id": request["id"], "error": refused }))
        .await;
    let ended = engine.message().await;
    assert_eq!(ended["id"], 2);
    assert_eq!(ended["error"]["data"]["outcome"]["kind"], "protocol_error");
}
