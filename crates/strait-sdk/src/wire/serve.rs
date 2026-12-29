// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The server harness (PROTO-21): any [`Connector`] behind the protocol, over the standard
//! input and output of its process.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use futures_util::FutureExt;
use http::{Request, Response, StatusCode};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tower::service_fn;
use tower::util::BoxCloneSyncService;
use url::Url;

use super::http::{
    Body, body_from_wire, body_to_wire, cost_to_wire, headers_from_wire, headers_to_wire,
};
use super::message::{self, Crash, Message, Messages, RpcError, code, value};
use super::{HANDSHAKE, HTTP_COST, HTTP_REQUEST};
use crate::blob::BlobBody;
use crate::protocol::{
    Call, CallAnswer, ComposedTexts, Connection, EngineCapabilities, Failure, HttpCheck,
    HttpFailure, HttpRequest, HttpResponse, ItemResult, KeysArguments, Manifest, Outcome, PageUrl,
    ParsedTexts, ProbeAnswer, ProbeArguments, ReadAnswer, ReadArguments, WriteAnswer, Written,
};
use crate::request::uri;
use crate::transport::{
    Bucket, Check, Held, HttpService, Meter, Redirected, RefusedBody, TransportError,
};
use crate::{Connector, ConnectorContext};

tokio::task_local! {
    /// The id of the call a task serves, which each of its requests to the forge names.
    static CALL: u64;
}

/// Serves a connector until the engine closes its end: the whole of a Rust plugin's `main`,
/// with `tokio::io::stdin` and `tokio::io::stdout`. Nothing else may write to the output,
/// where every line is a message: logs go to the standard error (PROTO-19).
///
/// `start` makes a connector for one instance and credential, the first time a call names
/// them, and the harness keeps it. Calls are served side by side. A request to the forge is
/// sent while the call it serves is in flight, so a connector makes none from a task of its
/// own.
///
/// It answers the crash that ended it, when the engine sent something that is no message.
pub async fn serve<R, W>(
    manifest: Manifest,
    start: impl Fn(ConnectorContext) -> Arc<dyn Connector>,
    input: R,
    output: W,
) -> Result<(), Crash>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (lines, written) = mpsc::unbounded_channel();
    let writer = tokio::spawn(message::write(output, written));
    let engine = Engine {
        lines: lines.clone(),
        requests: Arc::default(),
    };
    let ended = Serving {
        manifest,
        start,
        engine,
        capabilities: None,
        connectors: HashMap::new(),
        calls: JoinSet::new(),
    }
    .run(Messages::new(input))
    .await;
    // What was answered is written first. An engine that no longer reads it closes its own end
    // too, which is what ends this one.
    let _ = lines.send(None);
    let _ = writer.await;
    match ended {
        Crash::Closed => Ok(()),
        crash => Err(crash),
    }
}

struct Serving<S> {
    manifest: Manifest,
    start: S,
    engine: Engine,
    /// What the engine can do, once it said it.
    capabilities: Option<EngineCapabilities>,
    /// The connectors started, by what their calls name.
    connectors: HashMap<String, Arc<dyn Connector>>,
    calls: JoinSet<()>,
}

impl<S: Fn(ConnectorContext) -> Arc<dyn Connector>> Serving<S> {
    async fn run<R: AsyncRead + Unpin>(mut self, mut messages: Messages<R>) -> Crash {
        loop {
            let message = tokio::select! {
                message = messages.next() => message,
                Some(_) = self.calls.join_next() => continue,
            };
            match message {
                Err(crash) => return crash,
                Ok(Message::Request { id, method, params }) => self.called(id, &method, params),
                Ok(Message::Answer { id, result }) => self.engine.answered(&id, result),
                // JSON-RPC has a notification nobody knows ignored.
                Ok(Message::Notification { .. }) => {}
            }
        }
    }

    /// Serves a call, or says why not.
    fn called(&mut self, id: Value, method: &str, params: Value) {
        if let Err(error) = self.start_call(&id, method, params) {
            self.engine.send(message::answer(&id, Err(error)));
        }
    }

    fn start_call(&mut self, id: &Value, method: &str, params: Value) -> Result<(), RpcError> {
        if !Call::METHODS.contains(&method) {
            return Err(RpcError::new(
                code::METHOD_NOT_FOUND,
                "it is none of the protocol's operations",
            ));
        }
        if method == HANDSHAKE {
            // Whatever else a newer engine says is no reason to fail: the versions decide.
            let capabilities = params.get("capabilities").cloned().unwrap_or_default();
            self.capabilities = Some(EngineCapabilities {
                costs: capabilities.get("costs").and_then(Value::as_bool),
            });
            let manifest = value(&self.manifest);
            self.engine.send(message::answer(id, Ok(manifest)));
            return Ok(());
        }
        let Some(capabilities) = &self.capabilities else {
            return Err(RpcError::new(
                code::INVALID_REQUEST,
                "the first call is `handshake`",
            ));
        };
        let number = id.as_u64().ok_or_else(|| {
            RpcError::new(code::INVALID_REQUEST, "the id of a call is a whole number")
        })?;
        // Which of the two doesn't read, and never what it holds (PROTO-7).
        let invalid = |reason: &str| RpcError::new(code::INVALID_PARAMS, reason);
        let part = |name: &str| params.get(name).cloned().unwrap_or_default();
        let connection: Connection = serde_json::from_value(part("connection"))
            .map_err(|_| invalid("its `connection` doesn't read"))?;
        let call: Call =
            serde_json::from_value(json!({ "tag": method, "data": part("arguments") }))
                .map_err(|_| invalid("its `arguments` don't read"))?;
        let key = value(&connection).to_string();
        let connector = match self.connectors.get(&key) {
            Some(connector) => connector.clone(),
            None => {
                let url = Url::parse(&connection.url)
                    .map_err(|_| invalid("its `connection.url` isn't a URL"))?;
                let connector = (self.start)(ConnectorContext {
                    instance: connection.instance,
                    url,
                    credential: connection.credential,
                    credential_kind: connection.credential_kind,
                    engine: capabilities.clone(),
                    transport: self.engine.transport(capabilities),
                });
                self.connectors.insert(key, connector.clone());
                connector
            }
        };
        let (engine, id) = (self.engine.clone(), id.clone());
        self.calls.spawn(CALL.scope(number, async move {
            let answered = AssertUnwindSafe(dispatch(&*connector, call)).catch_unwind();
            let result = match answered.await {
                // A call answers as its tag says, and its result alone crosses.
                Ok(Ok(answer)) => Ok(value(answer)["data"].take()),
                Ok(Err(outcome)) => Err(RpcError::failed(failure(outcome))),
                Err(_) => Err(RpcError::new(code::INTERNAL, "the connector panicked")),
            };
            engine.send(message::answer(&id, result));
        }));
        Ok(())
    }
}

/// Why a call has no result, as it crosses: a request the forge left unanswered is no outcome
/// a connector assigns (PROTO-25).
fn failure(outcome: Outcome) -> Failure {
    match outcome {
        Outcome::Unavailable => Failure::Unanswered,
        outcome => Failure::Outcome(outcome),
    }
}

fn item(result: Result<Written, Outcome>) -> ItemResult {
    match result {
        Ok(mut written) => {
            let unanswered = written.unfinished == Some(Outcome::Unavailable);
            if unanswered {
                written.unfinished = None;
            }
            ItemResult::Written {
                written,
                unanswered: unanswered.then_some(true),
            }
        }
        Err(outcome) => ItemResult::Failed {
            failure: failure(outcome),
        },
    }
}

async fn dispatch(connector: &dyn Connector, call: Call) -> Result<CallAnswer, Outcome> {
    Ok(match call {
        Call::Handshake(_) => CallAnswer::Handshake(connector.manifest()),
        Call::Probe(ProbeArguments::Namespace(namespace)) => {
            CallAnswer::Probe(ProbeAnswer::Namespace(connector.probe(&namespace).await?))
        }
        Call::Probe(ProbeArguments::Container(arguments)) => CallAnswer::Probe(
            ProbeAnswer::Container(connector.probe_container(arguments).await?),
        ),
        Call::ProbeTechniques(arguments) => {
            CallAnswer::ProbeTechniques(connector.probe_techniques(arguments).await?)
        }
        Call::Detect(arguments) => {
            let (namespace, cursor) = (&arguments.namespace, arguments.cursor.as_ref());
            CallAnswer::Detect(
                connector
                    .detect(namespace, cursor, &arguments.known)
                    .await?,
            )
        }
        Call::Estimate(pass) => CallAnswer::Estimate(connector.estimate(pass).await?),
        Call::List(arguments) => CallAnswer::List(connector.list(arguments).await?),
        Call::Keys(KeysArguments::Source(arguments)) => {
            CallAnswer::Keys(connector.keys(arguments).await?)
        }
        Call::Keys(KeysArguments::Destination(arguments)) => {
            CallAnswer::Keys(connector.keys_in(arguments).await?)
        }
        Call::Actors(arguments) => CallAnswer::Actors(connector.actors(arguments).await?),
        Call::CursorNow(arguments) => CallAnswer::CursorNow(connector.cursor_now(arguments).await?),
        Call::Read(ReadArguments::Source(arguments)) => {
            CallAnswer::Read(ReadAnswer::Source(connector.read(arguments).await?))
        }
        Call::Read(ReadArguments::Destination(arguments)) => CallAnswer::Read(
            ReadAnswer::Destination(connector.read_copy(arguments).await?),
        ),
        Call::Carriers(arguments) => CallAnswer::Carriers(connector.carriers(arguments).await?),
        Call::Find(arguments) => CallAnswer::Find(connector.find(arguments).await?),
        Call::Write(batch) => {
            let results = connector.write(batch.items).await;
            CallAnswer::Write(WriteAnswer {
                items: results.into_iter().map(item).collect(),
            })
        }
        Call::BlobSource(arguments) => {
            CallAnswer::BlobSource(connector.blob_source(arguments).await?)
        }
        Call::BlobUpload(arguments) => {
            CallAnswer::BlobUpload(item(connector.blob_upload(arguments).await))
        }
        Call::DerivePath(arguments) => {
            CallAnswer::DerivePath(connector.derive_path(arguments).await?)
        }
        Call::GitRemote(arguments) => {
            let remote = connector.git_remote(&arguments.repository, arguments.side);
            CallAnswer::GitRemote(remote.await?)
        }
        Call::Parse(arguments) => CallAnswer::Parse(ParsedTexts {
            texts: connector.parse(arguments).await?,
        }),
        Call::Compose(arguments) => CallAnswer::Compose(ComposedTexts {
            texts: connector.compose(arguments).await?,
        }),
        Call::UrlOf(object) => CallAnswer::UrlOf(PageUrl {
            url: uri(&connector.url_of(&object).await?),
        }),
    })
}

type Answered = Result<Value, RpcError>;

/// The engine, as the connector calls it back.
#[derive(Clone)]
struct Engine {
    lines: mpsc::UnboundedSender<Option<String>>,
    requests: Arc<Mutex<Requests>>,
}

/// The requests the engine has yet to answer.
#[derive(Default)]
struct Requests {
    next: u64,
    waiting: HashMap<u64, oneshot::Sender<Answered>>,
}

impl Engine {
    fn send(&self, line: String) {
        // Nobody reads any more: the engine is gone, and the input's end says so.
        let _ = self.lines.send(Some(line));
    }

    fn requests(&self) -> std::sync::MutexGuard<'_, Requests> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn answered(&self, id: &Value, result: Answered) {
        let waiting = id
            .as_u64()
            .and_then(|id| self.requests().waiting.remove(&id));
        if let Some(waiting) = waiting {
            // The call it served may have ended without it.
            let _ = waiting.send(result);
        }
    }

    /// The transport a connector is given: each request is a call back to the engine.
    fn transport(&self, capabilities: &EngineCapabilities) -> HttpService {
        let (engine, costs) = (self.clone(), capabilities.costs == Some(true));
        BoxCloneSyncService::new(service_fn(move |request| {
            let engine = engine.clone();
            // The task that polls it serves the call, whichever task a client built the request in.
            async move { engine.request(request, costs).await }
        }))
    }

    async fn request(
        &self,
        request: Request<Bytes>,
        costs: bool,
    ) -> Result<Response<Bytes>, TransportError> {
        let invalid = |reason: &str| TransportError::Invalid(reason.to_string());
        let call = CALL
            .try_with(|call| *call)
            .map_err(|_| invalid("it serves no call in flight"))?;
        let (mut parts, body) = request.into_parts();
        let url = parts.uri.to_string();
        let url = Url::parse(&url).map_err(|_| invalid("its URL can't be one"))?;
        let bucket = parts.extensions.get::<Bucket>().copied();
        let bucket = bucket.ok_or(TransportError::NoBucket)?;
        let refused = parts.extensions.get::<RefusedBody>();
        let refused = refused.map_or_else(Default::default, |pinned| pinned.0.clone());
        let held = parts.extensions.get::<Held>().cloned();
        // The engine makes it, where the connector's own `send` does in process (PROTO-25).
        let check = parts.extensions.get::<Check>().map(check_to_wire);
        let check = check.transpose()?;
        let params = value(HttpRequest {
            call,
            method: parts.method.to_string(),
            url: uri(&url),
            headers: headers_to_wire(&parts.headers),
            body: match parts.extensions.remove::<BlobBody>() {
                Some(upload) => Some(super::http::upload_to_wire(upload)),
                None => body_to_wire(&body),
            },
            bucket: bucket.0.to_string(),
            refused_body: refused
                .iter()
                .map(|status| status.as_u16().into())
                .collect(),
            check,
        });

        let (answer, waiting) = oneshot::channel();
        let id = {
            let mut requests = self.requests();
            requests.next += 1;
            let id = requests.next;
            requests.waiting.insert(id, answer);
            id
        };
        let _forget = Forget(self, id);
        self.send(message::request(id, HTTP_REQUEST, params));
        let answered = waiting.await.map_err(|_| TransportError::Unavailable)?;
        let answer: HttpResponse = match answered {
            Ok(answer) => serde_json::from_value(answer)
                .map_err(|_| invalid("the engine's answer doesn't read"))?,
            Err(error) => return Err(not_sent(error)),
        };

        if let Some(held) = held {
            held.record(Duration::from_millis(answer.held_ms.unwrap_or(0)));
        }
        let status = u16::try_from(answer.status).ok();
        let status = status
            .and_then(|status| StatusCode::from_u16(status).ok())
            .ok_or_else(|| invalid("the engine's answer has no status"))?;
        // The engine assigns `unavailable` to it, as it does in process, and the connector
        // may only say otherwise of one the kit pins (PROTO-25).
        if status.is_server_error() && !refused.contains(&status) {
            return Err(TransportError::Unavailable);
        }
        let Ok(Body::Bytes(body)) = body_from_wire(answer.body) else {
            return Err(invalid("the engine's answer has no body that reads"));
        };
        let mut response = Response::new(body);
        *response.status_mut() = status;
        *response.headers_mut() = headers_from_wire(answer.headers)
            .ok_or_else(|| invalid("the engine's answer has a header that doesn't read"))?;
        let extensions = response.extensions_mut();
        if let Some(from) = answer.redirected.and_then(|from| Url::parse(&from).ok()) {
            extensions.insert(Redirected(from));
        }
        if costs {
            let (engine, exchange) = (self.clone(), answer.exchange);
            extensions.insert(Meter::new(move |cost| {
                let cost = cost_to_wire(call, exchange, cost);
                engine.send(message::notification(HTTP_COST, value(cost)));
            }));
        }
        Ok(response)
    }
}

/// Stops waiting for an answer whose request was given up.
struct Forget<'a>(&'a Engine, u64);

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.0.requests().waiting.remove(&self.1);
    }
}

fn check_to_wire(Check(read): &Check) -> Result<HttpCheck, TransportError> {
    let url = Url::parse(&read.uri().to_string());
    let url = url.map_err(|_| TransportError::Invalid("its check's URL can't be one".into()))?;
    let bucket = read.extensions().get::<Bucket>();
    Ok(HttpCheck {
        url: uri(&url),
        headers: headers_to_wire(read.headers()),
        bucket: bucket.ok_or(TransportError::NoBucket)?.0.to_string(),
    })
}

fn not_sent(error: RpcError) -> TransportError {
    let failure = error.data.map(serde_json::from_value::<HttpFailure>);
    match failure {
        Some(Ok(HttpFailure::Unanswered)) => TransportError::Unavailable,
        Some(Ok(HttpFailure::FailedAlone)) => TransportError::FailedAlone,
        Some(Ok(HttpFailure::Held { retry_after })) => TransportError::Held { retry_after },
        Some(Ok(HttpFailure::Refused { reason })) => TransportError::Invalid(reason),
        _ => TransportError::Invalid(error.message),
    }
}
