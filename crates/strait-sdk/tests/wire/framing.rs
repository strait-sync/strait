// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The framing (PROTO-6, PROTO-A8): one message to a line, and any other line is a crash.

use std::io::ErrorKind;
use std::time::Duration;

use serde_json::{Value, json};
use strait_sdk::protocol::{DerivePath, DerivedPath, Handshake, Outcome, SurfaceVersions};
use strait_sdk::wire::{ConnectError, Crash, Session};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex};
use tokio::time::timeout;

use crate::support::{context, manifest, offline, plugin};

fn name(name: &str) -> DerivePath {
    DerivePath { name: name.into() }
}

#[tokio::test]
async fn every_message_is_one_line_and_a_newline_in_a_string_crosses_escaped() {
    let (connector, _session, mut peer) = plugin(offline()).await;
    let ((), derived) = tokio::join!(
        async {
            let line = peer.line().await.unwrap();
            assert!(line.contains(r"two\nlines"), "{line}");
            let call = serde_json::from_str(&line).unwrap();
            peer.answer(&call, json!({ "name": "back\nagain" })).await;
        },
        connector.derive_path(name("two\nlines"))
    );
    assert_eq!(
        derived,
        Ok(DerivedPath {
            name: "back\nagain".into()
        })
    );
}

/// Calls are made side by side, and answered in any order.
#[tokio::test]
async fn answers_reach_their_own_calls_whatever_their_order() {
    let (connector, _session, mut peer) = plugin(offline()).await;
    let (one, two, ()) = tokio::join!(
        connector.derive_path(name("one")),
        connector.derive_path(name("two")),
        async {
            let first = peer.message().await;
            let second = peer.message().await;
            for call in [second, first] {
                let named = call["params"]["arguments"].clone();
                peer.answer(&call, named).await;
            }
        }
    );
    assert_eq!(one.unwrap().name, "one");
    assert_eq!(two.unwrap().name, "two");
}

#[tokio::test]
async fn a_line_that_isnt_one_complete_message_is_a_crash() {
    let answer = r#"{"jsonrpc":"2.0","id":2,"result":{"name":"a"}}"#;
    let lines = [
        ("listening\n".to_string(), Crash::NotAMessage),
        ("\n".to_string(), Crash::NotAMessage),
        (format!("[{answer}]\n"), Crash::NotAMessage),
        (format!("{answer}{answer}\n"), Crash::NotAMessage),
        // Cut in two by a newline that isn't escaped.
        (
            answer.replace("\"a\"", "\"a\nb\"") + "\n",
            Crash::NotAMessage,
        ),
        (answer.replace("2,", "900,") + "\n", Crash::Unasked),
    ];
    for (line, crash) in lines {
        let (connector, session, mut peer) = plugin(offline()).await;
        let (derived, ()) = tokio::join!(connector.derive_path(name("a")), async {
            peer.message().await;
            peer.write(line.as_bytes()).await;
        });
        assert_eq!(derived, Err(Outcome::Unavailable), "{line:?}");
        assert_eq!(session.crashed().await, crash, "{line:?}");
        // Nothing more is sent to it, and no later call waits for it.
        assert_eq!(
            connector.derive_path(name("b")).await,
            Err(Outcome::Unavailable)
        );
        assert_eq!(peer.line().await, None, "its input is closed");
    }
}

#[tokio::test]
async fn a_connector_that_ends_or_is_cut_off_inside_a_line_is_a_crash() {
    for (last, crash) in [
        ("", Crash::Closed),
        (r#"{"jsonrpc":"2.0","id":2,"#, Crash::NotAMessage),
        // Whole, but for the newline that says so.
        (
            r#"{"jsonrpc":"2.0","id":2,"result":{"name":"a"}}"#,
            Crash::NotAMessage,
        ),
    ] {
        let (connector, session, mut peer) = plugin(offline()).await;
        let (derived, ()) = tokio::join!(connector.derive_path(name("a")), async {
            peer.message().await;
            peer.write(last.as_bytes()).await;
            drop(peer);
        });
        assert_eq!(derived, Err(Outcome::Unavailable), "{last:?}");
        assert_eq!(session.crashed().await, crash, "{last:?}");
    }
}

/// The connector's input closes with the last of the engine's hold on it, which is how it
/// learns that it is to end.
#[tokio::test]
async fn the_end_of_the_session_closes_the_connectors_input() {
    let (connector, session, mut peer) = plugin(offline()).await;
    drop(session);
    let (derived, ()) = tokio::join!(connector.derive_path(name("a")), async {
        let call = peer.message().await;
        peer.answer(&call, json!({ "name": "a" })).await;
    });
    assert!(derived.is_ok(), "the connector holds the session");
    drop(connector);
    assert_eq!(peer.line().await, None);
}

/// A connector that closed its input and not its output says nothing more, and its silence is
/// no reason to wait: not for the handshake, nor for a call.
#[tokio::test]
async fn a_connector_that_no_longer_reads_is_a_crash() {
    let patience = Duration::from_secs(5);
    let broken = Crash::Stream(ErrorKind::BrokenPipe);

    let (input, _said) = duplex(64 * 1024);
    let (output, heard) = duplex(64 * 1024);
    drop(heard);
    let session = timeout(
        patience,
        Session::connect(input, output, Handshake::current()),
    )
    .await;
    let refused = session.expect("the handshake ends").unwrap_err();
    assert_eq!(refused, ConnectError::Crashed(broken));

    let (input, mut says) = duplex(64 * 1024);
    let (output, hears) = duplex(64 * 1024);
    let (session, ()) = tokio::join!(
        Session::connect(input, output, Handshake::current()),
        async {
            let mut hears = BufReader::new(hears);
            let mut line = String::new();
            hears.read_line(&mut line).await.unwrap();
            let shaking: Value = serde_json::from_str(&line).unwrap();
            let manifest = manifest(&SurfaceVersions::current());
            let answer = json!({ "jsonrpc": "2.0", "id": shaking["id"], "result": manifest });
            says.write_all(format!("{answer}\n").as_bytes())
                .await
                .unwrap();
        }
    );
    let session = session.unwrap();
    let connector = session.connector(context(offline()));
    let derived = timeout(patience, connector.derive_path(name("a"))).await;
    assert_eq!(derived.expect("the call ends"), Err(Outcome::Unavailable));
    let crash = timeout(patience, session.crashed()).await;
    assert_eq!(crash.expect("the session ends"), broken);
}
