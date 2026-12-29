// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The engine's end of the wire (PROTO-21): a connector in another process, behind the trait
//! every connector implements.

mod remote;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use serde_json::{Value, json};
use strait_schema::Version;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot, watch};

use self::remote::Remote;
use super::contract::CONTRACT;
use super::message::{self, Crash, Message, Messages, RpcError, code, value};
use super::versions::{Agreed, Deprecation, Settled, Surface, listed, settle};
use super::{HANDSHAKE, HTTP_COST, HTTP_REQUEST};
use crate::protocol::{Handshake, Manifest, SurfaceVersion};
use crate::{Connector, ConnectorContext};

/// Why a connector is refused at start, before any sync runs (PROTO-11).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectError {
    #[error(
        "the connector {connector} is refused: it speaks version{} {} of {surface} and this \
         engine {}, which have none in common",
        if .theirs.len() > 1 { "s" } else { "" },
        listed(.theirs),
        listed(.ours)
    )]
    NoSharedVersion {
        connector: String,
        surface: Surface,
        theirs: Vec<Version>,
        ours: Vec<Version>,
    },
    /// Its answer to the handshake isn't a manifest: the field at fault.
    #[error("the connector is refused: {0}")]
    Misread(String),
    #[error("the connector is refused: it answered the handshake with the error {0}")]
    Failed(i64),
    #[error("the connector is refused: {0}")]
    Crashed(Crash),
}

/// A connection to a connector in another process, which serves every instance and sync that
/// uses it (ADR 0011). It ends with the last of its clones and of the connectors it made: the
/// connector's input is then closed.
#[derive(Clone)]
pub struct Session(Arc<Connected>);

struct Connected {
    manifest: Manifest,
    settled: Settled,
    deprecations: Vec<Deprecation>,
    wire: Wire,
}

impl Session {
    /// Opens a connection over a connector's standard output and input, and shakes hands:
    /// `offer` says what the engine speaks and can do, [`Handshake::current`] for this build.
    pub async fn connect<R, W>(
        input: R,
        output: W,
        offer: Handshake,
    ) -> Result<Session, ConnectError>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let wire = Wire::open(input, output);
        let mut shaking = wire
            .start(HANDSHAKE, value(&offer))
            .map_err(ConnectError::Crashed)?;
        let answer = loop {
            match shaking.next().await {
                Err(crash) => return Err(ConnectError::Crashed(crash)),
                Ok(Event::Answer(answer)) => break answer,
                // Nothing of a handshake is the forge's.
                Ok(Event::Request { id, .. }) => shaking.refuse(&id, code::INVALID_REQUEST),
                Ok(Event::Cost(_)) => {}
            }
        };
        let answer = answer.map_err(|error| ConnectError::Failed(error.code))?;

        // The versions first: what the rest looks like depends on them.
        let connector = answer["id"].as_str().unwrap_or("?").to_string();
        let agreed = |surface, name: &str, ours: &[SurfaceVersion]| {
            let ours: Vec<Version> = ours.iter().map(Version::from).collect();
            let theirs = spoken(&answer["versions"][name])?;
            Some(settle(&ours, &theirs).ok_or(ConnectError::NoSharedVersion {
                connector: connector.clone(),
                surface,
                theirs,
                ours,
            }))
        };
        let protocol = agreed(Surface::Protocol, "protocol", &offer.versions.protocol);
        let model = agreed(Surface::Model, "model", &offer.versions.model);
        let (protocol, model) = (protocol.transpose()?, model.transpose()?);
        let misread = || ConnectError::Misread("its manifest names no version".to_string());
        // A newer version than the one settled on may say more of itself.
        let newest =
            spoken(&answer["versions"]["protocol"]).and_then(|spoken| spoken.into_iter().max());
        let says_more = protocol.is_some_and(|protocol| newest > Some(protocol.version));
        let answer = match says_more {
            true => CONTRACT.known("Manifest", &answer),
            false => answer,
        };
        let manifest: Manifest = CONTRACT
            .read("Manifest", &answer)
            .map_err(|misread| ConnectError::Misread(misread.of("its answer to `handshake`")))?;
        let (protocol, model) = protocol.zip(model).ok_or_else(misread)?;

        let deprecation = |(surface, agreed): (Surface, Agreed)| {
            Some(Deprecation {
                connector: manifest.id.clone(),
                surface,
                settled: agreed.version,
                current: agreed.deprecated_by?,
            })
        };
        let agreed = [(Surface::Protocol, protocol), (Surface::Model, model)];
        Ok(Session(Arc::new(Connected {
            deprecations: agreed.into_iter().filter_map(deprecation).collect(),
            settled: Settled {
                model: model.version,
                protocol: protocol.version,
            },
            manifest,
            wire,
        })))
    }

    /// What the connector declares (PROTO-30).
    pub fn manifest(&self) -> &Manifest {
        &self.0.manifest
    }

    /// The version of each surface the handshake settled on.
    pub fn settled(&self) -> Settled {
        self.0.settled
    }

    /// The surfaces settled on the major before the current one: each is a warning to log.
    pub fn deprecations(&self) -> Vec<Deprecation> {
        self.0.deprecations.clone()
    }

    /// The connector of one instance and credential, whose requests go through its context's
    /// transport.
    pub fn connector(&self, context: ConnectorContext) -> Arc<dyn Connector> {
        Arc::new(Remote::new(self.clone(), context))
    }

    /// Waits until the connector can't be talked to any more, and says why. Every call in
    /// flight then, and every later one, is `unavailable`.
    pub async fn crashed(&self) -> Crash {
        let mut crashed = self.0.wire.crashed.subscribe();
        let crash = crashed.wait_for(Option::is_some).await;
        crash.ok().and_then(|crash| *crash).unwrap_or(Crash::Closed)
    }
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("connector", &self.0.manifest.id)
            .field("settled", &self.0.settled)
            .finish_non_exhaustive()
    }
}

/// The versions a manifest lists for a surface, whatever else it says; none when they don't
/// read.
fn spoken(versions: &Value) -> Option<Vec<Version>> {
    let number = |line: &Value, name| line[name].as_u64();
    let lines = versions.as_array()?.iter().map(|line| {
        Some(Version {
            major: number(line, "major")?,
            minor: number(line, "minor")?,
            patch: number(line, "patch").unwrap_or(0),
        })
    });
    lines.collect()
}

/// What the connector says of a call in flight.
enum Event {
    Answer(Result<Value, RpcError>),
    /// A request to the forge the call needs.
    Request {
        id: Value,
        params: Value,
    },
    /// What an answer of the forge says about its cost.
    Cost(Value),
}

/// The stream itself: the lines out, and the calls in flight, which the lines in are handed
/// to.
struct Wire {
    lines: mpsc::UnboundedSender<Option<String>>,
    calls: Arc<Mutex<Calls>>,
    crashed: Arc<watch::Sender<Option<Crash>>>,
}

#[derive(Default)]
struct Calls {
    /// How many were made: the id of the last one.
    made: u64,
    running: HashMap<u64, mpsc::UnboundedSender<Event>>,
    crash: Option<Crash>,
}

fn locked(calls: &Mutex<Calls>) -> MutexGuard<'_, Calls> {
    calls.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Wire {
    fn open<R, W>(input: R, output: W) -> Wire
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (lines, written) = mpsc::unbounded_channel();
        let (broke, broken) = oneshot::channel();
        tokio::spawn(async move {
            if let Err(crash) = message::write(output, written).await {
                let _ = broke.send(crash);
            }
        });
        let wire = Wire {
            lines,
            calls: Arc::default(),
            crashed: Arc::new(watch::Sender::new(None)),
        };
        let (calls, crashed) = (wire.calls.clone(), wire.crashed.clone());
        // Weak: the session's end closes the connector's input, and the connector's its output.
        let lines = wire.lines.downgrade();
        tokio::spawn(async move {
            let reading = async {
                let mut messages = Messages::new(input);
                loop {
                    let refused = match messages.next().await {
                        Ok(message) => received(&calls, message),
                        Err(crash) => break crash,
                    };
                    match refused {
                        Ok(()) => {}
                        Err(Refused::Request(refusal)) => {
                            if let Some(lines) = lines.upgrade() {
                                let _ = lines.send(Some(refusal));
                            }
                        }
                        Err(Refused::Crash(crash)) => break crash,
                    }
                }
            };
            let crash = tokio::select! {
                // What the connector said last tells more than that it no longer reads.
                biased;
                crash = reading => crash,
                Ok(crash) = broken => crash,
            };
            {
                let mut calls = locked(&calls);
                calls.crash = Some(crash);
                calls.running.clear();
            }
            if let Some(lines) = lines.upgrade() {
                let _ = lines.send(None);
            }
            crashed.send_replace(Some(crash));
        });
        wire
    }

    /// Makes a call.
    fn start(&self, method: &str, params: Value) -> Result<InFlight, Crash> {
        let (sender, events) = mpsc::unbounded_channel();
        let id = {
            let mut calls = locked(&self.calls);
            if let Some(crash) = calls.crash {
                return Err(crash);
            }
            calls.made += 1;
            let id = calls.made;
            calls.running.insert(id, sender);
            id
        };
        let call = InFlight {
            id,
            events,
            calls: self.calls.clone(),
            lines: self.lines.clone(),
            asked: Vec::new(),
        };
        call.send(message::request(id, method, params));
        Ok(call)
    }
}

fn refused(code: i64) -> RpcError {
    let why = match code {
        code::METHOD_NOT_FOUND => "the engine has no such method",
        code::INVALID_PARAMS => "its params aren't what the schema takes",
        _ => "it serves no call in flight",
    };
    RpcError::new(code, why)
}

enum Refused {
    /// The answer to a request the engine doesn't serve.
    Request(String),
    Crash(Crash),
}

/// Hands a message to the call it is about.
fn received(calls: &Mutex<Calls>, message: Message) -> Result<(), Refused> {
    let mut calls = locked(calls);
    let running = |calls: &Calls, params: &Value| {
        let id = params["call"].as_u64()?;
        calls.running.get(&id).cloned()
    };
    match message {
        Message::Answer { id, result } => {
            let id = id.as_u64().filter(|id| (1..=calls.made).contains(id));
            let id = id.ok_or(Refused::Crash(Crash::Unasked))?;
            // One the engine gave up says nothing to anyone.
            if let Some(call) = calls.running.remove(&id) {
                let _ = call.send(Event::Answer(result));
            }
        }
        Message::Request { id, method, params } => {
            let refusal = |code| Refused::Request(message::answer(&id, Err(refused(code))));
            if method != HTTP_REQUEST {
                return Err(refusal(code::METHOD_NOT_FOUND));
            }
            let Some(call) = running(&calls, &params) else {
                return Err(refusal(code::INVALID_REQUEST));
            };
            let _ = call.send(Event::Request { id, params });
        }
        Message::Notification { method, params } => {
            if method == HTTP_COST
                && let Some(call) = running(&calls, &params)
            {
                let _ = call.send(Event::Cost(params));
            }
        }
    }
    Ok(())
}

/// A call the connector has yet to answer. Dropped, it is over: its requests to the forge go
/// with it, each answered that it serves no call any more, and what the connector still says of
/// it is ignored.
struct InFlight {
    id: u64,
    events: mpsc::UnboundedReceiver<Event>,
    calls: Arc<Mutex<Calls>>,
    lines: mpsc::UnboundedSender<Option<String>>,
    /// The requests the engine has yet to answer.
    asked: Vec<Value>,
}

impl InFlight {
    /// What the connector says next of the call, or why it says nothing more.
    async fn next(&mut self) -> Result<Event, Crash> {
        let event = self.events.recv().await;
        let event = event.ok_or_else(|| locked(&self.calls).crash.unwrap_or(Crash::Closed))?;
        if let Event::Request { id, .. } = &event {
            self.asked.push(id.clone());
        }
        Ok(event)
    }

    fn send(&self, line: String) {
        // Nobody reads any more: the crash says why.
        let _ = self.lines.send(Some(line));
    }

    /// Answers one of its requests.
    fn answer(&mut self, id: &Value, result: Result<Value, RpcError>) {
        if let Some(index) = self.asked.iter().position(|asked| asked == id) {
            self.asked.swap_remove(index);
        }
        self.send(message::answer(id, result));
    }

    fn refuse(&mut self, id: &Value, code: i64) {
        self.answer(id, Err(refused(code)));
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        // Once it isn't running, the reader answers its requests itself.
        locked(&self.calls).running.remove(&self.id);
        let mut asked = std::mem::take(&mut self.asked);
        while let Ok(event) = self.events.try_recv() {
            if let Event::Request { id, .. } = event {
                asked.push(id);
            }
        }
        for id in asked {
            self.refuse(&id, code::INVALID_REQUEST);
        }
    }
}

/// `name` for the life of the program: the names of a manifest's buckets, each kept once.
fn interned(name: &str) -> &'static str {
    static NAMES: LazyLock<Mutex<HashSet<&'static str>>> = LazyLock::new(Mutex::default);
    let mut names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(name) = names.get(name) {
        return name;
    }
    let name: &'static str = Box::leak(name.into());
    names.insert(name);
    name
}

/// The `params` of a call for one instance and credential.
fn params(connection: &Value, arguments: Value) -> Value {
    json!({ "connection": connection, "arguments": arguments })
}
