// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! octocrab on the engine's transport (GH-1, GH-2).
//!
//! octocrab gets the engine's service and none of its own middleware: no retry, so a `429`
//! is retried by nobody but the engine (GH-2); no cache, so a `304` reaches the connector as
//! a `304`; no credential, which the engine presents. Relative URIs, octocrab's own and
//! those of relative `Link` headers, are resolved against the instance's API root.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::Bytes;
use http::{HeaderValue, Request, Response, Uri};
use http_body_util::{BodyExt, Full};
use octocrab::OctoBody;
use octocrab::{AuthState, Octocrab, OctocrabBuilder};
use strait_sdk::protocol::Outcome;
use strait_sdk::transport::{Bucket, HttpService, TransportError, report};
use tower::{BoxError, Service, ServiceExt};
use url::Url;

use crate::actor::NodeIds;
use crate::cost;

/// GitHub's REST `core` bucket.
pub const REST: Bucket = Bucket("rest");
/// GitHub's GraphQL bucket.
pub const GRAPHQL: Bucket = Bucket("graphql");
/// GitHub's search bucket.
pub const SEARCH: Bucket = Bucket("search");
/// Git over HTTPS, its own bucket, which costs no REST points (GIT-7). The engine runs Git
/// and counts it there.
pub const GIT: Bucket = Bucket("git");

/// The REST API version the connector is written against.
const API_VERSION: HeaderValue = HeaderValue::from_static("2022-11-28");

pub(crate) struct Client {
    pub(crate) octocrab: Octocrab,
    pub(crate) node_ids: NodeIds,
}

impl Client {
    pub(crate) fn new(transport: HttpService, api: Url) -> Self {
        let service = EngineService { transport, api };
        let octocrab = OctocrabBuilder::new_empty()
            .with_service(service)
            .with_auth(AuthState::None)
            .build()
            .expect("building octocrab on a custom service can't fail");
        Client {
            octocrab,
            node_ids: NodeIds::default(),
        }
    }
}

/// The engine's transport as octocrab's service.
#[derive(Clone)]
struct EngineService {
    transport: HttpService,
    api: Url,
}

impl EngineService {
    /// An absolute URI as is; a relative one against the API root, unless it already
    /// starts with the root's path.
    fn resolve(&self, uri: &Uri) -> Result<Uri, BoxError> {
        if uri.scheme().is_some() {
            return Ok(uri.clone());
        }
        let relative = uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
        let root = self.api.path().trim_end_matches('/');
        let path = relative.strip_prefix(root).unwrap_or(relative);
        let joined = format!(
            "{}{}",
            self.api.as_str().trim_end_matches('/'),
            if path.starts_with('/') {
                path.to_string()
            } else {
                format!("/{path}")
            }
        );
        Ok(joined.parse()?)
    }
}

impl Service<Request<OctoBody>> for EngineService {
    type Response = Response<Full<Bytes>>;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, BoxError>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), BoxError>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: Request<OctoBody>) -> Self::Future {
        let transport = self.transport.clone();
        let (mut parts, body) = request.into_parts();
        let resolved = self.resolve(&parts.uri);
        Box::pin(async move {
            parts.uri = resolved?;
            let bucket = match parts.extensions.get::<Bucket>() {
                Some(bucket) => *bucket,
                None if parts.uri.path().ends_with("/graphql") => GRAPHQL,
                None => REST,
            };
            parts.extensions.insert(bucket);
            if !parts.headers.contains_key(http::header::ACCEPT) {
                parts.headers.insert(
                    http::header::ACCEPT,
                    HeaderValue::from_static("application/vnd.github+json"),
                );
            }
            parts.headers.insert("x-github-api-version", API_VERSION);
            // On every GraphQL call (GH-5), and on REST's too, whose answers would give Actors
            // node ids in the form before (GH-26).
            parts
                .headers
                .insert("x-github-next-global-id", HeaderValue::from_static("1"));
            let body = body.collect().await?.to_bytes();
            let response = transport.oneshot(Request::from_parts(parts, body)).await?;
            // Every response's cost is reported here, before octocrab reads it (GH-6).
            report(&response, cost::of(bucket, &response));
            Ok(response.map(Full::new))
        })
    }
}

/// The outcome of a request octocrab couldn't complete: the engine's, when its transport
/// refused or failed it, so that `unavailable` stays the engine's to assign (PROTO-27).
pub(crate) fn outcome_of(error: octocrab::Error) -> Outcome {
    if let octocrab::Error::Service { source, .. } = &error
        && let Some(transport) = source.downcast_ref::<TransportError>()
    {
        return Outcome::from(transport.clone());
    }
    Outcome::ProtocolError {
        detail: "octocrab couldn't complete a request".into(),
    }
}
