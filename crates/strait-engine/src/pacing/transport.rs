// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The engine's transport: the tower `Service` every connector's requests go through
//! (ADR 0003, PROTO-22).
//!
//! It refuses a request that names no bucket, waits for the origin's backoff and the
//! bucket's budget and counts the request before sending it (ENG-4, ENG-13), sets the
//! User-Agent (CLI-18), and presents the credential only to the instance's origins
//! (PROTO-23). It never retries and keeps no cache, so a `429` or a `304` reaches the
//! connector as sent: the engine waits instead, for the `Retry-After` of a `429` or of any
//! other answer (ENG-5), and for the backoff of an origin that answered a `5xx`, a `429` or
//! nothing. Every response carries a [`Meter`] for the connector's report of its cost.
//! Nothing it logs holds a token, a path or a query.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use base64::Engine as _;
use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Request, Response, StatusCode};
use jiff::{SignedDuration, Timestamp};
use strait_sdk::protocol::Presentation;
use strait_sdk::transport::{Bucket, Held, HttpService, Meter, RefusedBody, TransportError};
use tower::Service;
use tower::util::BoxCloneSyncService;
use url::Url;

use crate::USER_AGENT;
use crate::pacing::Paced;
use crate::pacing::backoff::Failure;
use crate::secret::Secret;

/// A credential bound to the origins it may be presented to.
#[derive(Debug, Clone)]
pub(crate) struct Credential {
    pub(crate) origins: Vec<url::Origin>,
    pub(crate) secret: Secret,
}

impl Credential {
    /// The `Authorization` value for `url` under `presentation`, or `None` when `url` isn't
    /// one of the credential's origins.
    pub(crate) fn authorization(
        &self,
        url: &Url,
        presentation: &Presentation,
    ) -> Option<HeaderValue> {
        if !self.origins.contains(&url.origin()) {
            return None;
        }
        let text = match presentation {
            Presentation::Bearer => format!("Bearer {}", self.secret.expose()),
            Presentation::Basic(username) => format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD
                    .encode(format!("{username}:{}", self.secret.expose()))
            ),
        };
        let mut value = HeaderValue::from_str(&text).ok()?;
        value.set_sensitive(true);
        Some(value)
    }
}

/// The transport for one instance and credential.
#[derive(Clone)]
pub(crate) struct Transport {
    client: reqwest::Client,
    credential: Arc<Credential>,
    presentation: Presentation,
    buckets: Arc<[String]>,
    paced: Paced,
}

impl Transport {
    pub(crate) fn new(
        client: reqwest::Client,
        credential: Credential,
        presentation: Presentation,
        buckets: &[String],
        paced: Paced,
    ) -> Self {
        Transport {
            client,
            credential: Arc::new(credential),
            presentation,
            buckets: buckets.into(),
            paced,
        }
    }

    /// The transport as the service a connector gets.
    pub(crate) fn service(self) -> HttpService {
        BoxCloneSyncService::new(self)
    }
}

/// The HTTP client every transport shares. It strips `Authorization` on a redirect to
/// another host.
pub(crate) fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .build()
        .expect("the HTTP client builds")
}

impl Service<Request<Bytes>> for Transport {
    type Response = Response<Bytes>;
    type Error = TransportError;
    type Future = Pin<Box<dyn Future<Output = Result<Response<Bytes>, TransportError>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), TransportError>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: Request<Bytes>) -> Self::Future {
        let this = self.clone();
        Box::pin(async move { this.send(request).await })
    }
}

impl Transport {
    async fn send(&self, request: Request<Bytes>) -> Result<Response<Bytes>, TransportError> {
        let bucket = *request
            .extensions()
            .get::<Bucket>()
            .ok_or(TransportError::NoBucket)?;
        if !self.buckets.iter().any(|name| name == bucket.0) {
            return Err(TransportError::Invalid(format!(
                "the bucket {:?} isn't in the connector's manifest",
                bucket.0
            )));
        }
        let held = request.extensions().get::<Held>().cloned();
        let refusals = request
            .extensions()
            .get::<RefusedBody>()
            .map_or(&[][..], |pinned| pinned.0);
        let (mut parts, body) = request.into_parts();
        let url = Url::parse(&parts.uri.to_string())
            .map_err(|_| TransportError::Invalid("the request's URI isn't absolute".into()))?;

        // A connector never chooses where a token goes.
        parts.headers.remove(http::header::AUTHORIZATION);
        parts.headers.remove(http::header::PROXY_AUTHORIZATION);
        if let Some(value) = self.credential.authorization(&url, &self.presentation) {
            parts.headers.insert(http::header::AUTHORIZATION, value);
        }
        parts.headers.insert(
            http::header::USER_AGENT,
            HeaderValue::from_static(USER_AGENT),
        );

        let method = parts.method.clone();
        let host = url.host_str().unwrap_or_default().to_string();
        let origin = url.origin().ascii_serialization();
        let request = reqwest::Request::try_from(Request::from_parts(parts, body))
            .map_err(|_| TransportError::Invalid("the request can't be built".into()))?;

        // Held until the response is read: a serial bucket has one request in flight. How
        // long the request waited for it is the connector's to know (GH-11).
        let waiting = tokio::time::Instant::now();
        let ticket = self.paced.ticket(&origin, bucket.0).await;
        if let Some(held) = held {
            held.record(waiting.elapsed());
        }
        let charge = ticket.charge();
        let response = match self.client.execute(request).await {
            Ok(response) => response,
            Err(_) => {
                tracing::debug!(%method, %host, bucket = bucket.0, "no response");
                self.paced.fail(&origin, Failure::Unavailable, None);
                return Err(TransportError::Unavailable);
            }
        };
        let status = response.status();
        tracing::trace!(%method, %host, bucket = bucket.0, status = status.as_u16(), "request sent");
        let now = self.paced.now();
        let retry_after = retry_after(response.headers(), now);
        if let Some(wait) = retry_after {
            charge.block_until(now.saturating_add(wait).expect("a wait stays in range"));
        }
        // The engine assigns `unavailable` to a 5xx before a connector sees it (ADR 0015),
        // but for one the connector pins as a refusal of this body: the forge is up.
        if status.is_server_error() && !refusals.contains(&status) {
            self.paced.fail(&origin, Failure::Unavailable, retry_after);
            return Err(TransportError::Unavailable);
        }
        if status == StatusCode::TOO_MANY_REQUESTS {
            self.paced.fail(&origin, Failure::RateLimited, retry_after);
        } else if !status.is_client_error() && !status.is_server_error() {
            self.paced.succeed(&origin);
        }
        for header in ["deprecation", "sunset"] {
            if response.headers().contains_key(header) {
                tracing::warn!(%host, header, "the forge announces a deprecation");
            }
        }

        let mut builder = Response::builder()
            .status(status)
            .version(response.version());
        if let Some(headers) = builder.headers_mut() {
            *headers = response.headers().clone();
        }
        let body = response.bytes().await.map_err(|_| {
            self.paced.fail(&origin, Failure::Unavailable, None);
            TransportError::Unavailable
        })?;
        drop(ticket);
        let paced = self.paced.clone();
        builder = builder.extension(Meter::new(move |cost| {
            charge.report(&cost, paced.now());
            // A 429 already backed the origin off above: once per failure.
            if cost.secondary_limit && status != StatusCode::TOO_MANY_REQUESTS {
                paced.fail(&origin, Failure::RateLimited, None);
            }
        }));
        builder
            .body(body)
            .map_err(|_| TransportError::Invalid("the response can't be rebuilt".into()))
    }
}

/// How long a response's `Retry-After` asks to wait: a number of seconds, or an HTTP date.
fn retry_after(headers: &HeaderMap, now: Timestamp) -> Option<SignedDuration> {
    let value = headers
        .get(http::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    if let Ok(seconds) = value.parse::<i64>() {
        return Some(SignedDuration::from_secs(seconds.max(0)));
    }
    let at = jiff::fmt::rfc2822::DateTimeParser::new()
        .parse_timestamp(value)
        .ok()?;
    Some(at.duration_since(now).max(SignedDuration::ZERO))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;

    use axum::Router;
    use axum::extract::Request as AxumRequest;
    use axum::response::IntoResponse;
    use axum::routing::any;
    use strait_sdk::transport::{Cost, report, send};

    use super::*;
    use crate::pacing::Pacing;
    use crate::pacing::backoff::Schedule;
    use crate::pacing::budget::InstanceBudgets;
    use crate::pacing::clock::{Clock, FakeClock};

    const T0: Timestamp = Timestamp::constant(1_000_000, 0);

    type Seen = Arc<StdMutex<Vec<(String, http::HeaderMap)>>>;

    /// A local server answering each path with a chosen status, recording what it gets.
    async fn server() -> (Url, Seen) {
        let seen: Seen = Arc::default();
        let recorder = seen.clone();
        let app = Router::new().fallback(any(move |request: AxumRequest| {
            let recorder = recorder.clone();
            async move {
                recorder
                    .lock()
                    .unwrap()
                    .push((request.uri().to_string(), request.headers().clone()));
                match request.uri().path() {
                    "/not-modified" => StatusCode::NOT_MODIFIED.into_response(),
                    "/slow-down" => StatusCode::TOO_MANY_REQUESTS.into_response(),
                    "/slow-down-120" => {
                        (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "120")]).into_response()
                    }
                    "/forbidden-until" => (
                        StatusCode::FORBIDDEN,
                        [("retry-after", "Mon, 12 Jan 1970 13:48:20 GMT")],
                    )
                        .into_response(),
                    "/down" => StatusCode::BAD_GATEWAY.into_response(),
                    "/missing" => StatusCode::NOT_FOUND.into_response(),
                    _ => StatusCode::OK.into_response(),
                }
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, seen)
    }

    /// Pacing on a fake clock at `T0`, with backoffs at their ceiling.
    fn pacing() -> (Pacing, FakeClock) {
        let clock = FakeClock::at(T0);
        let pacing = Pacing::with_jitter(Arc::new(clock.clone()), Arc::new(|ceiling| ceiling));
        (pacing, clock)
    }

    fn transport(origin: &Url, presentation: Presentation, pacing: &Pacing) -> HttpService {
        transport_on(origin, presentation, pacing, Schedule::default())
    }

    fn transport_on(
        origin: &Url,
        presentation: Presentation,
        pacing: &Pacing,
        schedule: Schedule,
    ) -> HttpService {
        let paced = pacing.paced("home", "c", InstanceBudgets::default(), schedule);
        Transport::new(
            client(),
            Credential {
                origins: vec![origin.origin()],
                secret: Secret::new("tok3n"),
            },
            presentation,
            &["api".to_string(), "git".to_string()],
            paced,
        )
        .service()
    }

    async fn get(
        service: &HttpService,
        url: &Url,
        path: &str,
        bucket: &'static str,
    ) -> Result<Response<Bytes>, TransportError> {
        send(
            service,
            request(&url.join(path).unwrap(), Some(Bucket(bucket))),
        )
        .await
    }

    fn request(url: &Url, bucket: Option<Bucket>) -> Request<Bytes> {
        let mut request = Request::get(url.as_str())
            .header("authorization", "Bearer chosen-by-the-connector")
            .body(Bytes::new())
            .unwrap();
        if let Some(bucket) = bucket {
            request.extensions_mut().insert(bucket);
        }
        request
    }

    #[tokio::test]
    async fn the_token_goes_in_authorization_with_the_user_agent() {
        let (url, seen) = server().await;
        let (pacing, _) = pacing();
        let service = transport(&url, Presentation::Bearer, &pacing);

        let response = send(
            &service,
            request(&url.join("x").unwrap(), Some(Bucket("api"))),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), 200);

        let (_, headers) = seen.lock().unwrap()[0].clone();
        assert_eq!(headers["authorization"], "Bearer tok3n");
        assert_eq!(headers["user-agent"], USER_AGENT);
        assert!(USER_AGENT.starts_with("strait/"));
        assert!(USER_AGENT.ends_with(" (+https://github.com/strait-sync/strait)"));
        assert_eq!(pacing.requests_sent("home", "api"), 1);
    }

    #[tokio::test]
    async fn basic_presentation_carries_the_fixed_username() {
        let (url, seen) = server().await;
        let service = transport(
            &url,
            Presentation::Basic("x-access-token".into()),
            &pacing().0,
        );
        send(&service, request(&url, Some(Bucket("api"))))
            .await
            .unwrap();
        let (_, headers) = seen.lock().unwrap()[0].clone();
        let expected = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("x-access-token:tok3n")
        );
        assert_eq!(headers["authorization"], expected.as_str());
    }

    #[tokio::test]
    async fn no_credential_reaches_another_origin() {
        let (url, seen) = server().await;
        let (elsewhere, _) = server().await;
        let service = transport(&elsewhere, Presentation::Bearer, &pacing().0);
        send(&service, request(&url, Some(Bucket("api"))))
            .await
            .unwrap();
        let (_, headers) = seen.lock().unwrap()[0].clone();
        assert!(!headers.contains_key("authorization"));
        assert_eq!(headers["user-agent"], USER_AGENT);
    }

    #[tokio::test]
    async fn a_request_without_a_bucket_is_never_sent() {
        let (url, seen) = server().await;
        let (pacing, _) = pacing();
        let service = transport(&url, Presentation::Bearer, &pacing);
        let error = send(&service, request(&url, None)).await.unwrap_err();
        assert_eq!(error, TransportError::NoBucket);
        let error = send(&service, request(&url, Some(Bucket("other"))))
            .await
            .unwrap_err();
        assert!(matches!(error, TransportError::Invalid(_)));
        assert!(seen.lock().unwrap().is_empty());
        assert_eq!(pacing.requests_sent("home", "api"), 0);
    }

    #[tokio::test]
    async fn a_304_and_a_429_pass_through_unretried() {
        let (url, seen) = server().await;
        let service = transport(&url, Presentation::Bearer, &pacing().0);
        let response = send(
            &service,
            request(&url.join("not-modified").unwrap(), Some(Bucket("api"))),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), 304);
        let response = send(
            &service,
            request(&url.join("slow-down").unwrap(), Some(Bucket("api"))),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), 429);
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_5xx_is_unavailable_and_still_counted() {
        let (url, seen) = server().await;
        let (pacing, _) = pacing();
        let service = transport(&url, Presentation::Bearer, &pacing);
        let error = send(
            &service,
            request(&url.join("down").unwrap(), Some(Bucket("api"))),
        )
        .await
        .unwrap_err();
        assert_eq!(error, TransportError::Unavailable);
        assert_eq!(seen.lock().unwrap().len(), 1, "sent once, not retried");
        assert_eq!(pacing.requests_sent("home", "api"), 1);
    }

    /// PROTO-25: a `5xx` a connector pins as the forge refusing the request's body reaches
    /// it as a response, and doesn't back its origin off; any other stays `unavailable`.
    #[tokio::test]
    async fn a_pinned_5xx_reaches_the_connector() {
        let (url, _) = server().await;
        let (pacing, clock) = pacing();
        let service = transport(&url, Presentation::Bearer, &pacing);
        let pinning = |statuses: &'static [StatusCode]| {
            let mut request = request(&url.join("down").unwrap(), Some(Bucket("api")));
            request.extensions_mut().insert(RefusedBody(statuses));
            request
        };
        let response = send(&service, pinning(&[StatusCode::BAD_GATEWAY]))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        // Still sent at once: no backoff holds the origin, which would move the clock.
        assert!(get(&service, &url, "ok", "api").await.is_ok());
        assert_eq!(clock.now(), T0);

        let error = send(&service, pinning(&[StatusCode::INTERNAL_SERVER_ERROR]))
            .await
            .unwrap_err();
        assert_eq!(error, TransportError::Unavailable);
    }

    #[tokio::test]
    async fn an_unreachable_forge_is_unavailable() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        drop(listener);
        let service = transport(&url, Presentation::Bearer, &pacing().0);
        let error = send(&service, request(&url, Some(Bucket("api"))))
            .await
            .unwrap_err();
        assert_eq!(error, TransportError::Unavailable);
    }

    /// ENG-13: an origin answering `5xx` backs off from 30 seconds, doubling, and a success
    /// resets it; a `4xx` is neither.
    #[tokio::test]
    async fn an_origin_answering_5xx_backs_off_and_a_success_resets_it() {
        let (url, _) = server().await;
        let (pacing, clock) = pacing();
        let service = transport(&url, Presentation::Bearer, &pacing);
        let origin = url.origin().ascii_serialization();

        get(&service, &url, "down", "api").await.unwrap_err();
        assert_eq!(
            pacing.backoff().until(&origin),
            Some(T0 + SignedDuration::from_secs(30))
        );
        get(&service, &url, "down", "git").await.unwrap_err();
        assert_eq!(
            clock.now(),
            T0 + SignedDuration::from_secs(30),
            "every bucket waits"
        );
        assert_eq!(
            pacing.backoff().until(&origin),
            Some(T0 + SignedDuration::from_secs(90))
        );
        // A 404 answers, but isn't the success that resets the backoff.
        get(&service, &url, "missing", "api").await.unwrap();
        assert_eq!(clock.now(), T0 + SignedDuration::from_secs(90));
        assert!(pacing.backoff().until(&origin).is_some());
        get(&service, &url, "ok", "api").await.unwrap();
        assert_eq!(pacing.backoff().until(&origin), None);
        assert!(pacing.backoff().starts().is_empty());
    }

    /// ENG-5: on a `429` with `Retry-After`, nothing goes to that bucket until the time
    /// passes.
    #[tokio::test]
    async fn a_429_with_retry_after_holds_its_bucket_until_the_time_passes() {
        let (url, _) = server().await;
        let (pacing, clock) = pacing();
        let service = transport(&url, Presentation::Bearer, &pacing);
        let response = get(&service, &url, "slow-down-120", "api").await.unwrap();
        assert_eq!(response.status(), 429, "the connector sees the 429");
        get(&service, &url, "ok", "api").await.unwrap();
        assert_eq!(clock.now(), T0 + SignedDuration::from_secs(120));
    }

    #[tokio::test]
    async fn a_retry_after_as_a_date_on_any_answer_holds_the_bucket() {
        let (url, _) = server().await;
        let (pacing, clock) = pacing();
        let service = transport(&url, Presentation::Bearer, &pacing);
        get(&service, &url, "forbidden-until", "api").await.unwrap();
        get(&service, &url, "ok", "git").await.unwrap();
        assert_eq!(clock.now(), T0, "another bucket isn't held");
        get(&service, &url, "ok", "api").await.unwrap();
        // 13:48:20 on 12 January 1970 is 100 seconds after T0.
        assert_eq!(clock.now(), T0 + SignedDuration::from_secs(100));
    }

    #[test]
    fn retry_after_reads_seconds_and_dates() {
        let mut headers = HeaderMap::new();
        let now = Timestamp::from_second(1_000).unwrap();
        assert_eq!(retry_after(&headers, now), None);
        headers.insert("retry-after", HeaderValue::from_static(" 30 "));
        assert_eq!(
            retry_after(&headers, now),
            Some(SignedDuration::from_secs(30))
        );
        headers.insert(
            "retry-after",
            HeaderValue::from_static("Thu, 01 Jan 1970 00:17:30 GMT"),
        );
        assert_eq!(
            retry_after(&headers, now),
            Some(SignedDuration::from_secs(50))
        );
        headers.insert("retry-after", HeaderValue::from_static("soon"));
        assert_eq!(retry_after(&headers, now), None);
    }

    /// ENG-4: a connector reports what a response says about its cost to the meter on it.
    #[tokio::test]
    async fn a_reported_cost_reaches_the_budget_and_a_secondary_limit_backs_off() {
        let (url, _) = server().await;
        let (pacing, clock) = pacing();
        let service = transport(&url, Presentation::Bearer, &pacing);

        let response = get(&service, &url, "ok", "api").await.unwrap();
        report(
            &response,
            Cost {
                limit: Some(5_000),
                remaining: Some(0),
                reset: Some(T0 + SignedDuration::from_mins(10)),
                ..Cost::default()
            },
        );
        get(&service, &url, "ok", "api").await.unwrap();
        assert_eq!(clock.now(), T0 + SignedDuration::from_mins(10));

        let response = get(&service, &url, "ok", "git").await.unwrap();
        report(
            &response,
            Cost {
                secondary_limit: true,
                ..Cost::default()
            },
        );
        let origin = url.origin().ascii_serialization();
        assert_eq!(
            pacing.backoff().until(&origin),
            Some(clock.now() + SignedDuration::from_secs(60)),
            "a rate limit waits at least 60 seconds"
        );
    }

    /// A secondary-limit `429` is one failure: the origin backs off once, not twice.
    #[tokio::test]
    async fn a_secondary_limit_429_backs_the_origin_off_once() {
        let (url, _) = server().await;
        let (pacing, _) = pacing();
        // A first wait of 100 seconds: a second failure would make it 200.
        let schedule = Schedule {
            initial: SignedDuration::from_secs(100),
            ..Schedule::default()
        };
        let service = transport_on(&url, Presentation::Bearer, &pacing, schedule);
        let response = get(&service, &url, "slow-down", "api").await.unwrap();
        report(
            &response,
            Cost {
                secondary_limit: true,
                ..Cost::default()
            },
        );
        let origin = url.origin().ascii_serialization();
        assert_eq!(
            pacing.backoff().until(&origin),
            Some(T0 + SignedDuration::from_secs(100))
        );
    }

    /// ENG-5 and ENG-13: a `429` without `Retry-After` is never retried blindly: the
    /// origin waits at least 60 seconds.
    #[tokio::test]
    async fn a_429_without_retry_after_waits_at_least_60_seconds() {
        let (url, _) = server().await;
        let (pacing, clock) = pacing();
        let service = transport(&url, Presentation::Bearer, &pacing);
        get(&service, &url, "slow-down", "api").await.unwrap();
        get(&service, &url, "ok", "git").await.unwrap();
        assert_eq!(clock.now(), T0 + SignedDuration::from_secs(60));
    }

    #[test]
    fn a_secret_never_shows_in_debug_output() {
        let credential = Credential {
            origins: vec![],
            secret: Secret::new("tok3n"),
        };
        assert!(!format!("{credential:?}").contains("tok3n"));
    }
}
