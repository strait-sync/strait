// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Sending a GraphQL query and reading its envelope.

use std::collections::BTreeSet;

use bytes::Bytes;
use http::{HeaderMap, Method, Request};
use http_body_util::BodyExt;
use jiff::Timestamp;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use strait_sdk::protocol::{Outcome, Unreadable};

use crate::client::{self, Client, GRAPHQL};
use crate::endpoints::Endpoints;
use crate::outcome;

/// A query's request, in the GraphQL bucket.
pub(crate) fn request(
    endpoints: &Endpoints,
    query: &str,
    variables: serde_json::Value,
) -> Request<Bytes> {
    let body = json!({ "query": query, "variables": variables });
    let mut request = Request::builder()
        .method(Method::POST)
        .uri(endpoints.graphql.as_str())
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(Bytes::from(body.to_string()))
        .expect("a valid GraphQL request");
    request.extensions_mut().insert(GRAPHQL);
    request
}

/// Sends a query; a non-success status is its outcome.
pub(crate) async fn execute(client: &Client, request: Request<Bytes>) -> Result<Bytes, Outcome> {
    execute_dated(client, request).await.map(|(body, _)| body)
}

/// Sends a query; returns its body with the server's time, if the answer gives one.
pub(crate) async fn execute_dated(
    client: &Client,
    request: Request<Bytes>,
) -> Result<(Bytes, Option<Timestamp>), Outcome> {
    let (body, headers) = execute_whole(client, request).await?;
    Ok((body, strait_sdk::date::server_date(&headers)))
}

/// Sends a query; returns its body with the answer's headers.
pub(crate) async fn execute_whole(
    client: &Client,
    request: Request<Bytes>,
) -> Result<(Bytes, HeaderMap), Outcome> {
    let response = client
        .octocrab
        .execute(request)
        .await
        .map_err(client::outcome_of)?;
    let (parts, body) = response.into_parts();
    let body = body
        .collect()
        .await
        .map_err(|_| Outcome::from(Unreadable::Truncated))?
        .to_bytes();
    if !parts.status.is_success() {
        return Err(outcome::from_response(parts.status, &parts.headers, &body));
    }
    Ok((body, parts.headers))
}

/// What a `NOT_FOUND` error means to the query that got it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotFound {
    /// The query as a whole found nothing: `not_found`.
    IsOutcome,
    /// A field answered `null`, which the query reads as an answer.
    IsNull,
}

/// What a query over `nodes(ids:)` answered: its data, and the nodes, by their place among the
/// ids asked for, that an error kept from being read whole.
pub(crate) fn nodes<T: DeserializeOwned>(body: &[u8]) -> Result<(T, BTreeSet<usize>), Outcome> {
    nodes_at(body, &["nodes"])
}

/// What a query that lists nodes at the path `list` answered: its data, and the nodes, by
/// their place in the list, that an error kept from being read whole. An error GitHub ties to
/// no node makes the whole answer `incomplete`, as [`data`] does (GH-36).
pub(crate) fn nodes_at<T: DeserializeOwned>(
    body: &[u8],
    list: &[&str],
) -> Result<(T, BTreeSet<usize>), Outcome> {
    let envelope: Envelope<T> = decode(body)?;
    let mut unread = BTreeSet::new();
    for error in envelope.errors.iter().filter(|error| !error.is_not_found()) {
        let mut path = error.path.iter();
        let listed = list
            .iter()
            .all(|field| path.next().and_then(serde_json::Value::as_str) == Some(field));
        let place = path.next().and_then(serde_json::Value::as_u64);
        let Some(place) = place.filter(|_| listed) else {
            return Err(errors());
        };
        unread.insert(place as usize);
    }
    let data = envelope.data.ok_or_else(|| missing("nodes"))?;
    Ok((data, unread))
}

/// The envelope's `data`. Any other error makes the answer `incomplete`: a partial answer
/// is never read as if it were whole (GH-36).
pub(crate) fn data<T: DeserializeOwned>(
    body: &[u8],
    not_found: NotFound,
) -> Result<Option<T>, Outcome> {
    let envelope: Envelope<T> = decode(body)?;
    if not_found == NotFound::IsOutcome && envelope.errors.iter().any(GraphqlError::is_not_found) {
        return Err(Outcome::NotFound);
    }
    if envelope.errors.iter().any(|error| !error.is_not_found()) {
        return Err(errors());
    }
    Ok(envelope.data)
}

fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<Envelope<T>, Outcome> {
    serde_json::from_slice(body).map_err(|error| {
        // Where, never serde's message, which quotes the forge's values (ADR 0016).
        Outcome::from(Unreadable::Body {
            line: error.line() as u64,
            column: error.column() as u64,
        })
    })
}

fn errors() -> Outcome {
    Outcome::Incomplete {
        reason: "the query answered GraphQL errors".into(),
        fields: Vec::new(),
    }
}

pub(crate) fn missing(field: &str) -> Outcome {
    Outcome::from(Unreadable::MissingField {
        field: field.to_string(),
    })
}

#[derive(Deserialize)]
struct Envelope<T> {
    data: Option<T>,
    #[serde(default)]
    errors: Vec<GraphqlError>,
}

#[derive(Deserialize)]
struct GraphqlError {
    #[serde(rename = "type")]
    kind: Option<String>,
    /// The field it kept from being read, from the root, a list's member by its place.
    #[serde(default)]
    path: Vec<serde_json::Value>,
}

impl GraphqlError {
    fn is_not_found(&self) -> bool {
        self.kind.as_deref() == Some("NOT_FOUND")
    }
}
