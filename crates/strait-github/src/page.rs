// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! How many objects a GraphQL call asks for, which follows how long the calls take: the
//! sweep's repositories a page (GH-11), and the issues of a relation read and of a listing of
//! keys (ADR 0008).

use std::time::Duration;

use bytes::Bytes;
use http::Request;
use jiff::Timestamp;
use strait_sdk::protocol::Outcome;
use strait_sdk::transport::Held;
use tokio::time::Instant;

use crate::client::Client;
use crate::graphql;

/// How long a call should take at most: one under half of it grows the page, and a `5xx`
/// that took at least this long is a timeout (GH-11, ADR 0008).
const AIM: Duration = Duration::from_secs(5);

/// The objects a call asks for. It halves after a timeout, and doubles back towards the
/// most a call may ask for after one that took under half the 5-second aim (GH-11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PageSize {
    size: u32,
    most: u32,
}

impl PageSize {
    /// The most objects a call may ask for.
    pub(crate) fn full(most: u32) -> Self {
        PageSize { size: most, most }
    }

    /// A page size an earlier call left, within 1 to `most`.
    pub(crate) fn resumed(size: u32, most: u32) -> Self {
        PageSize {
            size: size.clamp(1, most),
            most,
        }
    }

    pub(crate) fn get(self) -> u32 {
        self.size
    }

    /// A call at this size timed out: the next asks for half, and never for none.
    pub(crate) fn timed_out(&mut self) {
        self.size = (self.size / 2).max(1);
    }

    /// A call at this size answered in `elapsed`.
    pub(crate) fn answered(&mut self, elapsed: Duration) {
        if elapsed < AIM / 2 {
            self.size = self.size.saturating_mul(2).min(self.most);
        }
    }
}

/// Sends the query `request` builds for the page size `page`, which it leaves where the
/// next call should start, and returns its body with the server's time. A timeout, a `5xx`
/// that came after at least the aim, is asked again at half the page, down to one object; a
/// `5xx` that came at once is the forge failing, never the page's size, and is the outcome
/// (GH-11). The time is the forge's alone: what the engine's pacing held the request back
/// for, a backoff after the timeout among it, is taken off.
pub(crate) async fn sized(
    client: &Client,
    page: &mut PageSize,
    mut request: impl FnMut(u32) -> Request<Bytes>,
) -> Result<(Bytes, Option<Timestamp>), Outcome> {
    loop {
        let held = Held::new();
        let mut request = request(page.get());
        request.extensions_mut().insert(held.clone());
        let sent = Instant::now();
        let answer = graphql::execute_dated(client, request).await;
        let elapsed = sent.elapsed().saturating_sub(held.get());
        match answer {
            Ok(answer) => {
                page.answered(elapsed);
                return Ok(answer);
            }
            Err(Outcome::Unavailable) if elapsed >= AIM && page.get() > 1 => {
                page.timed_out();
                tracing::debug!(
                    page = page.get(),
                    "a query timed out: asked at half the page"
                );
            }
            Err(outcome) => return Err(outcome),
        }
    }
}
