// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The engine's transport: the tower `Service` every connector's requests go through
//! (ADR 0003, PROTO-22).
//!
//! It refuses a request that names no bucket, counts each request in its bucket before
//! sending it, sets the User-Agent (CLI-18), and presents the credential only to the
//! instance's origins (PROTO-23). It never retries and keeps no cache, so a `429` or a `304`
//! reaches the connector as sent. Nothing it logs holds a token, a path or a query.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use base64::Engine as _;
use bytes::Bytes;
use http::{HeaderValue, Request, Response};
use strait_sdk::protocol::Presentation;
use strait_sdk::transport::{Bucket, HttpService, TransportError};
use tower::Service;
use tower::util::BoxCloneSyncService;
use url::Url;

use crate::USER_AGENT;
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
            Presentation::Basic { username } => format!(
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

/// Requests sent per bucket: the engine's own count, a floor no connector can lower (ENG-4).
#[derive(Debug, Clone, Default)]
pub(crate) struct Counts(Arc<Mutex<BTreeMap<&'static str, u64>>>);

impl Counts {
    fn add(&self, bucket: Bucket) {
        *self.0.lock().unwrap().entry(bucket.0).or_default() += 1;
    }

    #[cfg(test)]
    pub(crate) fn get(&self, bucket: &str) -> u64 {
        self.0.lock().unwrap().get(bucket).copied().unwrap_or(0)
    }
}

/// The transport for one instance and credential.
#[derive(Clone)]
pub(crate) struct Transport {
    client: reqwest::Client,
    credential: Arc<Credential>,
    presentation: Presentation,
    buckets: Arc<[&'static str]>,
    counts: Counts,
}

impl Transport {
    pub(crate) fn new(
        client: reqwest::Client,
        credential: Credential,
        presentation: Presentation,
        buckets: &[&'static str],
        counts: Counts,
    ) -> Self {
        Transport {
            client,
            credential: Arc::new(credential),
            presentation,
            buckets: buckets.into(),
            counts,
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
        if !self.buckets.contains(&bucket.0) {
            return Err(TransportError::Invalid(format!(
                "the bucket {:?} isn't in the connector's manifest",
                bucket.0
            )));
        }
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
        let request = reqwest::Request::try_from(Request::from_parts(parts, body))
            .map_err(|_| TransportError::Invalid("the request can't be built".into()))?;

        self.counts.add(bucket);
        let response = self.client.execute(request).await.map_err(|_| {
            tracing::debug!(%method, %host, bucket = bucket.0, "no response");
            TransportError::Unavailable
        })?;
        let status = response.status();
        tracing::trace!(%method, %host, bucket = bucket.0, status = status.as_u16(), "request sent");
        // The engine assigns `unavailable` to every 5xx, before a connector sees it (ADR 0015).
        if status.is_server_error() {
            return Err(TransportError::Unavailable);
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
        let body = response
            .bytes()
            .await
            .map_err(|_| TransportError::Unavailable)?;
        builder
            .body(body)
            .map_err(|_| TransportError::Invalid("the response can't be rebuilt".into()))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;

    use axum::Router;
    use axum::extract::Request as AxumRequest;
    use axum::http::StatusCode;
    use axum::routing::any;
    use strait_sdk::transport::send;

    use super::*;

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
                    "/not-modified" => StatusCode::NOT_MODIFIED,
                    "/slow-down" => StatusCode::TOO_MANY_REQUESTS,
                    "/down" => StatusCode::BAD_GATEWAY,
                    _ => StatusCode::OK,
                }
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, seen)
    }

    fn transport(origin: &Url, presentation: Presentation, counts: Counts) -> HttpService {
        Transport::new(
            client(),
            Credential {
                origins: vec![origin.origin()],
                secret: Secret::new("tok3n"),
            },
            presentation,
            &["api"],
            counts,
        )
        .service()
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
        let counts = Counts::default();
        let service = transport(&url, Presentation::Bearer, counts.clone());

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
        assert_eq!(counts.get("api"), 1);
    }

    #[tokio::test]
    async fn basic_presentation_carries_the_fixed_username() {
        let (url, seen) = server().await;
        let service = transport(
            &url,
            Presentation::Basic {
                username: "x-access-token".into(),
            },
            Counts::default(),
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
        let service = transport(&elsewhere, Presentation::Bearer, Counts::default());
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
        let counts = Counts::default();
        let service = transport(&url, Presentation::Bearer, counts.clone());
        let error = send(&service, request(&url, None)).await.unwrap_err();
        assert_eq!(error, TransportError::NoBucket);
        let error = send(&service, request(&url, Some(Bucket("other"))))
            .await
            .unwrap_err();
        assert!(matches!(error, TransportError::Invalid(_)));
        assert!(seen.lock().unwrap().is_empty());
        assert_eq!(counts.get("api"), 0);
    }

    #[tokio::test]
    async fn a_304_and_a_429_pass_through_unretried() {
        let (url, seen) = server().await;
        let service = transport(&url, Presentation::Bearer, Counts::default());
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
        let counts = Counts::default();
        let service = transport(&url, Presentation::Bearer, counts.clone());
        let error = send(
            &service,
            request(&url.join("down").unwrap(), Some(Bucket("api"))),
        )
        .await
        .unwrap_err();
        assert_eq!(error, TransportError::Unavailable);
        assert_eq!(seen.lock().unwrap().len(), 1, "sent once, not retried");
        assert_eq!(counts.get("api"), 1);
    }

    #[tokio::test]
    async fn an_unreachable_forge_is_unavailable() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        drop(listener);
        let service = transport(&url, Presentation::Bearer, Counts::default());
        let error = send(&service, request(&url, Some(Bucket("api"))))
            .await
            .unwrap_err();
        assert_eq!(error, TransportError::Unavailable);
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
