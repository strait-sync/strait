// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! One instance and credential of a connector in another process, as the engine calls it.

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

use super::super::contract::{CONTRACT, Half, Misread};
use super::super::http::{
    Body, body_from_wire, body_to_wire, cost_from_wire, headers_from_wire, headers_to_wire,
};
use super::super::message::{RpcError, code, value};
use super::{Event, Session, interned, params};
use crate::protocol::{
    Actors, ActorsFound, BlobRequest, BlobSource, BlobUpload, CandidatesFound, Carriers,
    CarriersFound, Compose, Composed, ComposedTexts, Connection, Cursor, CursorNow, DerivePath,
    DerivedPath, Detect, Detection, Estimate, Failure, Find, GitRemote, GitRemoteArguments,
    HttpCheck, HttpCost, HttpFailure, HttpRequest, HttpResponse, ItemResult, Keys, KeysArguments,
    KeysFound, KeysIn, Known, List, Listed, Manifest, Namespace, ObjectPath, Outcome, PageUrl,
    Parse, Parsed, ParsedTexts, Pass, Probe, ProbeAnswer, ProbeArguments, ProbeContainer,
    ProbeTechniques, ProbedContainer, ProbedTechniques, Read, ReadAnswer, ReadArguments, ReadCopy,
    ReadObject, ReplicaObject, RepositoryPath, Side, WriteBatch, WriteItem, Written,
};
use crate::request::uri;
use crate::transport::{
    Bucket, Check, Held, Meter, Redirected, RefusedBody, ServerErrors, TransportError, send,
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
        let definition = CONTRACT.operation(method, Half::Answer);
        CONTRACT
            .read(definition, &answer)
            .map_err(|misread| misread_answer(method, &misread))
    }

    /// Makes a call whose answer holds one result for each of `count` items, each read on its
    /// own: one that doesn't read fails that item alone (ADR 0012). `items` takes them out of
    /// the answer, and reads what is around them.
    async fn items(
        &self,
        method: &'static str,
        arguments: impl Serialize,
        items: impl FnOnce(Value) -> Result<Vec<Value>, Misread>,
        count: usize,
    ) -> Vec<Result<Written, Outcome>> {
        let all = |outcome: Outcome| vec![Err(outcome); count];
        let (answer, mut ended) = match self.run(method, arguments).await {
            Ok((Ok(answer), ended)) => (answer, ended),
            Ok((Err(error), ended)) => return all(ended.failed(method, error)),
            Err(outcome) => return all(outcome),
        };
        let items = match items(answer) {
            Ok(items) => items,
            Err(misread) => return all(misread_answer(method, &misread)),
        };
        if items.len() != count {
            return all(protocol_error(format!(
                "the connector's answer to `{method}` doesn't hold one result per item"
            )));
        }
        let items: Vec<Result<ItemResult, Misread>> = items
            .iter()
            .map(|item| CONTRACT.read("ItemResult", item))
            .collect();
        let owns_up = |item: &&ItemResult| {
            matches!(
                item,
                ItemResult::Failed {
                    failure: Failure::Unanswered
                } | ItemResult::Written {
                    unanswered: Some(true),
                    ..
                }
            )
        };
        ended.accounted = items.iter().flatten().filter(owns_up).count();
        let items = items
            .into_iter()
            .enumerate()
            .map(|(index, item)| match item {
                Err(misread) => {
                    let item = format!("item {index} of the connector's answer to `{method}`");
                    Err(protocol_error(misread.of(&item)))
                }
                Ok(ItemResult::Failed { failure }) => Err(ended.assigned(method, failure)),
                Ok(ItemResult::Written {
                    mut written,
                    unanswered,
                }) => {
                    let unfinished = match unanswered {
                        Some(true) => Some(Failure::Unanswered),
                        _ => written.unfinished.map(Failure::Outcome),
                    };
                    written.unfinished = unfinished.map(|failure| ended.assigned(method, failure));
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
        let definition = CONTRACT.operation(method, Half::Arguments);
        CONTRACT.check(definition, &arguments).map_err(|misread| {
            protocol_error(misread.of(&format!("the engine's arguments to `{method}`")))
        })?;
        let wire = &self.session.0.wire;
        let mut call = wire
            .start(method, params(&self.connection, arguments))
            .map_err(|_| Outcome::Unavailable)?;

        let (mut unanswered, mut alone) = (0, 0);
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
                    unanswered += usize::from(sent.unanswered);
                    alone += usize::from(sent.alone);
                    call.answer(&id, sent.answer);
                    continue;
                }
            };
            match event.map_err(|_| Outcome::Unavailable)? {
                Event::Answer(answer) => {
                    let ended = Ended {
                        unanswered,
                        accounted: 0,
                        alone,
                    };
                    return Ok((answer, ended));
                }
                Event::Request { id, params } => {
                    let request = match self.request(&params) {
                        Err(Unsendable::Misread(misread)) => {
                            call.refuse(&id, code::INVALID_PARAMS);
                            return Err(protocol_error(
                                misread.of(&format!("an `http.request` of `{method}`")),
                            ));
                        }
                        Err(Unsendable::Refused(reason)) => Err(reason),
                        Ok(request) => Ok(request),
                    };
                    exchanges += 1;
                    let exchange = exchanges;
                    requests.push(async move {
                        let sent = match request {
                            Ok(request) => self.send(exchange, request).await,
                            Err(reason) => Sent::refused(reason.to_string()),
                        };
                        (id, exchange, sent)
                    });
                }
                Event::Cost(params) => {
                    let cost: HttpCost = CONTRACT.read("HttpCost", &params).map_err(|misread| {
                        protocol_error(misread.of(&format!("an `http.cost` of `{method}`")))
                    })?;
                    if let Some(meter) = meters.get(&cost.exchange) {
                        meter.report(cost_from_wire(cost));
                    }
                }
            }
        }
    }

    /// The params of an `http.request` as the engine's transport takes them.
    fn request(&self, params: &Value) -> Result<Request<Bytes>, Unsendable> {
        let refused = |reason| Err(Unsendable::Refused(reason));
        let asked: HttpRequest = CONTRACT
            .read("HttpRequest", params)
            .map_err(Unsendable::Misread)?;
        let body = body_from_wire(asked.body)
            .map_err(|field| Unsendable::Misread(Misread::undecoded(field)))?;
        let pinned = asked.refused_body.iter();
        let pinned: Vec<StatusCode> = pinned
            .filter_map(|status| StatusCode::from_u16(u16::try_from(*status).ok()?).ok())
            .collect();
        let buckets = &self.session.0.manifest.buckets;
        if !buckets.contains(&asked.bucket) {
            return refused("its bucket isn't one of the manifest");
        }
        let Some(headers) = headers_from_wire(asked.headers) else {
            return refused("one of its headers can't be one");
        };
        let check = match asked.check {
            Some(check) => Some(self.check(check).map_err(Unsendable::Refused)?),
            None => None,
        };
        let request = Request::builder()
            .method(asked.method.as_str())
            .uri(asked.url);
        let (body, upload) = match body {
            Body::Bytes(bytes) => (bytes, None),
            Body::Upload(upload) => (Bytes::new(), Some(upload)),
        };
        let Ok(mut request) = request.body(body) else {
            return refused("its method or its URL can't be one");
        };
        *request.headers_mut() = headers;
        let extensions = request.extensions_mut();
        extensions.insert(Bucket(interned(&asked.bucket)));
        extensions.insert(RefusedBody(pinned.into()));
        extensions.insert(ServerErrors);
        if let Some(check) = check {
            extensions.insert(check);
        }
        if let Some(upload) = upload {
            extensions.insert(upload);
        }
        Ok(request)
    }

    /// The read that tells the cause of a `500`, as the engine's transport takes it.
    fn check(&self, asked: HttpCheck) -> Result<Check, &'static str> {
        if !self.session.0.manifest.buckets.contains(&asked.bucket) {
            return Err("its check's bucket isn't one of the manifest");
        }
        let headers = headers_from_wire(asked.headers);
        let headers = headers.ok_or("one of its check's headers can't be one")?;
        let read = Request::get(asked.url).body(Bytes::new());
        let mut read = read.map_err(|_| "its check's URL can't be one")?;
        *read.headers_mut() = headers;
        let bucket = Bucket(interned(&asked.bucket));
        read.extensions_mut().insert(bucket);
        Ok(Check(read))
    }

    /// Sends a request through the engine's transport, and the check of one that got a `500`:
    /// the engine sees for itself that the instance answers (PROTO-25).
    async fn send(&self, exchange: u64, mut request: Request<Bytes>) -> Sent {
        let held = Held::new();
        request.extensions_mut().insert(held.clone());
        let pinned = request.extensions().get::<RefusedBody>().cloned();
        let response = match send(&self.context.transport, request).await {
            Ok(response) => response,
            Err(TransportError::Unavailable) => {
                return Sent {
                    unanswered: true,
                    ..Sent::failed(HttpFailure::Unanswered)
                };
            }
            Err(TransportError::FailedAlone) => {
                return Sent {
                    alone: true,
                    ..Sent::failed(HttpFailure::FailedAlone)
                };
            }
            Err(TransportError::Held { retry_after }) => {
                return Sent::failed(HttpFailure::Held { retry_after });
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
            alone: false,
            meter: response.extensions().get::<Meter>().cloned(),
        }
    }
}

/// Why an `http.request` isn't sent.
enum Unsendable {
    /// It isn't what the schema takes, which fails its call.
    Misread(Misread),
    /// The engine sends no such request: the connector is told why.
    Refused(&'static str),
}

/// What became of a request to the forge.
struct Sent {
    answer: Result<Value, RpcError>,
    /// Whether the outcome of what depends on it is the engine's to assign: no answer, or a
    /// `5xx` the request didn't pin (PROTO-25).
    unanswered: bool,
    /// Whether the forge failed on it alone: it answered the request's check.
    alone: bool,
    meter: Option<Meter>,
}

impl Sent {
    fn failed(failure: HttpFailure) -> Sent {
        Sent {
            answer: Err(RpcError::failed(failure)),
            unanswered: false,
            alone: false,
            meter: None,
        }
    }

    fn refused(reason: String) -> Sent {
        Sent::failed(HttpFailure::Refused { reason })
    }
}

/// What the engine saw of a call the connector answered.
struct Ended {
    /// How many of its requests the forge left unanswered, a `5xx` they didn't pin included.
    unanswered: usize,
    /// How many items of its answer own up to one.
    accounted: usize,
    /// How many of its requests the forge failed on alone.
    alone: usize,
}

impl Ended {
    /// The outcome of a call answered with an error.
    fn failed(&self, method: &str, error: RpcError) -> Outcome {
        let Some(data) = error.data else {
            if self.outage() {
                return Outcome::Unavailable;
            }
            if self.alone > 0 {
                return Outcome::FailedAlone;
            }
            // Its message is the connector's to write, so it isn't repeated.
            let code = error.code;
            return protocol_error(format!("the connector answered `{method}` with {code}"));
        };
        match CONTRACT.read("Failure", &data) {
            Ok(failure) => self.assigned(method, failure),
            Err(misread) => {
                protocol_error(misread.of(&format!("the connector's failure of `{method}`")))
            }
        }
    }

    /// The outcome a failure comes to: the connector's own, unless it is the engine's to
    /// assign (PROTO-25).
    fn assigned(&self, method: &str, failure: Failure) -> Outcome {
        match failure {
            Failure::Outcome(Outcome::Unavailable) => protocol_error(format!(
                "the connector answered `{method}` with `unavailable`, which the engine assigns"
            )),
            // What it makes of a request that failed: an outage must not read as a deletion.
            Failure::Outcome(_) if self.outage() => Outcome::Unavailable,
            Failure::Outcome(Outcome::FailedAlone) if self.alone == 0 => protocol_error(format!(
                "the connector says the forge failed on a request of `{method}` alone, and it did \
                 on none"
            )),
            Failure::Outcome(outcome) => outcome,
            Failure::Unanswered if self.unanswered > 0 => Outcome::Unavailable,
            Failure::Unanswered => protocol_error(format!(
                "the connector says a request of `{method}` met no answer, and each had one"
            )),
        }
    }

    /// Whether a request went unanswered that no item owns up to. The engine knows the call a
    /// request is for, and not the item.
    fn outage(&self) -> bool {
        self.unanswered > self.accounted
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
        let read = |mut answer: Value| {
            let items = match answer.get_mut("items") {
                Some(Value::Array(items)) => std::mem::take(items),
                _ => Vec::new(),
            };
            CONTRACT.check(CONTRACT.operation("write", Half::Answer), &answer)?;
            Ok(items)
        };
        self.items("write", WriteBatch { items: batch }, read, count)
            .await
    }

    async fn blob_source(&self, arguments: BlobSource) -> Result<BlobRequest, Outcome> {
        self.call("blob_source", arguments).await
    }

    async fn blob_upload(&self, arguments: BlobUpload) -> Result<Written, Outcome> {
        let one = |answer| Ok(vec![answer]);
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
