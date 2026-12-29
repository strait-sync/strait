// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The engine's transport, as a connector sees it: a tower `Service` over `http` types
//! (ADR 0003, PROTO-22). The connector builds a request and names its budget bucket; the
//! engine checks the budget, presents the credential, sets the User-Agent, sends and
//! counts. The connector reports what each response says about its cost with [`report`]
//! (ENG-4).

use std::borrow::Cow;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use jiff::Timestamp;
use tower::ServiceExt;
use tower::util::BoxCloneSyncService;
use url::Url;

use crate::protocol::Outcome;

/// The service the engine hands a connector. Every request it sends carries a [`Bucket`].
pub type HttpService = BoxCloneSyncService<Request<Bytes>, Response<Bytes>, TransportError>;

/// The budget bucket a request draws on, from the connector's manifest. Set as a request
/// extension; the engine refuses a request without one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Bucket(pub &'static str);

/// The `5xx` statuses the conformance kit pins as the forge refusing this request's body
/// (KIT-C5), set as a request extension. The engine hands such an answer to the connector,
/// which reclassifies it as `validation`; it assigns `unavailable` to every other `5xx`
/// (PROTO-25).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedBody(pub Cow<'static, [StatusCode]>);

/// Set by the engine's client adapter on the request of a connector over the wire: the
/// transport hands over every `5xx` as the answer it is, once it has counted the failure,
/// where it would answer [`TransportError::Unavailable`] to a connector in process. The SDK's
/// harness does that at the other end (PROTO-25).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerErrors;

/// Why the engine's transport answered no response.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransportError {
    #[error("the request names no budget bucket")]
    NoBucket,
    #[error("the request can't be sent: {0}")]
    Invalid(String),
    /// A timeout or a network error: the engine assigns `unavailable` (PROTO-25).
    #[error("no response from the forge")]
    Unavailable,
    /// The engine didn't send the request: its budget or its origin's backoff would have
    /// held it for `retry_after` seconds, past the time its work has (ENG-23).
    #[error("not sent: its budget holds it for {retry_after} s")]
    Held { retry_after: u64 },
}

impl From<TransportError> for Outcome {
    fn from(error: TransportError) -> Self {
        match error {
            TransportError::Unavailable => Outcome::Unavailable,
            TransportError::Held { retry_after } => Outcome::RateLimited {
                retry_after: Some(retry_after),
            },
            other => Outcome::ProtocolError {
                detail: other.to_string(),
            },
        }
    }
}

/// Sends one request through the engine's transport.
pub async fn send(
    service: &HttpService,
    request: Request<Bytes>,
) -> Result<Response<Bytes>, TransportError> {
    service.clone().oneshot(request).await
}

/// What a response says about its cost, as the connector reads it: that knowledge is the
/// forge's, in its headers or its body (PROTO-22, ENG-4). Each figure is for the bucket the
/// request named. The engine trusts each response's own figures, never differences between
/// them, and its own count of requests stays a floor a report can't lower.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cost {
    /// What the request cost in the bucket's units, when the response says: GitHub's GraphQL
    /// points. A request costs at least one.
    pub spent: Option<u64>,
    /// The bucket's limit in its current window.
    pub limit: Option<u64>,
    /// What is left of it after this request.
    pub remaining: Option<u64>,
    /// When the current window resets.
    pub reset: Option<Timestamp>,
    /// The forge refused the request under a secondary limit, such as GitHub's `403` with
    /// its particular message: the request is `rate_limited`.
    pub secondary_limit: bool,
}

impl Cost {
    /// Whether the report says anything.
    pub fn is_empty(&self) -> bool {
        *self == Cost::default()
    }
}

/// How long the engine's transport held a request back before sending it: for a backoff,
/// a budget, or a serial bucket's request in flight. A connector that times a forge's
/// answer puts one in the request's extensions, and takes this off what it measured, so
/// that a wait of the engine's is never taken for the forge's time (GH-11). A transport
/// that sends at once, such as a test's, leaves it at zero.
#[derive(Debug, Clone, Default)]
pub struct Held(Arc<Mutex<Duration>>);

impl Held {
    /// A note of no wait yet.
    pub fn new() -> Self {
        Held::default()
    }

    /// Records how long the request was held back. The engine's transport calls it.
    pub fn record(&self, held: Duration) {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = held;
    }

    /// How long the request was held back.
    pub fn get(&self) -> Duration {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Where a response comes from, when the engine's transport followed a redirect to it: set in
/// the response's extensions, since what a redirect leads to can be an answer in itself, as an
/// issue's transferred to another repository is (GH-22).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redirected(pub Url);

/// Where a connector reports a response's [`Cost`]: the engine sets one in the extensions of
/// every response its transport answers.
#[derive(Clone)]
pub struct Meter(Arc<dyn Fn(Cost) + Send + Sync>);

impl Meter {
    /// A meter that hands each report to `record`. The engine makes them.
    pub fn new(record: impl Fn(Cost) + Send + Sync + 'static) -> Self {
        Meter(Arc::new(record))
    }

    /// Hands a report to the engine.
    pub fn report(&self, cost: Cost) {
        (self.0)(cost)
    }
}

impl std::fmt::Debug for Meter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Meter")
    }
}

/// Reports what `response` says about its cost, to the meter the engine set on it. A
/// response that carries none, such as one a test builds, takes the report nowhere.
pub fn report<B>(response: &Response<B>, cost: Cost) {
    if cost.is_empty() {
        return;
    }
    if let Some(meter) = response.extensions().get::<Meter>() {
        meter.report(cost);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn a_report_reaches_the_meter_on_the_response_and_an_empty_one_nothing() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorder = seen.clone();
        let mut response = Response::new(Bytes::new());
        response
            .extensions_mut()
            .insert(Meter::new(move |cost| recorder.lock().unwrap().push(cost)));
        let cost = Cost {
            remaining: Some(4_999),
            ..Cost::default()
        };
        report(&response, cost.clone());
        report(&response, Cost::default());
        assert_eq!(*seen.lock().unwrap(), [cost]);

        // No meter: nowhere to go, and no panic.
        report(&Response::new(Bytes::new()), Cost::default());
    }
}
