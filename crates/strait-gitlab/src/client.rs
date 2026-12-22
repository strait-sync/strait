// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The `gitlab` crate's endpoint layer on the engine's transport (GL-1): the crate builds a
//! request from an [`Endpoint`], its own or one written by hand here, and [`Client`] sends
//! it through the engine, which presents the credential (GL-4), against the bucket the call
//! draws on (GL-5). The crate's own client is never used, nor its error texts: a refusal is
//! read here, into an [`Outcome`] that holds none of GitLab's words (ADR 0016).

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use bytes::Bytes;
use gitlab::api::{self, ApiError, AsyncClient, AsyncQuery, Endpoint, RestClient};
use http::{Request, Response};
use serde::de::DeserializeOwned;
use strait_sdk::protocol::{Outcome, Unreadable};
use strait_sdk::transport::{Bucket, HttpService, report, send};
use url::Url;

use crate::outcome::Refusal;
use crate::{API, cost};

/// GitLab's REST API, under an instance's root.
pub(crate) const REST: [&str; 2] = ["api", "v4"];

/// One GitLab instance, reached through the engine's transport.
pub(crate) struct Client {
    /// The instance's root, a relative one included, with no trailing segment.
    root: Url,
    transport: HttpService,
    /// The limit GitLab last stated for the `api` bucket, in requests a minute; 0 until it
    /// states one.
    api_limit: AtomicU64,
}

impl Client {
    pub(crate) fn new(root: &Url, transport: HttpService) -> Self {
        let mut root = root.clone();
        if let Ok(mut segments) = root.path_segments_mut() {
            segments.pop_if_empty();
        }
        Client {
            root,
            transport,
            api_limit: AtomicU64::new(0),
        }
    }

    /// Whether the instance is GitLab.com, whose limits are published and whose plans are its
    /// groups', not the instance's.
    pub(crate) fn is_gitlab_com(&self) -> bool {
        self.root.host_str() == Some("gitlab.com")
    }

    /// The limit GitLab last stated for the `api` bucket, in requests a minute (GL-5): its
    /// headers count by the minute, whatever period its administrator set.
    pub(crate) fn api_limit(&self) -> Option<NonZeroU64> {
        NonZeroU64::new(self.api_limit.load(Ordering::Relaxed))
    }

    /// The instance's root with `segments` under it, each encoded for its place (GL-3).
    pub(crate) fn under<'a>(&self, segments: impl IntoIterator<Item = &'a str>) -> Url {
        let mut url = self.root.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.extend(segments);
        }
        url
    }

    /// Sends the request of `endpoint` on the `api` bucket; any 2xx is success.
    pub(crate) async fn call<E>(&self, endpoint: &E) -> Result<Vec<u8>, Refusal>
    where
        E: Endpoint + Sync,
    {
        let drawing = Drawing {
            client: self,
            bucket: API,
        };
        let answered = api::raw(endpoint).query_async(&drawing).await;
        answered.map_err(|error| match error {
            ApiError::Client { source } => source,
            // Every response is read before the crate sees it: what is left is a request
            // that couldn't be built. Its text may quote a value, and is never kept.
            _ => Refusal::from(Outcome::ProtocolError {
                detail: "a GitLab request couldn't be built".into(),
            }),
        })
    }

    /// Sends the request of `endpoint` on the `api` bucket, and reads its answer into one
    /// of the structs written by hand.
    pub(crate) async fn get<T, E>(&self, endpoint: &E) -> Result<T, Refusal>
    where
        T: DeserializeOwned,
        E: Endpoint + Sync,
    {
        Ok(decode(&self.call(endpoint).await?)?)
    }

    /// Sends one request on `bucket`: it reports what the answer says of its cost, and reads
    /// a refusal.
    pub(crate) async fn send(
        &self,
        bucket: Bucket,
        mut request: Request<Bytes>,
    ) -> Result<Response<Bytes>, Refusal> {
        request.extensions_mut().insert(bucket);
        let response = send(&self.transport, request)
            .await
            .map_err(|error| Refusal::from(Outcome::from(error)))?;
        let cost = cost::of(bucket, response.headers());
        if let Some(limit) = cost.limit {
            self.api_limit.store(limit, Ordering::Relaxed);
        }
        report(&response, cost);
        if response.status().is_success() {
            Ok(response)
        } else {
            Err(Refusal::read(
                response.status(),
                response.headers(),
                response.body(),
            ))
        }
    }

    /// The URL of `endpoint`, a path whose segments are encoded already. A value that would
    /// leave the API's own paths, which a segment of dots would, is refused (GL-3).
    fn rest_url(&self, endpoint: &str) -> Option<Url> {
        let rest = self.under(REST);
        let url = Url::parse(&format!("{rest}/{endpoint}")).ok()?;
        let segments = |url: &Url| url.path_segments().map_or(0, Iterator::count);
        (segments(&url) == segments(&rest) + endpoint.split('/').count()).then_some(url)
    }
}

/// A client drawing on one bucket, as the `gitlab` crate takes one.
struct Drawing<'a> {
    client: &'a Client,
    bucket: Bucket,
}

impl RestClient for Drawing<'_> {
    type Error = Refusal;

    fn rest_endpoint(&self, endpoint: &str) -> Result<Url, ApiError<Self::Error>> {
        self.client.rest_url(endpoint).ok_or_else(|| {
            ApiError::client(Refusal::from(Outcome::ProtocolError {
                detail: "a value GitLab's API has no path for".into(),
            }))
        })
    }
}

#[async_trait]
impl AsyncClient for Drawing<'_> {
    async fn rest_async(
        &self,
        request: http::request::Builder,
        body: Vec<u8>,
    ) -> Result<Response<Bytes>, ApiError<Self::Error>> {
        let request = request.body(Bytes::from(body)).map_err(|_| {
            ApiError::client(Refusal::from(Outcome::ProtocolError {
                detail: "a GitLab request couldn't be built".into(),
            }))
        })?;
        self.client
            .send(self.bucket, request)
            .await
            .map_err(ApiError::client)
    }
}

/// Reads an answer into a struct. What it can't read is named by its place, never by
/// serde's message, which quotes the forge's values (ADR 0016).
pub(crate) fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, Outcome> {
    serde_json::from_slice(body).map_err(|error| {
        Outcome::from(Unreadable::Body {
            line: error.line() as u64,
            column: error.column() as u64,
        })
    })
}
