// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Writes a test has the forge refuse, for as long as it wants them refused: an object
//! whose content the forge won't take, whatever else it takes.

use std::sync::Arc;

use axum::extract::Request;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};

use super::Forge;

/// Whether a write is refused, by its method, its path and its body.
type Matches = Arc<dyn Fn(&Method, &str, &str) -> bool + Send + Sync>;

/// One refusal: what it answers, and what it refuses.
#[derive(Clone)]
pub(super) struct Refusal {
    status: StatusCode,
    matches: Matches,
}

impl Forge {
    /// Answers `status`, serving nothing, to each API write whose method, path and body
    /// `matches` picks, until [`Forge::accept_writes`]. A status no refusal gives, such as
    /// `503`, stands for an object that breaks the forge.
    pub fn refuse_writes(
        &self,
        status: u16,
        matches: impl Fn(&Method, &str, &str) -> bool + Send + Sync + 'static,
    ) {
        self.state().refusals.push(Refusal {
            status: StatusCode::from_u16(status).expect("a status"),
            matches: Arc::new(matches),
        });
    }

    /// Refuses with `409`, from now on, to create a label or a milestone under the name of
    /// another of its repository, as GitLab does and Forgejo doesn't.
    pub fn refuse_taken_names(&self) {
        self.state().unique_names = true;
    }

    /// Takes every write again.
    pub fn accept_writes(&self) {
        self.state().refusals.clear();
    }

    /// The answer to a write a test has the forge refuse, or the request to serve.
    pub(super) async fn screened(&self, request: Request) -> Result<Request, Response> {
        let refusals = self.state().refusals.clone();
        if refusals.is_empty()
            || request.method() == Method::GET
            || !request.uri().path().starts_with("/api/")
        {
            return Ok(request);
        }
        let (parts, body) = request.into_parts();
        let body = axum::body::to_bytes(body, usize::MAX)
            .await
            .map_err(|_| StatusCode::BAD_REQUEST.into_response())?;
        let text = String::from_utf8_lossy(&body);
        let refusal = refusals
            .iter()
            .find(|refusal| (refusal.matches)(&parts.method, parts.uri.path(), &text));
        match refusal {
            Some(refusal) => Err(refusal.status.into_response()),
            None => Ok(Request::from_parts(parts, body.into())),
        }
    }
}
