// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! A control client and the daemon (PROTO-6, PROTO-A1, PROTO-A8): on a Unix socket, the same
//! framing and the same negotiation, on a surface of their own.

use serde_json::json;
use strait_schema::Version;
use strait_sdk::wire::{Crash, control};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

const fn version(major: u64, minor: u64) -> Version {
    Version {
        major,
        minor,
        patch: 0,
    }
}

type Shaken = Result<control::Settled, control::Error>;

/// A client that speaks `client`, and a daemon that speaks `daemon`, on one socket.
async fn shake(client: &[Version], daemon: &[Version]) -> (Shaken, Shaken) {
    let (mut near, mut far) = UnixStream::pair().unwrap();
    let ((near, mut near_out), (far, mut far_out)) = (near.split(), far.split());
    let (mut near, mut far) = (BufReader::new(near), BufReader::new(far));
    tokio::join!(
        control::connect(&mut near, &mut near_out, client),
        control::accept(&mut far, &mut far_out, daemon),
    )
}

#[tokio::test]
async fn a_control_client_negotiates_the_control_surface_when_it_connects() {
    let (client, daemon) = shake(&[version(1, 2)], &[version(1, 4), version(2, 0)]).await;
    let (client, daemon) = (client.unwrap(), daemon.unwrap());
    assert_eq!(client.version, version(1, 2));
    assert_eq!(daemon.version, version(1, 2));
    // Only the daemon has a newer major to move to.
    assert_eq!(client.deprecated_by, None);
    assert_eq!(daemon.deprecated_by, Some(version(2, 0)));

    let current = [strait_schema::control::VERSION];
    let (client, daemon) = shake(&current, &current).await;
    assert_eq!(client.unwrap().version, current[0]);
    assert_eq!(daemon.unwrap().version, current[0]);
}

#[tokio::test]
async fn a_control_client_with_no_version_in_common_is_refused_at_both_ends() {
    let (client, daemon) = shake(&[version(3, 0)], &[version(1, 4), version(2, 0)]).await;
    assert_eq!(
        client.unwrap_err().to_string(),
        "this end speaks 3.0 of the control messages and the other 1.4 and 2.0, which have none \
         in common"
    );
    assert!(matches!(
        daemon,
        Err(control::Error::NoSharedVersion { .. })
    ));
}

/// What a client in any language reads and writes.
#[tokio::test]
async fn a_control_client_reads_one_message_to_a_line() {
    let (mut near, mut far) = UnixStream::pair().unwrap();
    let (far, mut far_out) = far.split();
    let mut far = BufReader::new(far);
    let speaks = [version(1, 4)];
    let handshake = json!({
        "jsonrpc": "2.0", "id": "hello", "method": "handshake",
        "params": { "versions": [{ "major": 1, "minor": 9 }] }
    });
    near.write_all(format!("{handshake}\n").as_bytes())
        .await
        .unwrap();
    let accepted = control::accept(&mut far, &mut far_out, &speaks).await;
    assert_eq!(accepted.unwrap().version, version(1, 4));
    let mut answer = String::new();
    BufReader::new(&mut near)
        .read_line(&mut answer)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(answer.strip_suffix('\n').unwrap()).unwrap(),
        json!({
            "jsonrpc": "2.0", "id": "hello",
            "result": { "versions": [{ "major": 1, "minor": 4 }] }
        })
    );
}

#[tokio::test]
async fn a_control_client_that_says_something_else_first_is_refused() {
    let request = |method: &str, params: &str| {
        format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{params}}}"#)
    };
    let refused = |message: String| async move {
        let (mut near, mut far) = UnixStream::pair().unwrap();
        near.write_all(message.as_bytes()).await.unwrap();
        near.shutdown().await.unwrap();
        let (far, mut far_out) = far.split();
        let mut far = BufReader::new(far);
        let accepted = control::accept(&mut far, &mut far_out, &[version(1, 4)]).await;
        accepted.unwrap_err()
    };
    let garbage = refused("GET / HTTP/1.1\r\n".into()).await;
    assert_eq!(garbage, control::Error::Crashed(Crash::NotAMessage));
    assert_eq!(
        refused(String::new()).await,
        control::Error::Crashed(Crash::Closed)
    );
    let first = refused(request("status", "{}") + "\n").await;
    assert_eq!(first, control::Error::NoHandshake);
    let float = r#"{"versions":[{"major":1.0,"minor":4}]}"#;
    assert_eq!(
        refused(request("handshake", float) + "\n")
            .await
            .to_string(),
        "`versions[0].major` in the other end's handshake is what the schema takes, and not \
         the types generated from it"
    );
}
