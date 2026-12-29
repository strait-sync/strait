// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The framing and the envelopes: JSON-RPC 2.0 as newline-delimited JSON (PROTO-6). A message
//! is one line of UTF-8, and a newline inside one of its strings is escaped, as JSON does.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

/// Why a peer can't be talked to any more. A connector it happens to has crashed (PROTO-20).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Crash {
    #[error("it closed its end")]
    Closed,
    #[error("it wrote a line that isn't one complete JSON-RPC message")]
    NotAMessage,
    #[error("it answered a call nobody made")]
    Unasked,
    #[error("its stream failed: {0}")]
    Stream(std::io::ErrorKind),
}

/// The codes JSON-RPC reserves, and the one of a call that failed.
pub(crate) mod code {
    pub(crate) const INVALID_REQUEST: i64 = -32600;
    pub(crate) const METHOD_NOT_FOUND: i64 = -32601;
    pub(crate) const INVALID_PARAMS: i64 = -32602;
    pub(crate) const INTERNAL: i64 = -32603;
    /// The call was made and has no result: its `data` says why.
    pub(crate) const FAILED: i64 = -32000;
}

/// A JSON-RPC error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RpcError {
    pub(crate) code: i64,
    pub(crate) message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) data: Option<Value>,
}

impl RpcError {
    pub(crate) fn new(code: i64, message: impl Into<String>) -> Self {
        RpcError {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub(crate) fn failed(data: impl Serialize) -> Self {
        RpcError {
            code: code::FAILED,
            message: "the call has no result".into(),
            data: Some(value(data)),
        }
    }
}

/// A message, its envelope read.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Message {
    Request {
        /// A number or a string, which its answer repeats.
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    Answer {
        id: Value,
        result: Result<Value, RpcError>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    jsonrpc: String,
    #[serde(default, deserialize_with = "present")]
    id: Option<Value>,
    method: Option<String>,
    #[serde(default, deserialize_with = "present")]
    params: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    result: Option<Value>,
    error: Option<RpcError>,
}

/// A field that is there, `null` included.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

impl Message {
    fn read(line: &[u8]) -> Option<Message> {
        let envelope: Envelope = serde_json::from_slice(line).ok()?;
        if envelope.jsonrpc != "2.0" {
            return None;
        }
        let named = |id: &Value| id.is_string() || id.is_number();
        match envelope {
            Envelope {
                id,
                method: Some(method),
                params,
                result: None,
                error: None,
                ..
            } => {
                let params = params.unwrap_or_else(|| json!({}));
                if !(params.is_object() || params.is_array()) {
                    return None;
                }
                match id {
                    Some(id) if named(&id) => Some(Message::Request { id, method, params }),
                    Some(_) => None,
                    None => Some(Message::Notification { method, params }),
                }
            }
            Envelope {
                id: Some(id),
                method: None,
                params: None,
                result,
                error,
                ..
            } => {
                let result = match (result, error) {
                    (Some(result), None) if named(&id) => Ok(result),
                    // An error with no id is about a message its sender couldn't read.
                    (None, Some(error)) if named(&id) || id.is_null() => Err(error),
                    _ => return None,
                };
                Some(Message::Answer { id, result })
            }
            _ => None,
        }
    }
}

/// A value as JSON. The generated types and the envelopes always have one.
pub(crate) fn value(of: impl Serialize) -> Value {
    serde_json::to_value(of).expect("a message is JSON")
}

pub(crate) fn request(id: u64, method: &str, params: Value) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string()
}

pub(crate) fn notification(method: &str, params: Value) -> String {
    json!({ "jsonrpc": "2.0", "method": method, "params": params }).to_string()
}

pub(crate) fn answer(id: &Value, result: Result<Value, RpcError>) -> String {
    match result {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(error) => json!({ "jsonrpc": "2.0", "id": id, "error": error }),
    }
    .to_string()
}

/// The next message of `input`. A line cut off by the end of the stream is no message.
/// Dropped before it answers, it loses nothing: what it read of a line stays in `line` for the
/// next call.
pub(crate) async fn next(
    input: &mut (impl AsyncBufRead + Unpin),
    line: &mut Vec<u8>,
) -> Result<Message, Crash> {
    input
        .read_until(b'\n', line)
        .await
        .map_err(|error| Crash::Stream(error.kind()))?;
    if line.is_empty() {
        return Err(Crash::Closed);
    }
    let message = line.strip_suffix(b"\n").and_then(Message::read);
    line.clear();
    message.ok_or(Crash::NotAMessage)
}

/// The messages a peer writes.
pub(crate) struct Messages<R> {
    input: BufReader<R>,
    line: Vec<u8>,
}

impl<R: AsyncRead + Unpin> Messages<R> {
    pub(crate) fn new(input: R) -> Self {
        Messages {
            input: BufReader::new(input),
            line: Vec::new(),
        }
    }

    pub(crate) async fn next(&mut self) -> Result<Message, Crash> {
        next(&mut self.input, &mut self.line).await
    }
}

/// Writes each message sent to it on its line, until a `None` or until every sender is gone,
/// then closes the stream. It answers why it stopped before that, when the peer no longer
/// reads.
pub(crate) async fn write<W: AsyncWrite + Unpin>(
    mut output: W,
    mut messages: mpsc::UnboundedReceiver<Option<String>>,
) -> Result<(), Crash> {
    while let Some(Some(mut message)) = messages.recv().await {
        message.push('\n');
        let written = match output.write_all(message.as_bytes()).await {
            Ok(()) => output.flush().await,
            failed => failed,
        };
        written.map_err(|error| Crash::Stream(error.kind()))?;
    }
    let _ = output.shutdown().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_one_whole_message_or_none() {
        for (line, about) in [
            ("", "a blank line"),
            ("{", "a message cut short"),
            ("starting up", "a log line"),
            ("[]", "a batch, which nothing here sends"),
            (r#"{"id":1,"method":"list","params":{}}"#, "no version"),
            (
                r#"{"jsonrpc":"1.0","id":1,"method":"list"}"#,
                "JSON-RPC 1.0",
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"method":"list"}{"jsonrpc":"2.0"}"#,
                "two on a line",
            ),
            (
                r#"{"jsonrpc":"2.0","id":1}"#,
                "neither a call nor an answer",
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"result":1,"error":{"code":1,"message":""}}"#,
                "a result and an error",
            ),
            (r#"{"jsonrpc":"2.0","id":null,"method":"list"}"#, "no id"),
            (
                r#"{"jsonrpc":"2.0","id":{},"result":1}"#,
                "an object for an id",
            ),
            (
                r#"{"jsonrpc":"2.0","method":"list","params":3}"#,
                "a number for params",
            ),
            (
                r#"{"jsonrpc":"2.0","method":"list","extra":3}"#,
                "an unknown member",
            ),
        ] {
            assert_eq!(Message::read(line.as_bytes()), None, "{about}");
        }
        assert_eq!(
            Message::read(b"{\"jsonrpc\":\"2.0\",\"method\":\"\xff\"}"),
            None
        );
    }

    #[test]
    fn a_result_can_be_null_and_an_error_can_name_no_call() {
        assert_eq!(
            Message::read(br#"{"jsonrpc":"2.0","id":"a","result":null}"#),
            Some(Message::Answer {
                id: json!("a"),
                result: Ok(Value::Null)
            })
        );
        let error = br#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"x"}}"#;
        assert!(matches!(
            Message::read(error),
            Some(Message::Answer {
                id: Value::Null,
                result: Err(_)
            })
        ));
    }
}
