// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `strait connector serve <name>`: a core connector in a process of its own, over its
//! standard input and output (PROTO-21, PROTO-A8).

use std::process::Stdio;
use std::time::Duration;

use bytes::Bytes;
use strait_sdk::ConnectorContext;
use strait_sdk::protocol::{Handshake, ObjectPath, RepositoryPath};
use strait_sdk::transport::{HttpService, TransportError};
use strait_sdk::wire::{Crash, Session};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tower::service_fn;
use tower::util::BoxCloneSyncService;

fn serve(name: &str) -> Child {
    Command::new(env!("CARGO_BIN_EXE_strait"))
        .args(["connector", "serve", name])
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

async fn session(served: &mut Child) -> Session {
    let (input, output) = (served.stdout.take().unwrap(), served.stdin.take().unwrap());
    let session = Session::connect(input, output, Handshake::current());
    session.await.unwrap()
}

/// How a process ended, and what it wrote to its standard error.
async fn ended(mut served: Child) -> (Option<i32>, String) {
    let mut error = String::new();
    let mut stderr = served.stderr.take().unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(20), async {
        stderr.read_to_string(&mut error).await.unwrap();
        served.wait().await.unwrap()
    });
    (ended.await.expect("it ends").code(), error)
}

#[tokio::test]
async fn each_core_connector_is_served_over_its_standard_input_and_output() {
    for (name, url, page) in [
        (
            "github",
            "https://github.com/",
            "https://github.com/acme/widgets",
        ),
        (
            "forgejo",
            "https://forge.example/",
            "https://forge.example/acme/widgets",
        ),
        (
            "gitlab",
            "https://forge.example/",
            "https://forge.example/acme/widgets",
        ),
    ] {
        let mut served = serve(name);
        let session = session(&mut served).await;
        assert_eq!(session.manifest().id, name);
        assert_eq!(session.deprecations(), []);
        let transport: HttpService =
            BoxCloneSyncService::new(service_fn(|_: http::Request<Bytes>| async {
                Err(TransportError::Unavailable)
            }));
        let connector = session.connector(ConnectorContext {
            instance: name.into(),
            url: url.parse().unwrap(),
            credential: "bot".into(),
            credential_kind: session.manifest().credential_kinds[0].name.clone(),
            engine: Handshake::current().capabilities,
            transport,
        });
        let widgets = RepositoryPath {
            owner: "acme".into(),
            name: "widgets".into(),
        };
        let of = ObjectPath::Repository {
            owner: widgets.owner,
            name: widgets.name,
        };
        assert_eq!(connector.url_of(&of).await.unwrap().as_str(), page);
        // It ends with the engine's hold on it, and says nothing went wrong.
        drop((session, connector));
        let (code, error) = ended(served).await;
        assert_eq!(code, Some(0), "{error}");
        assert_eq!(error, "");
    }
}

#[tokio::test]
async fn a_name_no_connector_has_is_a_usage_error_that_names_those_there_are() {
    let served = serve("bitbucket");
    let (code, error) = ended(served).await;
    assert_eq!(code, Some(3), "{error}");
    assert!(
        error.contains("no connector is named \"bitbucket\""),
        "{error}"
    );
    assert!(
        error.contains("forgejo, github, gitlab") || error.contains("fake-forge"),
        "{error}"
    );
}

#[tokio::test]
async fn an_input_that_isnt_the_protocol_ends_it_with_a_failure() {
    let mut served = serve("github");
    let mut stdin = served.stdin.take().unwrap();
    stdin.write_all(b"hello\n").await.unwrap();
    let (code, error) = ended(served).await;
    assert_eq!(code, Some(1), "{error}");
    assert!(error.contains(&Crash::NotAMessage.to_string()), "{error}");
}

/// PROTO-18: no dynamic loading of any kind. The lock file holds everything the binary could
/// link, on any platform.
#[test]
fn nothing_the_binary_links_loads_code_at_run_time() {
    let lock = concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock");
    let lock = std::fs::read_to_string(lock).unwrap();
    let packages: Vec<&str> = lock
        .lines()
        .filter_map(|line| line.strip_prefix("name = \"")?.strip_suffix('"'))
        .collect();
    assert!(packages.contains(&"strait-engine"));
    for loader in [
        "abi_stable",
        "dlopen",
        "dlopen2",
        "extism",
        "libloading",
        "sharedlib",
        "stabby",
        "wasmer",
        "wasmi",
        "wasmtime",
    ] {
        assert!(!packages.contains(&loader), "{loader} loads code");
    }
}
