// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Listings read to their last page, or until they hold no more of what is asked: what carries
//! a copy (FJ-34), the keys of a kind (FJ-39), and what `find` looks through (FJ-38).

use std::collections::BTreeSet;
use std::ops::ControlFlow;

use http::HeaderMap;
use serde::de::DeserializeOwned;
use strait_sdk::protocol::{Outcome, ReplicaKey};
use strait_sdk::request::with_query;
use strait_sdk::transport::HttpService;

use crate::endpoints::{Endpoints, Route};
use crate::read::not_found_or_no_access;
use crate::write::index;
use crate::{decode, exchange};

/// How many objects a page is asked for: Forgejo's own default maximum. An instance may set a
/// lower one, which it cuts a page to without a word.
const PAGE_SIZE: u64 = 50;

/// Hands `take` every object `route` lists of a replica, with its id, once each. A listing cut
/// off is its outcome, never a shorter one; its `404` is never `not_found`, which would tell
/// the engine that a copy is gone.
pub(crate) async fn each<T: DeserializeOwned>(
    at: (&HttpService, &Endpoints),
    replica: &ReplicaKey,
    listed: (Route<'_>, &[(&str, &str)]),
    id: impl Fn(&T) -> Option<i64>,
    mut take: impl FnMut(u64, T) -> Result<(), Outcome>,
) -> Result<(), Outcome> {
    let take = |key, object| take(key, object).map(ControlFlow::Continue);
    match each_if_on(at, replica, listed, id, take).await? {
        true => Ok(()),
        false => Err(off()),
    }
}

/// The same, until `take` has enough, and whether the replica has the listing at all: with a
/// repository's issues, releases or code turned off, Forgejo answers `404` for them and not
/// for the repository.
pub(crate) async fn each_if_on<T: DeserializeOwned>(
    at: (&HttpService, &Endpoints),
    replica: &ReplicaKey,
    listed: (Route<'_>, &[(&str, &str)]),
    id: impl Fn(&T) -> Option<i64>,
    mut take: impl FnMut(u64, T) -> Result<ControlFlow<()>, Outcome>,
) -> Result<bool, Outcome> {
    let mut started = false;
    let taken = |key, object| {
        started = true;
        take(key, object)
    };
    match pages(at, listed, id, taken).await {
        Err(Outcome::NotFound) => match not_found_or_no_access(at.0, at.1, replica).await {
            Outcome::NotFound if started => Err(off()),
            Outcome::NotFound => Ok(false),
            outcome => Err(outcome),
        },
        listed => listed.map(|()| true),
    }
}

fn off() -> Outcome {
    Outcome::refused("a listing of what a replica holds")
}

/// Hands `take` every object `route` lists, with its id, once each, until it has enough. What
/// a `404` means is the caller's to say.
pub(crate) async fn pages<T: DeserializeOwned>(
    (transport, endpoints): (&HttpService, &Endpoints),
    (route, query): (Route<'_>, &[(&str, &str)]),
    id: impl Fn(&T) -> Option<i64>,
    mut take: impl FnMut(u64, T) -> Result<ControlFlow<()>, Outcome>,
) -> Result<(), Outcome> {
    let mut seen = BTreeSet::new();
    for page in 1.. {
        let mut url = endpoints.url(&route);
        for (name, value) in query {
            url = with_query(url, name, value);
        }
        url = with_query(url, "limit", &PAGE_SIZE.to_string());
        url = with_query(url, "page", &page.to_string());
        let mut request = endpoints.request(&route, None);
        *request.uri_mut() = url.as_str().parse().map_err(|_| Outcome::ProtocolError {
            detail: "a Forgejo listing's URL couldn't be built".into(),
        })?;
        let response = exchange(transport, request).await?;
        // A short page may be the instance's own maximum, so only one with nothing new is the
        // last. A namespace's repositories are cut to those the account may see once paged: one
        // with none of them says itself whether another follows.
        let mut last = !names_a_next(response.headers());
        let objects: Vec<T> = decode(response.into_body())?;
        for object in objects {
            let key = index(id(&object), "id")?;
            if seen.insert(key) {
                last = false;
                if take(key, object)?.is_break() {
                    return Ok(());
                }
            }
        }
        if last {
            break;
        }
    }
    Ok(())
}

/// Whether a page's `Link` header names a next one. Not every listing has one.
fn names_a_next(headers: &HeaderMap) -> bool {
    let links = headers.get_all(http::header::LINK).iter();
    links
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|link| link.trim_end().ends_with("rel=\"next\""))
}
