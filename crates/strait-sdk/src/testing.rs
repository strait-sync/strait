// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! A connector over the wire for a connector's own suite (PROTO-A8): the tests written for it
//! in process run again, unchanged, with every call in the protocol's framing.
//!
//! [`start`] gives the connector in process, unless [`SERVED_BY`] names the `strait` binary
//! that serves it.

use std::process::Stdio;
use std::sync::{Arc, LazyLock, mpsc};

use tokio::io::{AsyncRead, AsyncWrite, duplex, split};
use tokio::process::Command;
use tokio::runtime::{Builder, Runtime};

use crate::protocol::{Handshake, Manifest};
use crate::wire::{Session, serve};
use crate::{Connector, ConnectorContext};

/// The environment variable that names a `strait` binary: the connectors a suite starts are
/// then `strait connector serve`'s.
pub const SERVED_BY: &str = "STRAIT_TEST_SERVED_BY";

/// Where the sessions run: a test's own runtime ends with the test, and one with a paused
/// clock never waits for a process.
static SESSIONS: LazyLock<Runtime> = LazyLock::new(|| {
    let mut builder = Builder::new_multi_thread();
    let runtime = builder.worker_threads(2).enable_all().build();
    runtime.expect("a runtime for the sessions")
});

/// The connector `new` makes, which [`SERVED_BY`]'s binary serves under the same kind.
///
/// # Panics
///
/// When the binary doesn't serve that connector as `new` makes it.
pub fn start<C: Connector + 'static>(
    new: fn(ConnectorContext) -> C,
    context: ConnectorContext,
) -> Arc<dyn Connector> {
    let here = new(context.clone());
    let manifest = here.manifest();
    match served(&manifest.id) {
        Some(session) => {
            assert_eq!(session.manifest(), &manifest, "the binary is of this build");
            session.connector(context)
        }
        None => Arc::new(here),
    }
}

/// The connector `new` makes, behind the harness in this process when [`start`]'s are over the
/// wire: a variant that no binary serves.
///
/// # Panics
///
/// When the harness doesn't shake hands.
pub fn start_here<C: Connector + 'static>(
    new: impl Fn(ConnectorContext) -> C + Send + Sync + 'static,
    context: ConnectorContext,
) -> Arc<dyn Connector> {
    let here = new(context.clone());
    match std::env::var_os(SERVED_BY) {
        Some(_) => {
            looped(here.manifest(), move |context| Arc::new(new(context))).connector(context)
        }
        None => Arc::new(here),
    }
}

/// A session with the connector of that kind, each in a process of its own, when
/// [`SERVED_BY`] names the binary that serves it.
///
/// # Panics
///
/// When the binary doesn't serve it.
pub fn served(kind: &str) -> Option<Session> {
    let binary = std::env::var_os(SERVED_BY)?;
    let mut command = Command::new(binary);
    command.args(["connector", "serve", kind]).env_clear();
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    let _entered = SESSIONS.enter();
    let mut process = command.spawn().expect("the binary that serves connectors");
    let streams = process.stdout.take().zip(process.stdin.take());
    let (input, output) = streams.expect("both are piped");
    // It ends when the session closes its input, and is waited for so that none is left.
    SESSIONS.spawn(async move { process.wait().await });
    Some(connected(input, output))
}

/// A session with a connector behind the harness in this process: for what no binary serves.
///
/// # Panics
///
/// When the two don't shake hands.
pub fn looped(
    manifest: Manifest,
    start: impl Fn(ConnectorContext) -> Arc<dyn Connector> + Send + Sync + 'static,
) -> Session {
    let (near, far) = duplex(64 * 1024);
    let (input, output) = split(far);
    SESSIONS.spawn(serve(manifest, start, input, output));
    let (input, output) = split(near);
    connected(input, output)
}

/// The session over a connector's output and input, once both ends shook hands.
///
/// # Panics
///
/// When they don't.
pub fn connected(
    input: impl AsyncRead + Unpin + Send + 'static,
    output: impl AsyncWrite + Unpin + Send + 'static,
) -> Session {
    let (sender, connected) = mpsc::channel();
    SESSIONS.spawn(async move {
        let _ = sender.send(Session::connect(input, output, Handshake::current()).await);
    });
    let connected = connected.recv().expect("the runtime outlives every test");
    connected.unwrap_or_else(|error| panic!("{error}"))
}
