// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The two credential kinds at the probe (GH-7, GH-9, GH-A3): a fine-grained token's
//! expiry, a classic one refused, and whose account a GitHub App is installed on.

use super::*;

const INSTALLATION: &str = include_str!("../../tests/fixtures/installation-repositories.json");

/// The answer to a probe, with a header GitHub adds for the token it was asked with.
fn answered(header: &'static str, value: &str) -> Response<Bytes> {
    let mut response = ok(PROBE_USER);
    response
        .headers_mut()
        .insert(header, value.parse().unwrap());
    response
}

async fn probe_of(response: Response<Bytes>) -> Result<strait_sdk::protocol::Probe, Outcome> {
    let replay = Replay::new([response]);
    let github = connector(&replay, "https://github.com");
    github.probe(&user("ada")).await
}

#[tokio::test]
async fn the_probe_reads_when_a_token_expires() {
    const HEADER: &str = "github-authentication-token-expiration";
    for value in [
        "2027-01-09 21:40:57 UTC",
        "2027-01-09 23:40:57 +0200",
        "2027-01-09 21:40:57 +0000",
    ] {
        let probe = probe_of(answered(HEADER, value)).await.unwrap();
        let expires_at = probe.expires_at.map(|at| at.to_string());
        assert_eq!(
            expires_at.as_deref(),
            Some("2027-01-09T21:40:57Z"),
            "{value}"
        );
    }
    // A token with no such header doesn't expire. One it can't read holds nothing back.
    assert_eq!(probe_of(ok(PROBE_USER)).await.unwrap().expires_at, None);
    let unread = probe_of(answered(HEADER, "some day")).await.unwrap();
    assert_eq!(unread.expires_at, None);
}

/// A classic token has its scopes on every answer, none of them included; an OAuth token
/// too.
#[tokio::test]
async fn a_classic_token_is_refused() {
    for scopes in ["repo, read:org", ""] {
        let refused = probe_of(answered("x-oauth-scopes", scopes)).await;
        assert_eq!(
            refused.unwrap_err(),
            Outcome::refused("a fine-grained personal access token"),
            "{scopes:?}"
        );
    }
}

#[tokio::test]
async fn an_apps_account_is_the_one_its_installation_is_on() {
    let app =
        PROBE_ORGANIZATION.replace(r#""viewer": { "databaseId": 583231, "login": "ada" },"#, "");
    let replay = Replay::new([ok(&app), ok(INSTALLATION)]);
    let github = connector_with(&replay, "https://github.com", "github-app");
    let probe = github.probe(&org("acme")).await.unwrap();
    assert_eq!(
        probe.account,
        Account {
            id: 1001,
            login: "acme".into()
        }
    );
    assert_eq!(probe.namespace.unwrap().id, 1001);
    // The engine got the token: it knows its expiry, and the connector doesn't.
    assert_eq!(probe.expires_at, None);

    // An App's `viewer` is its bot: it isn't asked for.
    let query = replay.requests.lock().unwrap()[0].0.body().clone();
    let query = String::from_utf8(query.to_vec()).unwrap();
    assert!(!query.contains("viewer"), "{query}");
    let (method, uri, bucket, _) = replay.requests()[1].clone();
    assert_eq!(
        (method.as_str(), uri.as_str(), bucket),
        (
            "GET",
            "https://api.github.com/installation/repositories?per_page=1",
            Some(REST)
        )
    );
}

/// Nothing says whose account an installation with no repository is on. A personal source is
/// read by its own user's alone, so it is refused there; an organization that has none left is
/// still read, or the replica of its last one would never be orphaned.
#[tokio::test]
async fn an_app_that_reaches_no_repository_reads_an_organization_alone() {
    let none = r#"{"total_count":0,"repositories":[]}"#;
    let replay = Replay::new([ok(PROBE_USER), ok(none), ok(PROBE_ORGANIZATION), ok(none)]);
    let github = connector_with(&replay, "https://github.com", "github-app");
    let refused = github.probe(&user("ada")).await.unwrap_err();
    assert_eq!(
        refused.to_string(),
        "refused: a repository that the GitHub App's installation can read lacking"
    );
    let probe = github.probe(&org("acme")).await.unwrap();
    assert_eq!(probe.account.id, 1001);
    assert_eq!(probe.namespace.unwrap().id, 1001);
}
