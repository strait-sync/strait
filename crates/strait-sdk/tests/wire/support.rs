// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! A scripted peer: the lines it reads and those it writes, one by one, as a plugin written in
//! any language would.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::{Request, Response};
use serde_json::{Value, json};
use strait_sdk::protocol::{Handshake, SurfaceVersion, SurfaceVersions};
use strait_sdk::transport::{HttpService, TransportError};
use strait_sdk::wire::{ConnectError, Session};
use strait_sdk::{Connector, ConnectorContext};
use tokio::io::{
    AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf, duplex, split,
};
use tower::service_fn;
use tower::util::BoxCloneSyncService;

/// How long a test waits for a message that is due.
const PATIENCE: Duration = Duration::from_secs(10);

/// The end of the wire a test plays.
pub struct Peer {
    lines: BufReader<ReadHalf<DuplexStream>>,
    output: WriteHalf<DuplexStream>,
}

impl Peer {
    pub fn new(stream: DuplexStream) -> Peer {
        let (input, output) = split(stream);
        Peer {
            lines: BufReader::new(input),
            output,
        }
    }

    /// The next line as it came, without its newline; none once the other end closed.
    pub async fn line(&mut self) -> Option<String> {
        let mut line = String::new();
        let read = tokio::time::timeout(PATIENCE, self.lines.read_line(&mut line)).await;
        read.expect("the other end says nothing").unwrap();
        line.pop().map(|ended| {
            assert_eq!(ended, '\n', "a message ends with its line");
            line
        })
    }

    /// The next message.
    pub async fn message(&mut self) -> Value {
        let line = self.line().await.expect("the other end closed");
        serde_json::from_str(&line).unwrap()
    }

    /// Writes bytes as they are.
    pub async fn write(&mut self, bytes: &[u8]) {
        self.output.write_all(bytes).await.unwrap();
        self.output.flush().await.unwrap();
    }

    /// Writes one message on its line.
    pub async fn send(&mut self, message: Value) {
        self.write(format!("{message}\n").as_bytes()).await;
    }

    /// Answers a request with a result.
    pub async fn answer(&mut self, request: &Value, result: Value) {
        self.send(json!({ "jsonrpc": "2.0", "id": request["id"], "result": result }))
            .await;
    }
}

/// Lines of a surface, `(major, minor)` each.
pub fn lines(lines: &[(u64, u64)]) -> Vec<SurfaceVersion> {
    let line = |&(major, minor): &(u64, u64)| SurfaceVersion {
        major,
        minor,
        patch: None,
    };
    lines.iter().map(line).collect()
}

pub fn versions(model: &[(u64, u64)], protocol: &[(u64, u64)]) -> SurfaceVersions {
    SurfaceVersions {
        model: lines(model),
        protocol: lines(protocol),
    }
}

/// An engine that speaks these versions.
pub fn engine(model: &[(u64, u64)], protocol: &[(u64, u64)]) -> Handshake {
    Handshake {
        versions: versions(model, protocol),
        ..Handshake::current()
    }
}

/// The manifest of a plugin that speaks `versions`.
pub fn manifest(versions: &SurfaceVersions) -> Value {
    json!({
        "id": "org.example.forge",
        "version": "1.4.0",
        "versions": versions,
        "roles": ["source", "destination"],
        "credential_kinds": [{ "name": "token", "presentation": { "kind": "bearer" } }],
        "buckets": ["api"]
    })
}

/// An engine that opens a connection with `offer`, and the peer that answers its handshake
/// with `manifest`.
pub async fn shake(
    offer: Handshake,
    manifest: Value,
) -> (Result<Session, ConnectError>, Peer, Value) {
    let (ours, theirs) = duplex(64 * 1024);
    let (input, output) = split(ours);
    let mut peer = Peer::new(theirs);
    let (session, shaken) = tokio::join!(Session::connect(input, output, offer), async {
        let request = peer.message().await;
        peer.answer(&request, manifest).await;
        request
    });
    (session, peer, shaken)
}

/// A forge that answers each request as `answer` does.
pub fn forge(
    answer: impl Fn(Request<Bytes>) -> Result<Response<Bytes>, TransportError>
    + Clone
    + Send
    + Sync
    + 'static,
) -> HttpService {
    BoxCloneSyncService::new(service_fn(move |request| {
        let answered = answer(request);
        async move { answered }
    }))
}

/// A forge no test is to reach.
pub fn offline() -> HttpService {
    forge(|request| panic!("{} is requested", request.uri()))
}

pub fn context(transport: HttpService) -> ConnectorContext {
    ConnectorContext {
        instance: "example".into(),
        url: "https://forge.example/".parse().unwrap(),
        credential: "bot".into(),
        credential_kind: "token".into(),
        engine: Handshake::current().capabilities,
        transport,
    }
}

/// A plugin at the protocol minor before the engine's, played by the test, and the engine's
/// connector for it.
pub async fn plugin(transport: HttpService) -> (Arc<dyn Connector>, Session, Peer) {
    let speaks = versions(&[(1, 0)], &[(2, 4)]);
    let offer = engine(&[(1, 0)], &[(1, 9), (2, 5)]);
    let (session, peer, _) = shake(offer, manifest(&speaks)).await;
    let session = session.unwrap();
    (session.connector(context(transport)), session, peer)
}
