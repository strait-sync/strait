// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! One instance and credential of a connector in another process, as the engine calls it.

use std::cell::Cell;
use std::collections::HashMap;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use http::{Request, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::Url;

use super::super::contract::{CONTRACT, Misread, Side as Of};
use super::super::http::{Body, body_from_wire, body_to_wire, headers_from_wire, headers_to_wire};
use super::super::message::{self, RpcError, code, value};
use super::{Event, Session, interned, params};
use crate::protocol::{
    Actors, ActorsFound, BlobRequest, BlobSource, BlobUpload, CandidatesFound, Carriers,
    CarriersFound, Compose, Composed, ComposedTexts, Connection, Cursor, CursorNow, DerivePath,
    DerivedPath, Detect, Detection, Estimate, Failure, Find, GitRemote, GitRemoteArguments,
    HttpCost, HttpFailure, HttpRequest, HttpResponse, ItemResult, Keys, KeysArguments, KeysFound,
    KeysIn, Known, List, Listed, Manifest, Namespace, ObjectPath, Outcome, PageUrl, Parse, Parsed,
    ParsedTexts, Pass, Probe, ProbeAnswer, ProbeArguments, ProbeContainer, ProbeTechniques,
    ProbedContainer, ProbedTechniques, Read, ReadAnswer, ReadArguments, ReadCopy, ReadObject,
    ReplicaObject, RepositoryPath, Side, WriteBatch, WriteItem, Written,
};
use crate::request::uri;
use crate::transport::{
    Bucket, Cost, Held, Meter, Redirected, RefusedBody, ServerErrors, TransportError, send,
};
use crate::{Connector, ConnectorContext};

pub(super) struct Remote {
    session: Session,
    context: ConnectorContext,
    /// What each call names, so that one process serves every instance.
    connection: Value,
}

impl Remote {
    pub(super) fn new(session: Session, context: ConnectorContext) -> Self {
        let connection = value(Connection {
            instance: context.instance.clone(),
            url: uri(&context.url),
            credential: context.credential.clone(),
            credential_kind: context.credential_kind.clone(),
        });
        Remote {
            session,
            context,
            connection,
        }
    }

    /// Makes a call that has one result.
    async fn call<T: DeserializeOwned>(
        &self,
        method: &'static str,
        arguments: impl Serialize,
    ) -> Result<T, Outcome> {
        let (answer, ended) = self.run(method, arguments).await?;
        let answer = answer.map_err(|error| ended.failed(method, error))?;
        let definition = CONTRACT.operation(method, Of::Answer);
        CONTRACT
            .read(definition, &answer)
            .map_err(|misread| misread_answer(method, &misread))
    }

    /// Makes a call whose answer holds one result for each of `count` items, each read on its
    /// own: one that doesn't read fails that item alone (ADR 0012).
    async fn items(
        &self,
        method: &'static str,
        arguments: impl Serialize,
        read: impl FnOnce(Value) -> Option<Vec<Value>>,
        count: usize,
    ) -> Vec<Result<Written, Outcome>> {
        let all = |outcome: Outcome| vec![Err(outcome); count];
        let (answer, ended) = match self.run(method, arguments).await {
            Ok((Ok(answer), ended)) => (answer, ended),
            Ok((Err(error), ended)) => return all(ended.failed(method, error)),
            Err(outcome) => return all(outcome),
        };
        let Some(items) = read(answer).filter(|items| items.len() == count) else {
            return all(protocol_error(format!(
                "the connector's answer to `{method}` doesn't hold one result per item"
            )));
        };
        let items: Vec<Result<ItemResult, Misread>> = items
            .iter()
            .map(|item| CONTRACT.read("ItemResult", item))
            .collect();
        let admitted = items.iter().flatten().any(|item| {
            matches!(
                item,
                ItemResult::Failed {
                    failure: Failure::Unanswered
                } | ItemResult::Written {
                    unanswered: Some(true),
                    ..
                }
            )
        });
        let judged = |outcome| ended.judged(method, outcome, admitted);
        let items = items
            .into_iter()
            .enumerate()
            .map(|(index, item)| match item {
                Err(misread) => {
                    let item = format!("item {index} of the connector's answer to `{method}`");
                    Err(protocol_error(misread.of(&item)))
                }
                Ok(ItemResult::Failed { failure }) => {
                    Err(ended.assigned(method, failure, admitted))
                }
                Ok(ItemResult::Written {
                    mut written,
                    unanswered,
                }) => {
                    if unanswered == Some(true) {
                        let failure = Failure::Unanswered;
                        written.unfinished = Some(ended.assigned(method, failure, admitted));
                    } else {
                        written.unfinished = written.unfinished.map(judged);
                    }
                    Ok(written)
                }
            });
        items.collect()
    }

    /// Makes a call and serves the requests it needs until the connector answers.
    async fn run(
        &self,
        method: &'static str,
        arguments: impl Serialize,
    ) -> Result<(Result<Value, RpcError>, Ended), Outcome> {
        let arguments = value(arguments);
        let definition = CONTRACT.operation(method, Of::Arguments);
        CONTRACT.check(definition, &arguments).map_err(|misread| {
            protocol_error(misread.of(&format!("the engine's arguments to `{method}`")))
        })?;
        let wire = &self.session.0.wire;
        let mut call = wire
            .start(method, params(&self.connection, arguments))
            .map_err(|_| Outcome::Unavailable)?;

        let unanswered = Cell::new(false);
        let mut requests = FuturesUnordered::new();
        let mut meters: HashMap<u64, Meter> = HashMap::new();
        let mut exchanges = 0;
        loop {
            let event = tokio::select! {
                biased;
                event = call.next() => event,
                Some((id, exchange, sent)) = requests.next() => {
                    let sent: Sent = sent;
                    if let Some(meter) = sent.meter {
                        meters.insert(exchange, meter);
                    }
                    unanswered.set(unanswered.get() || sent.unanswered);
                    wire.send(message::answer(&id, sent.answer));
                    continue;
                }
            };
            match event.map_err(|_| Outcome::Unavailable)? {
                Event::Answer(answer) => {
                    let unanswered = unanswered.get();
                    return Ok((answer, Ended { unanswered }));
                }
                Event::Request { id, params } => {
                    let request = CONTRACT.read("HttpRequest", &params);
                    let request = request.and_then(|request| self.request(request));
                    match request {
                        Ok(request) => {
                            exchanges += 1;
                            let exchange = exchanges;
                            requests.push(async move {
                                let sent = match request {
                                    Ok(request) => self.send(exchange, request).await,
                                    Err(reason) => Sent::refused(reason),
                                };
                                (id, exchange, sent)
                            });
                        }
                        Err(misread) => {
                            wire.refuse(&id, code::INVALID_PARAMS);
                            return Err(protocol_error(
                                misread.of(&format!("an `http.request` of `{method}`")),
                            ));
                        }
                    }
                }
                Event::Cost(params) => {
                    let cost: HttpCost = CONTRACT.read("HttpCost", &params).map_err(|misread| {
                        protocol_error(misread.of(&format!("an `http.cost` of `{method}`")))
                    })?;
                    if let Some(meter) = meters.get(&cost.exchange) {
                        meter.report(Cost {
                            spent: cost.spent,
                            limit: cost.limit,
                            remaining: cost.remaining,
                            reset: cost.reset,
                            secondary_limit: cost.secondary_limit.unwrap_or(false),
                        });
                    }
                }
            }
        }
    }

    /// A request as the engine's transport takes it, or why the engine sends no such request.
    fn request(&self, asked: HttpRequest) -> Result<Result<Request<Bytes>, String>, Misread> {
        let body = body_from_wire(asked.body).map_err(Misread::undecoded)?;
        let refused = asked.refused_body.iter();
        let refused: Vec<StatusCode> = refused
            .filter_map(|status| StatusCode::from_u16(u16::try_from(*status).ok()?).ok())
            .collect();
        let buckets = &self.session.0.manifest.buckets;
        if !buckets.contains(&asked.bucket) {
            return Ok(Err("its bucket isn't one of the manifest".to_string()));
        }
        let Some(headers) = headers_from_wire(asked.headers) else {
            return Ok(Err("one of its headers can't be one".to_string()));
        };
        let request = Request::builder()
            .method(asked.method.as_str())
            .uri(asked.url);
        let (body, upload) = match body {
            Body::Bytes(bytes) => (bytes, None),
            Body::Upload(upload) => (Bytes::new(), Some(upload)),
        };
        let Ok(mut request) = request.body(body) else {
            return Ok(Err("its method or its URL can't be one".to_string()));
        };
        *request.headers_mut() = headers;
        let extensions = request.extensions_mut();
        extensions.insert(Bucket(interned(&asked.bucket)));
        extensions.insert(RefusedBody(refused.into()));
        extensions.insert(ServerErrors);
        if let Some(upload) = upload {
            extensions.insert(upload);
        }
        Ok(Ok(request))
    }

    /// Sends a request through the engine's transport.
    async fn send(&self, exchange: u64, mut request: Request<Bytes>) -> Sent {
        let held = Held::new();
        request.extensions_mut().insert(held.clone());
        let pinned = request.extensions().get::<RefusedBody>().cloned();
        let response = match send(&self.context.transport, request).await {
            Ok(response) => response,
            Err(TransportError::Unavailable) => {
                return Sent {
                    answer: Err(RpcError::failed(HttpFailure::Unanswered)),
                    unanswered: true,
                    meter: None,
                };
            }
            Err(TransportError::Held { retry_after }) => {
                return Sent {
                    answer: Err(RpcError::failed(HttpFailure::Held { retry_after })),
                    unanswered: false,
                    meter: None,
                };
            }
            Err(error) => return Sent::refused(error.to_string()),
        };
        let status = response.status();
        let from = response.extensions().get::<Redirected>();
        let answer = HttpResponse {
            exchange,
            status: status.as_u16().into(),
            headers: headers_to_wire(response.headers()),
            body: body_to_wire(response.body()),
            redirected: from.map(|from| uri(&from.0)),
            held_ms: u64::try_from(held.get().as_millis())
                .ok()
                .filter(|held| *held > 0),
        };
        let pinned = pinned.is_some_and(|pinned| pinned.0.contains(&status));
        Sent {
            answer: Ok(value(answer)),
            unanswered: status.is_server_error() && !pinned,
            meter: response.extensions().get::<Meter>().cloned(),
        }
    }
}

/// What became of a request to the forge.
struct Sent {
    answer: Result<Value, RpcError>,
    /// Whether the outcome of what depends on it is the engine's to assign: no answer, or a
    /// `5xx` the request didn't pin (PROTO-25).
    unanswered: bool,
    meter: Option<Meter>,
}

impl Sent {
    fn refused(reason: String) -> Sent {
        Sent {
            answer: Err(RpcError::failed(HttpFailure::Refused { reason })),
            unanswered: false,
            meter: None,
        }
    }
}

/// What the engine saw of a call the connector answered.
struct Ended {
    /// Whether the forge left one of its requests unanswered.
    unanswered: bool,
}

impl Ended {
    /// The outcome of a call answered with an error.
    fn failed(&self, method: &str, error: RpcError) -> Outcome {
        let Some(data) = error.data else {
            // Its message is the connector's to write, so it isn't repeated.
            let code = error.code;
            return protocol_error(format!("the connector answered `{method}` with {code}"));
        };
        match CONTRACT.read("Failure", &data) {
            Ok(failure) => self.assigned(method, failure, false),
            Err(misread) => {
                protocol_error(misread.of(&format!("the connector's failure of `{method}`")))
            }
        }
    }

    /// The outcome a failure comes to. `admitted` says that the answer owns up elsewhere to
    /// what the forge left unanswered.
    fn assigned(&self, method: &str, failure: Failure, admitted: bool) -> Outcome {
        match failure {
            Failure::Outcome(outcome) => self.judged(method, outcome, admitted),
            Failure::Unanswered if self.unanswered => Outcome::Unavailable,
            Failure::Unanswered => protocol_error(format!(
                "the connector says a request of `{method}` met no answer, and each had one"
            )),
        }
    }

    /// An outcome the connector answers, unless it is the engine's to assign (PROTO-25).
    fn judged(&self, method: &str, outcome: Outcome, admitted: bool) -> Outcome {
        match outcome {
            Outcome::Unavailable => protocol_error(format!(
                "the connector answered `{method}` with `unavailable`, which the engine assigns"
            )),
            // A `5xx` is no refusal of the request's body, but where the request pins it.
            Outcome::Validation { .. } if self.unanswered && !admitted => Outcome::Unavailable,
            outcome => outcome,
        }
    }
}

fn protocol_error(detail: String) -> Outcome {
    Outcome::ProtocolError { detail }
}

fn misread_answer(method: &str, misread: &Misread) -> Outcome {
    protocol_error(misread.of(&format!("the connector's answer to `{method}`")))
}

/// The answer to one tag's arguments under another's.
fn crossed(method: &str) -> Outcome {
    protocol_error(format!(
        "the connector's answer to `{method}` isn't tagged as its arguments are"
    ))
}

#[async_trait]
impl Connector for Remote {
    fn manifest(&self) -> Manifest {
        self.session.manifest().clone()
    }

    async fn probe(&self, namespace: &Namespace) -> Result<Probe, Outcome> {
        let arguments = ProbeArguments::Namespace(namespace.clone());
        match self.call("probe", arguments).await? {
            ProbeAnswer::Namespace(probe) => Ok(probe),
            ProbeAnswer::Container(_) => Err(crossed("probe")),
        }
    }

    async fn probe_techniques(
        &self,
        arguments: ProbeTechniques,
    ) -> Result<ProbedTechniques, Outcome> {
        self.call("probe_techniques", arguments).await
    }

    async fn probe_container(&self, arguments: ProbeContainer) -> Result<ProbedContainer, Outcome> {
        match self
            .call("probe", ProbeArguments::Container(arguments))
            .await?
        {
            ProbeAnswer::Container(probed) => Ok(probed),
            ProbeAnswer::Namespace(_) => Err(crossed("probe")),
        }
    }

    async fn detect(
        &self,
        namespace: &Namespace,
        cursor: Option<&Cursor>,
        known: &Known,
    ) -> Result<Detection, Outcome> {
        let arguments = Detect {
            namespace: namespace.clone(),
            cursor: cursor.cloned(),
            known: known.clone(),
        };
        self.call("detect", arguments).await
    }

    async fn estimate(&self, pass: Pass) -> Result<Estimate, Outcome> {
        self.call("estimate", pass).await
    }

    async fn list(&self, arguments: List) -> Result<Listed, Outcome> {
        self.call("list", arguments).await
    }

    async fn keys(&self, arguments: Keys) -> Result<KeysFound, Outcome> {
        self.call("keys", KeysArguments::Source(arguments)).await
    }

    async fn actors(&self, arguments: Actors) -> Result<ActorsFound, Outcome> {
        self.call("actors", arguments).await
    }

    async fn cursor_now(&self, arguments: CursorNow) -> Result<Cursor, Outcome> {
        self.call("cursor_now", arguments).await
    }

    async fn read(&self, arguments: Read) -> Result<ReadObject, Outcome> {
        match self.call("read", ReadArguments::Source(arguments)).await? {
            ReadAnswer::Source(object) => Ok(object),
            ReadAnswer::Destination(_) => Err(crossed("read")),
        }
    }

    async fn read_copy(&self, arguments: ReadCopy) -> Result<ReplicaObject, Outcome> {
        match self
            .call("read", ReadArguments::Destination(arguments))
            .await?
        {
            ReadAnswer::Destination(object) => Ok(object),
            ReadAnswer::Source(_) => Err(crossed("read")),
        }
    }

    async fn keys_in(&self, arguments: KeysIn) -> Result<KeysFound, Outcome> {
        self.call("keys", KeysArguments::Destination(arguments))
            .await
    }

    async fn carriers(&self, arguments: Carriers) -> Result<CarriersFound, Outcome> {
        self.call("carriers", arguments).await
    }

    async fn find(&self, arguments: Find) -> Result<CandidatesFound, Outcome> {
        self.call("find", arguments).await
    }

    async fn write(&self, batch: Vec<WriteItem>) -> Vec<Result<Written, Outcome>> {
        let count = batch.len();
        let read = |mut answer: Value| match answer.get_mut("items").map(Value::take) {
            Some(Value::Array(items)) => Some(items),
            _ => None,
        };
        self.items("write", WriteBatch { items: batch }, read, count)
            .await
    }

    async fn blob_source(&self, arguments: BlobSource) -> Result<BlobRequest, Outcome> {
        self.call("blob_source", arguments).await
    }

    async fn blob_upload(&self, arguments: BlobUpload) -> Result<Written, Outcome> {
        let one = |answer| Some(vec![answer]);
        let mut uploaded = self.items("blob_upload", arguments, one, 1).await;
        uploaded.remove(0)
    }

    async fn derive_path(&self, arguments: DerivePath) -> Result<DerivedPath, Outcome> {
        self.call("derive_path", arguments).await
    }

    async fn git_remote(
        &self,
        repository: &RepositoryPath,
        side: Side,
    ) -> Result<GitRemote, Outcome> {
        let arguments = GitRemoteArguments {
            repository: repository.clone(),
            side,
        };
        self.call("git_remote", arguments).await
    }

    async fn parse(&self, arguments: Parse) -> Result<Vec<Parsed>, Outcome> {
        let count = arguments.texts.len();
        let parsed: ParsedTexts = self.call("parse", arguments).await?;
        one_per_text("parse", parsed.texts, count)
    }

    async fn compose(&self, arguments: Compose) -> Result<Vec<Composed>, Outcome> {
        let count = arguments.texts.len();
        let composed: ComposedTexts = self.call("compose", arguments).await?;
        one_per_text("compose", composed.texts, count)
    }

    async fn url_of(&self, object: &ObjectPath) -> Result<Url, Outcome> {
        let page: PageUrl = self.call("url_of", object).await?;
        Url::parse(&page.url).map_err(|_| misread_answer("url_of", &Misread::undecoded("url")))
    }
}

fn one_per_text<T>(method: &str, texts: Vec<T>, count: usize) -> Result<Vec<T>, Outcome> {
    match texts.len() == count {
        true => Ok(texts),
        false => Err(protocol_error(format!(
            "the connector's answer to `{method}` doesn't hold one result per text"
        ))),
    }
}
