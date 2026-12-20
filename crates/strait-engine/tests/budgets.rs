// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Budgets and transient backoff against the example connector, on the fake clock alone
//! (ticket #12): a budget shared by two credentials of one account, a `429` and its
//! `Retry-After`, a day of `5xx`, and Git on its own bucket.

#[allow(dead_code)]
mod support;

use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use std::sync::Arc;

use strait_engine::budget::Reserve;
use strait_engine::clock::Clock;
use strait_engine::config::{BucketKeys, Config, WindowKeys};
use strait_engine::pacing::Pacing;
use strait_fake_forge::{Answer, Recorded};
use support::{SOURCE_TOKEN, World};

/// The API requests a forge received, in order.
fn api(requests: Vec<Recorded>) -> Vec<Recorded> {
    requests
        .into_iter()
        .filter(|request| request.path.starts_with("/api/"))
        .collect()
}

/// The most of `times` in any `period`-long stretch, half-open on the left.
fn busiest(times: &[Timestamp], period: SignedDuration) -> usize {
    times
        .iter()
        .map(|end| {
            times
                .iter()
                .filter(|t| **t > *end - period && **t <= *end)
                .count()
        })
        .max()
        .unwrap_or(0)
}

/// The state's rows of a table, as text, in order; a `NULL` as an empty string.
fn rows(world: &World, query: &str) -> Vec<Vec<String>> {
    let state = rusqlite::Connection::open(world.dir.join("data/state.sqlite")).unwrap();
    let mut statement = state.prepare(query).unwrap();
    let columns = statement.column_count();
    statement
        .query_map([], |row| {
            (0..columns)
                .map(|column| {
                    let value = row.get::<_, rusqlite::types::Value>(column)?;
                    Ok(match value {
                        rusqlite::types::Value::Null => String::new(),
                        rusqlite::types::Value::Integer(value) => value.to_string(),
                        rusqlite::types::Value::Real(value) => value.to_string(),
                        rusqlite::types::Value::Text(value) => value,
                        rusqlite::types::Value::Blob(value) => format!("{value:?}"),
                    })
                })
                .collect::<Result<Vec<_>, rusqlite::Error>>()
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// When each origin's current run of failures started, as the state records it.
fn failure_starts(world: &World) -> BTreeMap<String, String> {
    rows(world, "SELECT origin, since FROM origin_failures")
        .into_iter()
        .map(|row| (row[0].clone(), row[1].clone()))
        .collect()
}

/// ENG-A1: with a bucket of 100 requests a window and two credentials on one account, the
/// engine spends at most 80 in any window across both.
#[tokio::test(flavor = "multi_thread")]
async fn two_credentials_of_one_account_spend_at_most_80_of_100_in_any_window() {
    let mut world = World::new().await;
    // The source forge replicates into another of its own organizations, with a second
    // token of the same account: one budget for both credentials.
    let forge = world.source.clone();
    forge.organization("copies");
    forge.token("ada", "fake-SENTINEL-second-token");
    std::fs::write(
        world.dir.join("second-token"),
        "fake-SENTINEL-second-token\n",
    )
    .unwrap();
    for n in 0..45 {
        forge.repository("acme", &format!("repository-{n}"));
    }
    world.config = Config::parse(&format!(
        r#"
        [instances.alpha]
        kind = "fake-forge"
        url = "{url}"
        budgets.api = {{ windows = [{{ limit = 100, period = "1h" }}] }}

        [credentials.ada]
        instance = "alpha"
        kind = "token"
        token_file = "{source_token}"

        [credentials.ada-again]
        instance = "alpha"
        kind = "token"
        token_file = "{second_token}"

        [syncs.main]
        source = {{ credential = "ada", org = "acme" }}

        [syncs.main.destinations.copies]
        credential = "ada-again"
        org = "copies"
        "#,
        url = forge.url(),
        source_token = world.dir.join("source-token").display(),
        second_token = world.dir.join("second-token").display(),
    ))
    .unwrap();

    let start = world.now();
    let report = world.run_once().await;
    assert_eq!((report.provisioned, report.failures), (46, 0), "{report:?}");

    let requests = api(forge.requests());
    // Both credentials drew on the one budget...
    for token in [SOURCE_TOKEN, "fake-SENTINEL-second-token"] {
        assert!(
            requests
                .iter()
                .any(|request| request.token.as_deref() == Some(token))
        );
    }
    // ...more than 80 requests in all, never more than 80 in an hour.
    assert!(requests.len() > 80, "{}", requests.len());
    let times: Vec<_> = requests.iter().map(|request| request.at).collect();
    assert_eq!(busiest(&times, SignedDuration::from_hours(1)), 80);
    assert!(world.now() >= start + SignedDuration::from_hours(1));
}

/// ENG-A1, ENG-5: on a `429` with `Retry-After`, the engine sends nothing to that bucket
/// until the time passes, and never retries the request blindly.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_429_nothing_goes_to_the_bucket_until_retry_after_passes() {
    let world = World::new().await;
    world.run_once().await;
    let seen = api(world.source.requests()).len();

    world
        .source
        .answer_api([Answer::RateLimited { retry_after: 120 }]);
    let report = world.run_once().await;
    assert_eq!(report.failures, 1);
    let requests = api(world.source.requests());
    assert_eq!(requests.len(), seen + 1, "the 429 isn't retried");
    let limited = requests[seen].at;
    let origin = world.source.url().origin().ascii_serialization();
    assert_eq!(
        failure_starts(&world),
        BTreeMap::from([(origin, limited.to_string())])
    );

    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    let requests = api(world.source.requests());
    assert!(requests.len() > seen + 1);
    assert!(
        requests[seen + 1..]
            .iter()
            .all(|request| request.at >= limited + SignedDuration::from_secs(120))
    );
    assert!(failure_starts(&world).is_empty(), "a success ends the run");
}

/// ENG-A4 (part): an origin answering `5xx` backs off from 30 seconds, doubling to 30
/// minutes, and a day of `5xx` leaves every authority state as it was. The start of the
/// run of failures is kept in the state throughout.
#[tokio::test(flavor = "multi_thread")]
async fn a_day_of_5xx_backs_off_and_changes_no_authority_state() {
    let world = World::new().await;
    let report = world.run_once().await;
    assert_eq!(report.provisioned, 1);
    let authority = rows(&world, "SELECT * FROM authority ORDER BY 1, 2, 3, 4");
    assert_eq!(authority.len(), 1);
    assert_eq!(authority[0][4], "replicating");

    world.destination.set_down(true);
    let seen = world.destination.requests().len();
    let outage = world.now();
    let origin = world.destination.url().origin().ascii_serialization();
    let mut first_failure = None;
    while world.now() < outage + SignedDuration::from_hours(24) {
        // One cycle later, as a daemon would run again.
        world.clock.advance(SignedDuration::from_mins(5));
        let report = world.run_once().await;
        assert_eq!(report.failures, 1);
        let first = *first_failure.get_or_insert(world.destination.requests()[seen].at);
        assert_eq!(
            failure_starts(&world),
            BTreeMap::from([(origin.clone(), first.to_string())]),
            "the run's start is kept"
        );
    }

    // One request a run, each after the backoff of the one before: 30 seconds, doubling,
    // capped at 30 minutes, behind the 5-minute cycle.
    let times: Vec<_> = world.destination.requests()[seen..]
        .iter()
        .map(|request| request.at)
        .collect();
    let gaps: Vec<_> = times
        .windows(2)
        .map(|pair| pair[1].duration_since(pair[0]).as_secs())
        .collect();
    assert_eq!(gaps[..8], [300, 300, 300, 300, 480, 960, 1_800, 1_800]);
    assert!(gaps[6..].iter().all(|gap| *gap == 1_800), "{gaps:?}");

    assert_eq!(
        rows(&world, "SELECT * FROM authority ORDER BY 1, 2, 3, 4"),
        authority,
        "a long outage changes no authority state"
    );

    // Back up: the next run succeeds and the run of failures ends.
    world.destination.set_down(false);
    world.clock.advance(SignedDuration::from_mins(30));
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert!(failure_starts(&world).is_empty());
}

/// GIT-A3 (part): no Git request draws on the API's bucket. The engine counts each Git
/// command on `git`, and exactly the API requests on `api`.
#[tokio::test(flavor = "multi_thread")]
async fn git_draws_on_its_own_bucket_and_never_on_the_apis() {
    let world = World::new().await;
    let report = world.run_once().await;
    assert_eq!(report.refs_pushed, 4);
    for (instance, forge) in [("alpha", &world.source), ("beta", &world.destination)] {
        let requests = forge.requests();
        let git = requests
            .iter()
            .filter(|request| request.path.starts_with("/git/"))
            .count() as u64;
        assert_eq!(
            world.pacing.requests_sent(instance, "api"),
            api(requests).len() as u64,
            "{instance}"
        );
        let commands = world.pacing.requests_sent(instance, "git");
        assert!(
            commands >= 1 && commands <= git,
            "{instance}: {commands} of {git}"
        );
    }
    assert_eq!(world.clock.now(), support::T0, "nothing waited");
}

/// ST-18: consecutive `strait run --once`, each a process of its own as from cron, share
/// one window through the state instead of each starting it full.
#[tokio::test(flavor = "multi_thread")]
async fn consecutive_runs_from_cron_share_one_window() {
    let mut world = World::new().await;
    let alpha = world.config.instances.get_mut("alpha").unwrap();
    alpha.reserve = Reserve::new(0.0).unwrap();
    alpha.budgets.insert(
        "api".into(),
        BucketKeys {
            windows: Some(vec![WindowKeys {
                limit: 10,
                period: SignedDuration::from_hours(1),
            }]),
            serial: None,
        },
    );

    for _ in 0..3 {
        // A process of its own: nothing carried in memory.
        world.pacing = Pacing::with_jitter(Arc::new(world.clock.clone()), Arc::new(|c| c));
        let report = world.run_once().await;
        assert_eq!(report.failures, 0, "{report:?}");
    }
    let times: Vec<_> = api(world.source.requests())
        .iter()
        .map(|request| request.at)
        .collect();
    assert!(times.len() > 10, "{}", times.len());
    assert_eq!(busiest(&times, SignedDuration::from_hours(1)), 10);
    assert!(world.now() >= support::T0 + SignedDuration::from_hours(1));
}
