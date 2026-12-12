// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The engine's transport, as a connector sees it: a tower `Service` over `http` types
//! (ADR 0003, PROTO-22). The connector builds a request and names its budget bucket; the
//! engine checks the budget, presents the credential, sets the User-Agent, sends and
//! counts.

use bytes::Bytes;
use http::{Request, Response};
use tower::ServiceExt;
use tower::util::BoxCloneSyncService;

use crate::protocol::Outcome;

/// The service the engine hands a connector. Every request it sends carries a [`Bucket`].
pub type HttpService = BoxCloneSyncService<Request<Bytes>, Response<Bytes>, TransportError>;

/// The budget bucket a request draws on, from the connector's manifest. Set as a request
/// extension; the engine refuses a request without one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Bucket(pub &'static str);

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
}

impl From<TransportError> for Outcome {
    fn from(error: TransportError) -> Self {
        match error {
            TransportError::Unavailable => Outcome::Unavailable,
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
