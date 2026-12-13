// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a GitHub response says about its cost (GH-6): the REST rate-limit headers, the
//! GraphQL cost and remaining in the body, and a secondary-limit hit, which GitHub answers
//! as a `403` (or a `429`) with a particular message. The connector reports; the engine
//! budgets (ENG-4).

use bytes::Bytes;
use http::{HeaderMap, Response, StatusCode};
use jiff::Timestamp;
use serde::Deserialize;
use strait_sdk::transport::{Bucket, Cost};

use crate::client::{GRAPHQL, REST, SEARCH};

/// What GitHub's secondary-limit answers say, in their `message`.
const SECONDARY_LIMIT: &str = "secondary rate limit";

/// The cost a response to a request on `bucket` reports.
pub(crate) fn of(bucket: Bucket, response: &Response<Bytes>) -> Cost {
    let mut cost = headers(bucket, response.headers());
    if bucket == GRAPHQL
        && response.status().is_success()
        && let Some(body) = graphql(response.body())
    {
        cost.spent = Some(body.cost);
        cost.limit = Some(body.limit);
        cost.remaining = Some(body.remaining);
        cost.reset = Some(body.reset_at);
    }
    cost.secondary_limit = is_secondary_limit(response.status(), response.body());
    cost
}

/// Whether a response is a secondary-limit hit: a `403` or a `429` whose message says so.
pub(crate) fn is_secondary_limit(status: StatusCode, body: &[u8]) -> bool {
    if status != StatusCode::FORBIDDEN && status != StatusCode::TOO_MANY_REQUESTS {
        return false;
    }
    #[derive(Deserialize)]
    struct Message {
        message: String,
    }
    serde_json::from_slice::<Message>(body)
        .is_ok_and(|body| body.message.to_ascii_lowercase().contains(SECONDARY_LIMIT))
}

/// GitHub's name for the resource a bucket stands for, in `x-ratelimit-resource`.
fn resource(bucket: Bucket) -> Option<&'static str> {
    match bucket {
        REST => Some("core"),
        GRAPHQL => Some("graphql"),
        SEARCH => Some("search"),
        _ => None,
    }
}

/// The REST rate-limit headers, when they are for the request's own bucket.
fn headers(bucket: Bucket, headers: &HeaderMap) -> Cost {
    let number =
        |name: &str| -> Option<u64> { headers.get(name)?.to_str().ok()?.trim().parse().ok() };
    let named = headers
        .get("x-ratelimit-resource")
        .and_then(|value| value.to_str().ok());
    if named.is_some_and(|named| Some(named) != resource(bucket)) {
        return Cost::default();
    }
    let reset = number("x-ratelimit-reset")
        .and_then(|seconds| i64::try_from(seconds).ok())
        .and_then(|seconds| Timestamp::from_second(seconds).ok());
    match (
        number("x-ratelimit-limit"),
        number("x-ratelimit-remaining"),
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

/// The `rateLimit` a GraphQL query asked for, if its answer holds one.
fn graphql(body: &[u8]) -> Option<RateLimit> {
    #[derive(Deserialize)]
    struct Envelope {
        data: Option<Data>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Data {
        rate_limit: Option<RateLimit>,
    }
    serde_json::from_slice::<Envelope>(body)
        .ok()?
        .data?
        .rate_limit
}

/// GraphQL's `rateLimit`: the query's cost in points, and the bucket's figures after it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RateLimit {
    cost: u64,
    limit: u64,
    remaining: u64,
    reset_at: Timestamp,
}
