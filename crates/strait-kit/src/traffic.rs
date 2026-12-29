// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What a connector asks a forge, and what it is answered: the kit's hand on the transport it
//! starts a connector with, in process or over the wire (KIT-1). It keeps each request's method
//! and path to itself: what a report shows of one is its route template.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};

use bytes::Bytes;
use http::{HeaderMap, Request, Response, StatusCode};
use jiff::Timestamp;
use strait_sdk::blob::BlobBody;
use strait_sdk::pins::{Routes, Template, template_of};
use strait_sdk::protocol::Blob;
use strait_sdk::transport::{HttpService, Redirected, RefusedBody, ServerErrors, TransportError};
use tower::ServiceExt;
use tower::util::BoxCloneSyncService;
use url::Url;

use crate::report::Announced;

/// A request a connector made, and how it ended.
#[derive(Clone)]
pub struct Exchange {
    method: String,
    /// Its path under the forge's root, which holds values: it is matched, and shown nowhere.
    path: Option<String>,
    /// Its route, where the connector's list has it.
    pub route: Option<Template>,
    /// The status answered; 0 for no answer.
    pub status: u16,
    /// Whether the forge sent it elsewhere, whoever followed.
    pub redirected: bool,
    /// How a report names it.
    pub name: String,
}

impl Exchange {
    /// Whether it only read.
    pub fn reads(&self) -> bool {
        self.method == "GET"
    }

    /// Whether it is of that route, on the connector's list or not.
    pub fn is(&self, route: Template) -> bool {
        let path = self.path.as_deref();
        path.is_some_and(|path| route.matches(&self.method, path))
    }

    pub fn succeeded(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// Everything one connector asked, in order.
#[derive(Clone)]
pub struct Traffic {
    routes: Routes,
    /// Where the forge's API is: a path is under the first of these that holds its URL.
    roots: Arc<[Url]>,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    exchanges: Vec<Exchange>,
    announced: BTreeSet<Announced>,
    /// The bytes the kit holds for an upload, by their id.
    blobs: BTreeMap<String, Bytes>,
    /// Whether a `200` is handed over as a `201`, and a `201` as a `200`.
    shifted: bool,
}

impl Traffic {
    /// Nothing yet, of a connector that builds `routes`, each a path under one of `roots`.
    pub fn new(routes: Routes, roots: impl IntoIterator<Item = Url>) -> Traffic {
        Traffic {
            routes,
            roots: roots.into_iter().collect(),
            state: Arc::default(),
        }
    }

    /// `transport`, what goes through it kept: what a connector is to be started with.
    pub fn record(&self, transport: HttpService) -> HttpService {
        let traffic = self.clone();
        BoxCloneSyncService::new(tower::service_fn(move |request: Request<Bytes>| {
            let (traffic, transport) = (traffic.clone(), transport.clone());
            async move { traffic.exchange(transport, request).await }
        }))
    }

    async fn exchange(
        &self,
        transport: HttpService,
        mut request: Request<Bytes>,
    ) -> Result<Response<Bytes>, TransportError> {
        self.fill(&mut request);
        // The transport keeps a server error's status from a connector in process (PROTO-25).
        // The kit asks for it, to report it, and keeps it from the connector all the same.
        let extensions = request.extensions_mut();
        let handed_over = extensions.insert(ServerErrors).is_some();
        let refusals = extensions.get::<RefusedBody>().cloned();
        let refusals = refusals.map(|pinned| pinned.0).unwrap_or_default();
        let method = request.method().as_str().to_string();
        let asked = self.asked(&method, &request.uri().to_string());
        let answered = transport.oneshot(request).await;
        let mut state = self.state();
        let (status, redirected) = match &answered {
            Ok(response) => (
                response.status().as_u16(),
                response.status().is_redirection()
                    || response.extensions().get::<Redirected>().is_some(),
            ),
            Err(_) => (0, false),
        };
        let (path, route, name) = asked;
        if let Ok(response) = &answered {
            state.announced.extend(announced(&name, response.headers()));
        }
        state.exchanges.push(Exchange {
            method,
            path,
            route,
            status,
            redirected,
            name,
        });
        let mut response = answered?;
        let status = response.status();
        if status.is_server_error() && !handed_over && !refusals.contains(&status) {
            return Err(TransportError::Unavailable);
        }
        if state.shifted {
            *response.status_mut() = match status {
                StatusCode::OK => StatusCode::CREATED,
                StatusCode::CREATED => StatusCode::OK,
                other => other,
            };
        }
        Ok(response)
    }

    /// The bytes the kit holds, where a request's body names them.
    fn fill(&self, request: &mut Request<Bytes>) {
        let Some(named) = request.extensions().get::<BlobBody>().cloned() else {
            return;
        };
        let held = self.state().blobs.get(&named.blob.id).cloned();
        if let Some(held) = held {
            request.extensions_mut().remove::<BlobBody>();
            *request.body_mut() = [&named.before[..], &held, &named.after].concat().into();
        }
    }

    /// The path of a request, its route and its name: its template, or, off the connector's list,
    /// no more than its method and the fixed words of its path.
    fn asked(&self, method: &str, uri: &str) -> (Option<String>, Option<Template>, String) {
        let url = Url::parse(uri).ok();
        let path = url.and_then(|url| {
            self.roots.iter().find_map(|root| {
                let same = url.origin() == root.origin();
                let rest = url.path().strip_prefix(root.path().trim_end_matches('/'))?;
                same.then(|| rest.to_string())
            })
        });
        let Some(path) = path else {
            return (None, None, format!("{method} (another origin)"));
        };
        let (route, name) = match self.routes {
            Routes::Closed(routes) => match template_of(routes, method, &path) {
                Some(route) => (Some(route), format!("{method} {}", route.path)),
                None => (None, format!("{method} (off the connector's list)")),
            },
            Routes::Words(words) => {
                let segments = path.split('/').map(|segment| match segment {
                    "" => "",
                    _ => words.iter().find(|word| **word == segment).unwrap_or(&"{}"),
                });
                (
                    None,
                    format!("{method} {}", segments.collect::<Vec<_>>().join("/")),
                )
            }
        };
        (Some(path), route, name)
    }

    /// Holds bytes for an upload, and names them as a connector is given them.
    pub fn hold(&self, content: &[u8]) -> Blob {
        let mut state = self.state();
        let id = format!("kit{}", state.blobs.len());
        let held = Bytes::copy_from_slice(content);
        state.blobs.insert(id.clone(), held);
        Blob {
            id,
            size: content.len() as u64,
        }
    }

    /// Hands a `200` over as a `201` and back, from now on or no longer.
    pub fn shift_successes(&self, shifted: bool) {
        self.state().shifted = shifted;
    }

    /// Where the next request will be, for [`Traffic::since`].
    pub fn mark(&self) -> usize {
        self.state().exchanges.len()
    }

    /// What was asked from a mark on.
    pub fn since(&self, mark: usize) -> Vec<Exchange> {
        self.state().exchanges[mark..].to_vec()
    }

    /// The headers the forge announced a route's end with.
    pub fn announced(&self) -> BTreeSet<Announced> {
        self.state().announced.clone()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|held| held.into_inner())
    }
}

/// What an answer announces of its route.
fn announced(route: &str, headers: &HeaderMap) -> Vec<Announced> {
    let of = |header| {
        let value = headers.get(header)?;
        Some(Announced {
            route: route.to_string(),
            header,
            value: value.to_str().ok().and_then(date).unwrap_or_else(|| {
                // What a header holds is the forge's own text: only a date is shown.
                "no date in it".to_string()
            }),
        })
    };
    ["deprecation", "sunset"]
        .into_iter()
        .filter_map(of)
        .collect()
}

/// The date a `Deprecation` or a `Sunset` gives: a structured field's `@` and seconds
/// (RFC 9745), or an HTTP date.
fn date(value: &str) -> Option<String> {
    let value = value.trim();
    let at = match value.strip_prefix('@') {
        Some(seconds) => Timestamp::from_second(seconds.parse().ok()?).ok()?,
        None => {
            let parsed = jiff::fmt::rfc2822::DateTimeParser::new().parse_timestamp(value);
            parsed.ok()?
        }
    };
    Some(at.strftime("%Y-%m-%d").to_string())
}

#[cfg(test)]
mod tests {
    use strait_sdk::pins::Routes;

    use super::*;

    /// A forge that fails, behind a transport that keeps a server error to itself as the
    /// engine's does (PROTO-25).
    fn failing() -> HttpService {
        BoxCloneSyncService::new(tower::service_fn(|request: Request<Bytes>| async move {
            if request.extensions().get::<ServerErrors>().is_none() {
                return Err(TransportError::Unavailable);
            }
            let mut answer = Response::new(Bytes::new());
            *answer.status_mut() = StatusCode::BAD_GATEWAY;
            Ok(answer)
        }))
    }

    async fn asked(pinned: Option<StatusCode>) -> (u16, Result<StatusCode, TransportError>) {
        let traffic = Traffic::new(Routes::Closed(&[]), []);
        let mut request = Request::new(Bytes::new());
        *request.uri_mut() = "https://forge.example/api/repos".parse().unwrap();
        if let Some(pinned) = pinned {
            let pinned = RefusedBody(vec![pinned].into());
            request.extensions_mut().insert(pinned);
        }
        let answered = traffic.record(failing()).oneshot(request).await;
        let status = traffic.since(0)[0].status;
        (status, answered.map(|answer| answer.status()))
    }

    #[tokio::test]
    async fn a_server_errors_status_is_kept_and_the_connector_gets_none() {
        let kept = asked(None).await;
        assert_eq!(kept, (502, Err(TransportError::Unavailable)));
    }

    #[tokio::test]
    async fn a_server_error_the_request_pins_is_the_connectors() {
        let pinned = StatusCode::BAD_GATEWAY;
        assert_eq!(asked(Some(pinned)).await, (502, Ok(pinned)));
        let other = StatusCode::INTERNAL_SERVER_ERROR;
        let kept = asked(Some(other)).await;
        assert_eq!(kept, (502, Err(TransportError::Unavailable)));
    }
}
