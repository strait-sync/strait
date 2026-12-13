// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `strait run --once` with the example connector: a fake-forge organization's repositories
//! and refs replicated to another fake forge, with no network (PROTO-34, ticket #10).

// The offline GitHub and Forgejo there go unused here.
#[allow(dead_code)]
mod support;

use std::process::Output;

use strait_engine::clock::{Clock, SystemClock};
use strait_fake_forge::Forge;
use support::{refs, sh};

const SOURCE_TOKEN: &str = "fake-SENTINEL-source-token";
const DESTINATION_TOKEN: &str = "fake-SENTINEL-destination-token";

/// An address nothing answers on (RFC 5737): every proxy points there, so a request that
/// would leave the host fails, and only the loopback interface is reached directly.
const NOWHERE: &str = "http://192.0.2.1:9";

#[tokio::test(flavor = "multi_thread")]
async fn run_once_replicates_a_fake_forge_organization_with_no_network() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // The binary reads the system's clock, and so do the forges.
    let clock = || move || SystemClock.now();
    let source = Forge::serve(root.join("source"), clock()).await;
    source.organization("acme");
    source.user("ada", SOURCE_TOKEN);
    let widgets = source.repository("acme", "widgets");
    let gadgets = source.repository("acme", "gadgets");
    let destination = Forge::serve(root.join("destination"), clock()).await;
    destination.organization("replicas");
    destination.user("strait-bot", DESTINATION_TOKEN);
    sh(
        root,
        &format!(
            "git init -q -b main work
             cd work
             echo one > f && git add f && git commit -qm one
             git tag -a v1 -m 'release one'
             git checkout -qb feature && echo two > f && git commit -qam two
             git push -q {widgets} main feature v1
             git push -q {gadgets} main",
            widgets = widgets.display(),
            gadgets = gadgets.display(),
        ),
    );
    source.pushed("acme", "widgets");
    source.pushed("acme", "gadgets");

    std::fs::write(root.join("source-token"), format!("{SOURCE_TOKEN}\n")).unwrap();
    std::fs::write(
        root.join("strait.toml"),
        format!(
            r#"
            [instances.alpha]
            kind = "fake-forge"
            url = "{source_url}"

            [instances.beta]
            kind = "fake-forge"
            url = "{destination_url}"

            [credentials.ada]
            instance = "alpha"
            kind = "token"
            token_file = "{token_file}"

            [credentials.bot]
            instance = "beta"
            kind = "token"
            token_env = "STRAIT_TEST_DESTINATION_TOKEN"

            [syncs.main]
            source = {{ credential = "ada", org = "acme" }}

            [syncs.main.destinations.home]
            credential = "bot"
            org = "replicas"
            "#,
            source_url = source.url(),
            destination_url = destination.url(),
            token_file = root.join("source-token").display(),
        ),
    )
    .unwrap();

    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_strait"))
        .args(["run", "--once", "--config"])
        .arg(root.join("strait.toml"))
        .arg("--data-dir")
        .arg(root.join("data"))
        .env("STRAIT_TEST_DESTINATION_TOKEN", DESTINATION_TOKEN)
        .env("RUST_LOG", "trace")
        .envs(
            ["http_proxy", "https_proxy", "all_proxy"]
                .into_iter()
                .flat_map(|name| [(name.to_string(), NOWHERE), (name.to_uppercase(), NOWHERE)]),
        )
        .env("no_proxy", "127.0.0.1")
        .env("NO_PROXY", "127.0.0.1")
        .output()
        .await
        .unwrap();
    assert!(output.status.success(), "strait failed:\n{}", logs(&output));
    let logs = logs(&output);
    for token in [SOURCE_TOKEN, DESTINATION_TOKEN] {
        assert!(!logs.contains(token), "a log line holds a token");
    }

    for name in ["widgets", "gadgets"] {
        let mut replicated = refs(&destination.path("replicas", name));
        assert!(replicated.remove("refs/strait/replica").is_some(), "{name}");
        assert_eq!(replicated, refs(&source.path("acme", name)), "{name}");
        let replica = destination.get("replicas", name).unwrap();
        assert!(replica.features_off, "{name}");
    }
    for (forge, token) in [(&source, SOURCE_TOKEN), (&destination, DESTINATION_TOKEN)] {
        for request in forge.requests() {
            assert_eq!(request.token.as_deref(), Some(token), "{}", request.path);
        }
    }
}

fn logs(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}
