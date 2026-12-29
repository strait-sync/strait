// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The control socket's handshake (PROTO-6, PROTO-11): a client's first message, in the
//! connector protocol's framing, on a surface with versions of its own. Each function leaves
//! the stream at the message after it.

use serde_json::json;
use strait_schema::Version;
use tokio::io::{AsyncBufRead, AsyncWrite, AsyncWriteExt};

use super::contract::{CONTRACT, Misread};
use super::message::{self, Crash, Message, RpcError, code, value};
use super::versions::{listed, settle};
use strait_schema::control::{ControlHandshake, ControlVersion};

/// The version of the control surface both ends share.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settled {
    pub version: Version,
    /// The version this end speaks now, when the one settled on is of the major before it:
    /// worth a warning.
    pub deprecated_by: Option<Version>,
}

/// Why two ends of a control socket don't talk.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error(
        "this end speaks {} of the control messages and the other {}, which have none in common",
        listed(.ours),
        listed(.theirs)
    )]
    NoSharedVersion {
        ours: Vec<Version>,
        theirs: Vec<Version>,
    },
    /// The first message is the handshake, and it or its answer was something else.
    #[error("the other end didn't open with a handshake")]
    NoHandshake,
    /// The field at fault.
    #[error("{0}")]
    Misread(String),
    #[error("the other end can't be talked to: {0}")]
    Crashed(Crash),
}

/// Opens a connection to the daemon as a client that speaks `speaks`.
pub async fn connect(
    input: &mut (impl AsyncBufRead + Unpin),
    output: &mut (impl AsyncWrite + Unpin),
    speaks: &[Version],
) -> Result<Settled, Error> {
    let handshake = message::request(1, "handshake", value(handshake(speaks)));
    write(output, handshake).await?;
    match next(input).await? {
        Message::Answer {
            id,
            result: Ok(answer),
        } if id == json!(1) => agree(speaks, &answer),
        _ => Err(Error::NoHandshake),
    }
}

/// Takes a client's handshake, as a daemon that speaks `speaks`. A client it shares no
/// version with is told so by the versions it is answered.
pub async fn accept(
    input: &mut (impl AsyncBufRead + Unpin),
    output: &mut (impl AsyncWrite + Unpin),
    speaks: &[Version],
) -> Result<Settled, Error> {
    let Message::Request { id, method, params } = next(input).await? else {
        return Err(Error::NoHandshake);
    };
    if method != "handshake" {
        let first = RpcError::new(code::INVALID_REQUEST, "the first call is `handshake`");
        write(output, message::answer(&id, Err(first))).await?;
        return Err(Error::NoHandshake);
    }
    let agreed = agree(speaks, &params);
    let answer = match &agreed {
        Err(misread @ Error::Misread(_)) => {
            Err(RpcError::new(code::INVALID_PARAMS, misread.to_string()))
        }
        _ => Ok(value(handshake(speaks))),
    };
    write(output, message::answer(&id, answer)).await?;
    agreed
}

fn handshake(speaks: &[Version]) -> ControlHandshake {
    ControlHandshake {
        versions: speaks.iter().copied().map(ControlVersion::from).collect(),
    }
}

/// What this end settles on with one that sent `theirs`.
fn agree(ours: &[Version], theirs: &serde_json::Value) -> Result<Settled, Error> {
    let misread = |misread: Misread| Error::Misread(misread.of("the other end's handshake"));
    let theirs: ControlHandshake = CONTRACT.read("ControlHandshake", theirs).map_err(misread)?;
    let theirs: Vec<Version> = theirs.versions.iter().map(Version::from).collect();
    match settle(ours, &theirs) {
        Some(agreed) => Ok(Settled {
            version: agreed.version,
            deprecated_by: agreed.behind,
        }),
        None => Err(Error::NoSharedVersion {
            ours: ours.to_vec(),
            theirs,
        }),
    }
}

async fn next(input: &mut (impl AsyncBufRead + Unpin)) -> Result<Message, Error> {
    let next = message::next(input, &mut Vec::new()).await;
    next.map_err(Error::Crashed)
}

async fn write(output: &mut (impl AsyncWrite + Unpin), line: String) -> Result<(), Error> {
    let line = line + "\n";
    let written = output.write_all(line.as_bytes()).await;
    let written = written.and(output.flush().await);
    written.map_err(|error| Error::Crashed(Crash::Stream(error.kind())))
}
