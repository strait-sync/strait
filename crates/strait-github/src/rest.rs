// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! REST GETs and their pagination, which follows `Link` headers, relative or absolute
//! (GH-1). The engine's transport resolves a relative one against the API root.

use bytes::Bytes;
use http::{HeaderMap, HeaderName, Method, Request, StatusCode};
use http_body_util::BodyExt;
use jiff::Timestamp;
use serde::de::DeserializeOwned;
use strait_sdk::protocol::{Outcome, Unreadable};
use strait_sdk::transport::Redirected;
use url::Url;

use crate::client::{self, Client, REST};
use crate::outcome;

/// A REST answer: its body, the next page's URI if the `Link` header names one, and the
/// server's time, if its `Date` header gives one.
pub(crate) struct Answer {
    pub(crate) body: Bytes,
    pub(crate) next: Option<String>,
    pub(crate) date: Option<Timestamp>,
    /// Where a redirect led, whether the transport followed it, and this is the answer there,
    /// or left it to the connector (GH-22).
    pub(crate) led_to: Option<Url>,
}

/// Every page of a listing, and the server's time when it answered the first (GH-41).
pub(crate) struct Listing<T> {
    pub(crate) items: Vec<T>,
    pub(crate) date: Timestamp,
}

/// Sends a GET in the REST bucket; a non-success status is its outcome.
pub(crate) async fn get(client: &Client, uri: &str) -> Result<Answer, Outcome> {
    let (status, headers, answer) = send(client, uri).await?;
    if !status.is_success() {
        return Err(outcome::from_response(status, &headers, &answer.body));
    }
    Ok(answer)
}

/// [`get`], answered in the media type `accept`.
pub(crate) async fn get_as(client: &Client, uri: &str, accept: &str) -> Result<Answer, Outcome> {
    let accept = Some((http::header::ACCEPT, accept));
    let (status, headers, answer) = send_with(client, uri, accept).await?;
    if !status.is_success() {
        return Err(outcome::from_response(status, &headers, &answer.body));
    }
    Ok(answer)
}

/// Sends a GET in the REST bucket and returns its answer whatever its status, with its
/// status and headers, for a caller that reads a `3xx` itself (GH-23).
pub(crate) async fn send(
    client: &Client,
    uri: &str,
) -> Result<(StatusCode, HeaderMap, Answer), Outcome> {
    send_unless(client, uri, None).await
}

/// [`send`], answered `304` with no body while the resource still has `etag` (GH-16).
pub(crate) async fn send_unless(
    client: &Client,
    uri: &str,
    etag: Option<&str>,
) -> Result<(StatusCode, HeaderMap, Answer), Outcome> {
    send_with(
        client,
        uri,
        etag.map(|etag| (http::header::IF_NONE_MATCH, etag)),
    )
    .await
}

/// [`send`], answered `304` with no body while the resource wasn't updated after `at`, to the
/// second (GH-26).
pub(crate) async fn send_if_modified(
    client: &Client,
    uri: &str,
    at: Option<Timestamp>,
) -> Result<(StatusCode, HeaderMap, Answer), Outcome> {
    let at = at.map(strait_sdk::date::http_date);
    let header = at
        .as_deref()
        .map(|at| (http::header::IF_MODIFIED_SINCE, at));
    send_with(client, uri, header).await
}

/// [`send`], with one more header.
async fn send_with(
    client: &Client,
    uri: &str,
    header: Option<(HeaderName, &str)>,
) -> Result<(StatusCode, HeaderMap, Answer), Outcome> {
    let mut request = Request::builder().method(Method::GET).uri(uri);
    if let Some((name, value)) = header {
        request = request.header(name, value);
    }
    let mut request = request
        .body(Bytes::new())
        .map_err(|_| Outcome::ProtocolError {
            detail: "a REST URI the connector built doesn't parse".into(),
        })?;
    request.extensions_mut().insert(REST);
    let response = client
        .octocrab
        .execute(request)
        .await
        .map_err(client::outcome_of)?;
    let (parts, body) = response.into_parts();
    let led_to = match parts.extensions.get::<Redirected>() {
        Some(Redirected(url)) => Some(url.clone()),
        None => redirect(uri, &parts.headers),
    };
    let body = body
        .collect()
        .await
        .map_err(|_| Outcome::from(Unreadable::Truncated))?
        .to_bytes();
    let answer = Answer {
        body,
        next: next_page(&parts.headers),
        date: strait_sdk::date::server_date(&parts.headers),
        led_to,
    };
    Ok((parts.status, parts.headers, answer))
}

/// Where a redirect from `uri` that the transport didn't follow leads.
fn redirect(uri: &str, headers: &HeaderMap) -> Option<Url> {
    let location = headers.get(http::header::LOCATION)?.to_str().ok()?;
    Url::parse(uri).ok()?.join(location).ok()
}

/// The server's time an answer gave, which a cursor keeps in place of the local clock
/// (GH-41): an answer without it is unreadable.
pub(crate) fn require_server_date(date: Option<Timestamp>) -> Result<Timestamp, Outcome> {
    date.ok_or_else(|| {
        Outcome::from(Unreadable::MissingField {
            field: "Date".into(),
        })
    })
}

/// Decodes a JSON body; where decoding stopped, never serde's message, which quotes the
/// forge's values (ADR 0016).
pub(crate) fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, Outcome> {
    serde_json::from_slice(body).map_err(|error| {
        Outcome::from(Unreadable::Body {
            line: error.line() as u64,
            column: error.column() as u64,
        })
    })
}

/// Every page of a listing, from `first` on, with the server's time when it answered the
/// first. A page that fails after the first leaves the listing cut off: `incomplete`,
/// naming `field`, never a shorter list (GH-36). A transient or unreadable answer stays
/// what it is, so the engine backs the origin off.
pub(crate) async fn all_pages<T: DeserializeOwned>(
    client: &Client,
    first: &str,
    field: &str,
) -> Result<Listing<T>, Outcome> {
    let mut items = Vec::new();
    let mut next = Some(first.to_string());
    let mut started = None;
    let mut page = 0;
    while let Some(uri) = next.take() {
        let answered = get(client, &uri).await.and_then(|answer| {
            if page == 0 {
                started = Some(require_server_date(answer.date)?);
            }
            decode::<Vec<T>>(&answer.body).map(|decoded| (decoded, answer.next))
        });
        let (decoded, following) = match answered {
            Ok(answer) => answer,
            Err(outcome) if page == 0 => return Err(outcome),
            Err(
                outcome @ (Outcome::RateLimited { .. }
                | Outcome::Unavailable
                | Outcome::UnreadableResponse { .. }),
            ) => return Err(outcome),
            Err(_) => {
                return Err(Outcome::Incomplete {
                    reason: "the listing was cut off mid-pagination".into(),
                    fields: vec![field.to_string()],
                });
            }
        };
        items.extend(decoded);
        next = following;
        page += 1;
    }
    Ok(Listing {
        items,
        date: started.expect("the first page answered"),
    })
}

/// The `rel="next"` target of a `Link` header.
fn next_page(headers: &HeaderMap) -> Option<String> {
    let link = headers.get(http::header::LINK)?.to_str().ok()?;
    link.split(',').find_map(|part| {
        let (target, params) = part.split_once(';')?;
        let is_next = params
            .split(';')
            .any(|param| matches!(param.trim(), "rel=\"next\"" | "rel=next"));
        let target = target.trim().strip_prefix('<')?.strip_suffix('>')?;
        is_next.then(|| target.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(http::header::LINK, value.parse().unwrap());
        headers
    }

    #[test]
    fn the_next_page_is_the_rel_next_target() {
        assert_eq!(
            next_page(&link(
                "<https://api.github.com/x?page=2>; rel=\"next\", <https://api.github.com/x?page=9>; rel=\"last\""
            ))
            .as_deref(),
            Some("https://api.github.com/x?page=2")
        );
        assert_eq!(
            next_page(&link("</x?page=3>; rel=\"next\"")).as_deref(),
            Some("/x?page=3")
        );
        assert_eq!(
            next_page(&link("<https://api.github.com/x?page=1>; rel=\"prev\"")),
            None
        );
        assert_eq!(next_page(&HeaderMap::new()), None);
    }
}
