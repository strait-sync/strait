// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The credentials of a GitHub source, end to end: a GitHub App's (GH-7, GH-A14, PROTO-23),
//! a token of a kind Strait doesn't take, one about to expire (ADR 0010), and one that is
//! another account now (CLI-14, CLI-A3).

use aws_lc_rs::encoding::AsDer;
use aws_lc_rs::rsa::{KeyPair, KeySize};
use base64::Engine as _;
use jiff::{SignedDuration, Timestamp};
use support::INSTALLATION_TOKEN;

use super::*;

const INSTALLATION: u64 = 77;

impl World {
    /// Has the source read with a GitHub App installed on `login`'s account, whose key is a
    /// new one.
    fn read_with_an_app(&self, login: &str) {
        let key = KeyPair::generate(KeySize::Rsa2048).unwrap();
        let der = key.as_der().unwrap();
        let encoded = base64::engine::general_purpose::STANDARD.encode(der.as_ref());
        let pem = format!("-----BEGIN PRIVATE KEY-----\n{encoded}\n-----END PRIVATE KEY-----\n");
        let file = self.dir.join("app.pem");
        std::fs::write(&file, pem).unwrap();
        let mut installations = self.github.installations.lock().unwrap();
        installations.insert(INSTALLATION, login.into());
        self.configure(
            &format!(
                "kind = \"github-pat\"\n                token_file = \"{}\"",
                self.dir.join("gh-token").display()
            ),
            &format!(
                "kind = \"github-app\"\napp_id = 5\ninstallation_id = {INSTALLATION}\n\
                 private_key_file = \"{}\"",
                file.display()
            ),
        );
    }

    /// Replaces `from` in the configuration.
    fn configure(&self, from: &str, to: &str) {
        let file = self.dir.join("strait.toml");
        let before = std::fs::read_to_string(&file).unwrap();
        let after = before.replace(from, to);
        assert_ne!(before, after, "{from}");
        std::fs::write(&file, after).unwrap();
    }

    /// Has GitHub say that the source's token expires in `days`.
    fn expires_in(&self, days: i64) {
        let at = Timestamp::now() + SignedDuration::from_hours(24 * days + 1);
        let at = at.strftime("%Y-%m-%d %H:%M:%S UTC").to_string();
        *self.github.token_headers.lock().unwrap() =
            vec![("github-authentication-token-expiration", at)];
    }
}

/// The claims of a JWT.
fn claims(token: &str) -> serde_json::Value {
    let payload = token.split('.').nth(1).unwrap();
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .unwrap();
    serde_json::from_slice(&payload).unwrap()
}

/// GitHub sees the App's JWT once, where a token is made of it, and the installation's token
/// everywhere else, Git included; neither the key nor a token is logged or sent to the
/// destination.
#[tokio::test(flavor = "multi_thread")]
async fn a_github_app_reads_an_organization() {
    let world = World::new().await;
    world.read_with_an_app("acme");
    let output = world.run_once().await;
    assert_success(&output);
    assert_eq!(
        branches_and_tags(&world.replica()),
        branches_and_tags(&world.source())
    );

    let (exchanges, others): (Vec<_>, Vec<_>) = world
        .github
        .requests()
        .into_iter()
        .partition(|request| request.path.starts_with("/api/v3/app/"));
    assert_eq!(exchanges.len(), 1, "one token for the whole run");
    let jwt = exchanges[0].token().unwrap();
    assert_eq!(claims(&jwt)["iss"], "5");
    assert!(others.iter().any(|request| request.path.contains(".git/")));
    for request in others {
        let token = request.token().unwrap();
        assert!(token.starts_with(INSTALLATION_TOKEN), "{}", request.path);
    }
    let key = std::fs::read_to_string(world.dir.join("app.pem")).unwrap();
    let key = key.lines().nth(1).unwrap();
    for secret in [INSTALLATION_TOKEN, &jwt, &key[..64]] {
        assert!(!logs(&output).contains(secret), "a log line holds a secret");
        for request in world.forgejo.requests() {
            let sent = format!("{:?} {:?}", request.headers, request.body);
            assert!(!sent.contains(secret), "{}", request.path);
        }
    }
    // The installation's token isn't one a person renews.
    assert!(!logs(&output).contains("expires soon"));
}

/// GH-A14: an App installed on a user's account reads that user's personal source, and one
/// installed on another account is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_github_app_reads_the_personal_source_it_is_installed_on() {
    let personal = || {
        World::build(Setup {
            source: ("user", "ada"),
            ..Setup::default()
        })
    };
    let world = personal().await;
    world.read_with_an_app("ada");
    let output = world.run_once().await;
    assert_success(&output);
    assert!(world.forgejo.holds("replicas/dotfiles"));

    let world = personal().await;
    world.read_with_an_app("bob");
    let output = world.run_once().await;
    assert_refused_before_the_sweep(
        &world,
        &output,
        "credentials.gh is another account (id 700001)",
    );
}

/// GH-A3: GitHub names the scopes of a classic token and of an OAuth token, and no other's.
#[tokio::test(flavor = "multi_thread")]
async fn a_classic_token_is_refused_before_the_sweep() {
    let world = World::new().await;
    *world.github.token_headers.lock().unwrap() = vec![("x-oauth-scopes", "repo".into())];
    let output = world.run_once().await;
    assert_refused_before_the_sweep(
        &world,
        &output,
        "a fine-grained personal access token lacking",
    );
}

/// ADR 0010: `expiry_warning` is how long before a token expires each run says so, 30 days
/// by default.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_about_to_expire_is_warned_of() {
    let world = World::new().await;
    let warned = |output: &Output| {
        let logged = logs(output);
        let warnings = logged.lines().filter(|line| line.contains("expires soon"));
        warnings.map(str::to_string).collect::<Vec<_>>()
    };
    let output = world.run_once().await;
    assert_success(&output);
    assert_eq!(
        warned(&output),
        [] as [String; 0],
        "one that doesn't expire"
    );

    world.expires_in(40);
    let output = world.run_once().await;
    assert_success(&output);
    assert_eq!(warned(&output), [] as [String; 0]);

    world.expires_in(10);
    let output = world.run_once().await;
    assert_success(&output);
    let warnings = warned(&output);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("credential=gh") && warnings[0].contains("days_left=10"),
        "{warnings:?}"
    );

    world.configure(
        "[instances.github]",
        "expiry_warning = \"5d\"\n[instances.github]",
    );
    let output = world.run_once().await;
    assert_success(&output);
    assert_eq!(warned(&output), [] as [String; 0]);
}

/// CLI-A3: another account's token stops `run` until `strait credential accept`, by the
/// commands and their exit codes.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_of_another_account_waits_for_credential_accept() {
    let world = World::new().await;
    let accept = async |key: &str| world.strait(&["credential", "accept", key]).await;
    let unused = accept("gh").await;
    assert_eq!(unused.status.code(), Some(3), "{}", logs(&unused));
    assert_success(&world.run_once().await);

    let is_bob = BTreeMap::from([(GITHUB_TOKEN.into(), "bob".into())]);
    *world.github.tokens.lock().unwrap() = is_bob;
    world.forgejo.clear();
    let stopped = world.run_once().await;
    assert_eq!(stopped.status.code(), Some(1));
    let logged = logs(&stopped);
    assert!(
        logged.contains(
            "credentials.gh now resolves to another account (user:700001, not user:583231)"
        ),
        "{logged}"
    );
    assert_eq!(world.forgejo_writes(), [] as [String; 0]);

    let accepted = accept("gh").await;
    assert_success(&accepted);
    let said = String::from_utf8_lossy(&accepted.stdout).into_owned();
    assert!(
        said.starts_with("Accepted credentials.gh as user:700001, which was user:583231"),
        "{said}"
    );
    assert_success(&world.run_once().await);
    let again = accept("gh").await;
    assert_eq!(again.status.code(), Some(3), "{}", logs(&again));
}
