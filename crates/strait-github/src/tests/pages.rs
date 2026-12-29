// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The sweep's page size (GH-11): it halves after a timeout and grows back while calls
//! stay well under the aim, and the cursor carries it to the next sweep (part of GH-A4).
//! The clock is paused: a scripted answer takes as long as it says, at once.

use super::*;

/// The `first` and `after` each sweep page asked for, in order, collection listings left
/// out.
fn pages(replay: &Replay) -> Vec<(u64, serde_json::Value)> {
    replay
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|(request, _)| serde_json::from_slice::<serde_json::Value>(request.body()).unwrap())
        .filter(|body| body["query"].as_str().unwrap().starts_with("query Sweep"))
        .map(|body| {
            (
                body["variables"]["first"].as_u64().unwrap(),
                body["variables"]["after"].clone(),
            )
        })
        .collect()
}

fn sizes(replay: &Replay) -> Vec<u64> {
    pages(replay).into_iter().map(|(first, _)| first).collect()
}

/// A page of the recorded sweep that answers `next` as its next page, after `millis`.
fn page(next: Option<&str>, millis: u64) -> Response<Bytes> {
    let mut page: serde_json::Value = serde_json::from_str(PAGE_2).unwrap();
    page["data"]["namespace"]["repositories"]["pageInfo"] = serde_json::json!({
        "hasNextPage": next.is_some(),
        "endCursor": next,
    });
    delayed(ok(&page.to_string()), millis)
}

/// GitHub cutting a query off after its 10 seconds.
fn timed_out() -> Response<Bytes> {
    delayed(status(StatusCode::BAD_GATEWAY), 10_000)
}

fn delayed(mut response: Response<Bytes>, millis: u64) -> Response<Bytes> {
    response
        .headers_mut()
        .insert("x-replay-delay-ms", millis.to_string().parse().unwrap());
    response
}

#[tokio::test(start_paused = true)]
async fn a_timed_out_page_is_asked_again_at_half_and_the_page_grows_back() {
    let replay = Replay::new([
        // The first page times out at 25, and answers at 12.
        timed_out(),
        page(Some("c1"), 100),
        page(Some("c2"), 100),
        page(Some("c3"), 100),
        page(None, 100),
        collections(),
    ]);
    let github = connector_here(&replay, "https://github.com");
    github
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap();
    // Each call answered well under the aim: the page doubles back to 25.
    assert_eq!(sizes(&replay), [25, 12, 24, 25, 25]);
    // The retry asks for the same page: nothing is skipped.
    let afters: Vec<_> = pages(&replay).into_iter().map(|(_, after)| after).collect();
    assert_eq!(
        afters[..3],
        [
            serde_json::Value::Null,
            serde_json::Value::Null,
            "c1".into()
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn the_page_halves_until_a_call_answers_and_stays_while_calls_are_slow() {
    let replay = Replay::new([
        timed_out(),
        timed_out(),
        // Answered at 6 in 3 seconds: past half the aim, the page stays.
        page(Some("c1"), 3_000),
        page(None, 2_499),
        collections(),
    ]);
    let github = connector_here(&replay, "https://github.com");
    github
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap();
    assert_eq!(sizes(&replay), [25, 12, 6, 6]);
}

#[tokio::test(start_paused = true)]
async fn the_next_sweep_starts_at_the_page_the_cursor_kept() {
    let replay = Replay::new([
        timed_out(),
        page(None, 3_000),
        collections(),
        page(None, 3_000),
        collections(),
    ]);
    let github = connector_here(&replay, "https://github.com");
    let first = github
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap();
    github
        .detect(&org("acme"), Some(&first.cursor), &Known::default())
        .await
        .unwrap();
    assert_eq!(sizes(&replay), [25, 12, 12]);
}

#[tokio::test(start_paused = true)]
async fn a_5xx_that_comes_at_once_is_the_forge_failing_never_the_page() {
    let replay = Replay::new([status(StatusCode::BAD_GATEWAY)]);
    let github = connector_here(&replay, "https://github.com");
    let outcome = github
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap_err();
    assert_eq!(outcome, Outcome::Unavailable);
    assert_eq!(
        sizes(&replay),
        [25],
        "nobody but the engine retries a failure"
    );
}

#[tokio::test(start_paused = true)]
async fn a_page_of_one_that_times_out_is_the_sweeps_outcome() {
    let replay = Replay::new([
        timed_out(),
        timed_out(),
        timed_out(),
        timed_out(),
        timed_out(),
    ]);
    let github = connector_here(&replay, "https://github.com");
    let outcome = github
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap_err();
    assert_eq!(outcome, Outcome::Unavailable);
    assert_eq!(sizes(&replay), [25, 12, 6, 3, 1]);
}

#[test]
fn the_page_grows_only_while_calls_stay_well_under_the_aim() {
    use std::time::Duration;

    use crate::page::PageSize;

    let mut size = PageSize::full(25);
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
    // A page a cursor kept is within 1 to 25.
    assert_eq!(PageSize::resumed(0, 25).get(), 1);
    assert_eq!(PageSize::resumed(100, 25).get(), 25);
}

/// An answer the engine's pacing held back first, as long as `millis`.
fn held(mut response: Response<Bytes>, millis: u64) -> Response<Bytes> {
    response
        .headers_mut()
        .insert("x-replay-held-ms", millis.to_string().parse().unwrap());
    response
}

#[tokio::test(start_paused = true)]
async fn a_wait_of_the_engines_pacing_is_never_taken_for_the_forges_time() {
    // The retry waits out the origin's backoff, 30 seconds, then GitHub fails at once: the
    // forge failing, never the page.
    let replay = Replay::new([timed_out(), held(status(StatusCode::BAD_GATEWAY), 30_000)]);
    let github = connector_here(&replay, "https://github.com");
    let outcome = github
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap_err();
    assert_eq!(outcome, Outcome::Unavailable);
    assert_eq!(sizes(&replay), [25, 12]);

    // A fast answer after a long wait grows the page back all the same.
    let replay = Replay::new([timed_out(), held(page(None, 100), 30_000), collections()]);
    let github = connector_here(&replay, "https://github.com");
    let first = github
        .detect(&org("acme"), None, &Known::default())
        .await
        .unwrap();
    let replay_next = Replay::new([page(None, 100), collections()]);
    connector_here(&replay_next, "https://github.com")
        .detect(&org("acme"), Some(&first.cursor), &Known::default())
        .await
        .unwrap();
    assert_eq!(sizes(&replay), [25, 12]);
    assert_eq!(sizes(&replay_next), [24]);
}
