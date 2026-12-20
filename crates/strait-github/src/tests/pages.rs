// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The sweep's page size (GH-11): it halves after a timeout and grows back while calls
//! stay well under the aim (part of GH-A4).

use super::*;

/// The `first` each sweep page asked for, in order, collection listings left out.
fn page_sizes(replay: &Replay) -> Vec<u64> {
    replay
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|(request, _)| serde_json::from_slice::<serde_json::Value>(request.body()).unwrap())
        .filter(|body| body["query"].as_str().unwrap().starts_with("query Sweep"))
        .map(|body| body["variables"]["first"].as_u64().unwrap())
        .collect()
}

/// A page of the recorded sweep that answers `next` as its next page.
fn page(next: Option<&str>) -> Response<Bytes> {
    let mut page: serde_json::Value = serde_json::from_str(PAGE_2).unwrap();
    page["data"]["namespace"]["repositories"]["pageInfo"] = serde_json::json!({
        "hasNextPage": next.is_some(),
        "endCursor": next,
    });
    ok(&page.to_string())
}

#[tokio::test]
async fn a_timed_out_page_is_asked_again_at_half_and_the_page_grows_back() {
    let replay = Replay::new([
        // The first page times out at 25, and answers at 12.
        status(StatusCode::BAD_GATEWAY),
        page(Some("c1")),
        page(Some("c2")),
        page(Some("c3")),
        page(None),
        collections(),
    ]);
    let github = connector(&replay, "https://github.com");
    github
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap();
    // Each call answered at once, well under the aim: the page doubles back to 25.
    assert_eq!(page_sizes(&replay), [25, 12, 24, 25, 25]);
    let afters: Vec<_> = replay
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|(request, _)| serde_json::from_slice::<serde_json::Value>(request.body()).unwrap())
        .filter(|body| body["query"].as_str().unwrap().starts_with("query Sweep"))
        .map(|body| body["variables"]["after"].clone())
        .collect();
    // The retry asks for the same page: nothing is skipped.
    assert_eq!(afters[0], serde_json::Value::Null);
    assert_eq!(afters[1], serde_json::Value::Null);
    assert_eq!(afters[2], "c1");
}

#[tokio::test]
async fn a_retry_that_times_out_too_is_the_sweeps_outcome_and_the_next_sweep_starts_smaller() {
    let replay = Replay::new([
        page(Some("c1")),
        status(StatusCode::BAD_GATEWAY),
        status(StatusCode::GATEWAY_TIMEOUT),
        // The next sweep.
        page(None),
        collections(),
    ]);
    let github = connector(&replay, "https://github.com");
    let outcome = github
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap_err();
    assert_eq!(outcome, Outcome::Unavailable);
    github
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap();
    // The second page timed out at 25 and at 12: the second sweep starts where the first
    // one left off.
    assert_eq!(page_sizes(&replay), [25, 25, 12, 6]);
}

#[tokio::test]
async fn another_namespaces_page_keeps_its_own_size() {
    let replay = Replay::new([
        status(StatusCode::BAD_GATEWAY),
        status(StatusCode::BAD_GATEWAY),
        page(None),
        collections(),
    ]);
    let github = connector(&replay, "https://github.com");
    let _ = github.detect(&org("acme"), None, &Known::default()).await;
    github
        .detect(&org("other"), None, &Known::default())
        .await
        .unwrap();
    assert_eq!(page_sizes(&replay), [25, 12, 25]);
}

#[test]
fn the_page_grows_only_while_calls_stay_well_under_the_aim() {
    use std::time::Duration;

    use crate::sweep::PageSize;

    let mut size = PageSize::default();
    assert_eq!(size.get(), 25);
    size.timed_out();
    assert_eq!(size.get(), 12);
    // At half the aim or more, the page stays.
    size.answered(Duration::from_millis(2500));
    assert_eq!(size.get(), 12);
    size.answered(Duration::from_millis(2499));
    assert_eq!(size.get(), 24);
    size.answered(Duration::ZERO);
    assert_eq!(size.get(), 25, "never past the page it started at");
    // Never below one repository.
    for _ in 0..10 {
        size.timed_out();
    }
    assert_eq!(size.get(), 1);
}
