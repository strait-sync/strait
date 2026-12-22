// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a GitLab response says about its cost (GL-5): the `RateLimit-*` headers of the
//! throttle its request counted against. GitLab names that throttle, and counts an upload
//! and a request to a few of its own endpoints apart, so only the figures of the bucket's
//! own throttle are reported. The connector reports; the engine budgets (ENG-4).

use http::HeaderMap;
use jiff::Timestamp;
use strait_sdk::transport::{Bucket, Cost};

use crate::API;

/// GitLab's name for the throttle an authenticated API request counts against.
const API_THROTTLE: &str = "throttle_authenticated_api";

/// The cost a response to a request on `bucket` reports: the throttle's limit, what is
/// left of it, and when it resets, all three or nothing.
pub(crate) fn of(bucket: Bucket, headers: &HeaderMap) -> Cost {
    let text = |name: &str| headers.get(name)?.to_str().ok().map(str::trim);
    // An instance that doesn't name the throttle sends the one for all of its API.
    if bucket != API || text("ratelimit-name").is_some_and(|name| name != API_THROTTLE) {
        return Cost::default();
    }
    let number = |name: &str| text(name)?.parse::<u64>().ok();
    let reset = number("ratelimit-reset")
        .and_then(|seconds| i64::try_from(seconds).ok())
        .and_then(|seconds| Timestamp::from_second(seconds).ok());
    match (
        number("ratelimit-limit"),
        number("ratelimit-remaining"),
        reset,
    ) {
        (Some(limit), Some(remaining), Some(reset)) => Cost {
            limit: Some(limit),
            remaining: Some(remaining),
            reset: Some(reset),
            ..Cost::default()
        },
        _ => Cost::default(),
    }
}
