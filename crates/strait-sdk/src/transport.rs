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
use http::{Extensions, Request, Response, StatusCode};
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

/// A cheap read on the instance a write goes to: a `GET` with no body, by one of the
/// connector's routes, that names its bucket and that any credential of the instance may
/// make. A connector sets it as an extension of each request that writes, and of no other:
/// after a `500`, [`send`] makes it before anything backs off, which tells an object the
/// forge can't take from a forge that is down (PROTO-25).
#[derive(Debug, Clone)]
pub struct Check(pub Request<Bytes>);

/// Set by the engine's client adapter on the request of a connector over the wire: the
/// transport hands over every `5xx` as the answer it is, once it has counted the failure,
/// where it would answer [`TransportError::Unavailable`] to a connector in process. The SDK's
/// harness does that at the other end. A `500` to a request that carries a [`Check`] is the
/// exception: it is handed over to be checked, or is [`TransportError::Unavailable`]
/// (PROTO-25).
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
    /// The forge answered a `500`, and the request's [`Check`] right after: its object is
    /// probably what the forge can't take, and the instance is up (PROTO-25).
    #[error("the forge failed on the request, and answers others")]
    FailedAlone,
    /// The engine didn't send the request: its budget or its origin's backoff would have
    /// held it for `retry_after` seconds, past the time its work has (ENG-23).
    #[error("not sent: its budget holds it for {retry_after} s")]
    Held { retry_after: u64 },
}

impl From<TransportError> for Outcome {
    fn from(error: TransportError) -> Self {
        match error {
            TransportError::Unavailable => Outcome::Unavailable,
            TransportError::FailedAlone => Outcome::FailedAlone,
            TransportError::Held { retry_after } => Outcome::RateLimited {
                retry_after: Some(retry_after),
            },
            other => Outcome::ProtocolError {
                detail: other.to_string(),
            },
        }
    }
}

/// Whether the engine's transport hands the answer `status` over, where any other `5xx` is
/// [`TransportError::Unavailable`]: one the request pins as refusing its body, a `500` its
/// [`Check`] is to tell the cause of, or any for a connector over the wire (PROTO-25).
pub fn hands_over(request: &Extensions, status: StatusCode) -> bool {
    !status.is_server_error()
        || pins(request, status)
        || request.get::<ServerErrors>().is_some()
        || is_checked(request, status)
}

/// Whether `status` is a `500` to be told the cause of by the request's [`Check`].
pub fn is_checked(request: &Extensions, status: StatusCode) -> bool {
    status == StatusCode::INTERNAL_SERVER_ERROR
        && request.get::<Check>().is_some()
        && !pins(request, status)
}

/// Whether the request pins `status` as the forge refusing its body.
fn pins(request: &Extensions, status: StatusCode) -> bool {
    let pinned = request.get::<RefusedBody>();
    pinned.is_some_and(|pinned| pinned.0.contains(&status))
}

/// Sends one request through the engine's transport. After a `500` to one that carries a
/// [`Check`], it makes that read: answered, the request is
/// [`TransportError::FailedAlone`], and [`TransportError::Unavailable`] otherwise.
pub async fn send(
    service: &HttpService,
    request: Request<Bytes>,
) -> Result<Response<Bytes>, TransportError> {
    let asked = request.extensions().clone();
    let response = service.clone().oneshot(request).await?;
    let Some(Check(read)) = asked.get::<Check>().cloned() else {
        return Ok(response);
    };
    if !is_checked(&asked, response.status()) {
        return Ok(response);
    }
    match service.clone().oneshot(read).await {
        // A forge that asks to wait says nothing of whether it works.
        Ok(answer)
            if !answer.status().is_server_error()
                && answer.status() != StatusCode::TOO_MANY_REQUESTS =>
        {
            Err(TransportError::FailedAlone)
        }
        // A read that is held back too: the write went out, and may have landed.
        Ok(_) | Err(_) => Err(TransportError::Unavailable),
    }
}

/// What a write comes to that failed alone, was sent once more, and got `again`. A connector
/// sends one so only where its forge fails on it in passing and can't make the object twice.
/// The first may have made it, so that no refusal of the second is the object's own; a forge
/// that is down or asks to wait is no reason to set the object aside.
pub fn sent_twice(again: Outcome) -> Outcome {
    match again {
        Outcome::Unavailable | Outcome::RateLimited { .. } => again,
        _ => Outcome::FailedAlone,
    }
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

    use tower::service_fn;

    use super::*;

    type Answered = Result<u16, TransportError>;

    fn write() -> Request<Bytes> {
        Request::post("https://forge.example/issues")
            .body(Bytes::from_static(b"{}"))
            .unwrap()
    }

    fn check() -> Check {
        let read = Request::get("https://forge.example/user");
        Check(read.body(Bytes::new()).unwrap())
    }

    /// What `request` comes to from a forge that answers `answers` in turn, and what it was
    /// asked.
    async fn sent(
        request: Request<Bytes>,
        answers: impl IntoIterator<Item = Answered>,
    ) -> (Answered, Vec<String>) {
        let answers: Vec<Answered> = answers.into_iter().collect();
        let left = Arc::new(Mutex::new(answers.into_iter()));
        let asked: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = asked.clone();
        let forge = BoxCloneSyncService::new(service_fn(move |request: Request<Bytes>| {
            let line = format!("{} {}", request.method(), request.uri().path());
            seen.lock().unwrap().push(line);
            let answer = left.lock().unwrap().next().expect("one request too many");
            async move {
                let mut response = Response::new(Bytes::new());
                *response.status_mut() = StatusCode::from_u16(answer?).unwrap();
                Ok(response)
            }
        }));
        let answered = send(&forge, request).await;
        let asked = asked.lock().unwrap().clone();
        (answered.map(|response| response.status().as_u16()), asked)
    }

    /// PROTO-25: a `500` on a write is told by the read right after it.
    #[tokio::test]
    async fn a_500_on_a_write_is_checked_by_one_read() {
        let both = ["POST /issues", "GET /user"];
        for (read, expected) in [
            (Ok(200), TransportError::FailedAlone),
            // An answer all the same: the instance is up.
            (Ok(404), TransportError::FailedAlone),
            (Ok(500), TransportError::Unavailable),
            (Ok(503), TransportError::Unavailable),
            (Ok(429), TransportError::Unavailable),
            (
                Err(TransportError::Unavailable),
                TransportError::Unavailable,
            ),
            (
                // The write was sent, and what became of it isn't known: it isn't said held.
                Err(TransportError::Held { retry_after: 9 }),
                TransportError::Unavailable,
            ),
        ] {
            let mut request = write();
            request.extensions_mut().insert(check());
            let (answered, asked) = sent(request, [Ok(500), read.clone()]).await;
            assert_eq!(answered, Err(expected), "{read:?}");
            assert_eq!(asked, both, "{read:?}");
        }
    }

    #[tokio::test]
    async fn nothing_but_a_500_to_a_checked_write_makes_the_read() {
        for answer in [
            Ok(201),
            Ok(422),
            Err(TransportError::Unavailable),
            Err(TransportError::Held { retry_after: 9 }),
        ] {
            let mut request = write();
            request.extensions_mut().insert(check());
            let (answered, asked) = sent(request, [answer.clone()]).await;
            assert_eq!((answered, asked.len()), (answer, 1));
        }
        // One the kit pins is the connector's to read.
        let mut pinned = write();
        let status = StatusCode::INTERNAL_SERVER_ERROR;
        pinned.extensions_mut().insert(check());
        pinned
            .extensions_mut()
            .insert(RefusedBody(vec![status].into()));
        assert_eq!(sent(pinned, [Ok(500)]).await.0, Ok(500));
    }

    /// PROTO-25: every other `5xx` is the engine's to call `unavailable`.
    #[test]
    fn only_a_pinned_or_a_checked_5xx_is_handed_over() {
        let mut plain = write();
        let handed = |request: &Request<Bytes>| {
            [200, 404, 500, 502, 503]
                .map(|status| StatusCode::from_u16(status).unwrap())
                .map(|status| hands_over(request.extensions(), status))
        };
        assert_eq!(handed(&plain), [true, true, false, false, false]);
        plain.extensions_mut().insert(check());
        assert_eq!(handed(&plain), [true, true, true, false, false]);
        let refused = RefusedBody(vec![StatusCode::BAD_GATEWAY].into());
        plain.extensions_mut().insert(refused);
        assert_eq!(handed(&plain), [true, true, true, true, false]);
        plain.extensions_mut().insert(ServerErrors);
        assert_eq!(handed(&plain), [true; 5]);
    }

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
