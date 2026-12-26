// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a replica holds, listed to its last page: what carries a copy (FJ-34), and the keys of
//! a kind (FJ-39).

use std::collections::BTreeSet;

use serde::de::DeserializeOwned;
use strait_sdk::protocol::{Outcome, ReplicaKey};
use strait_sdk::request::with_query;
use strait_sdk::transport::HttpService;

use crate::endpoints::{Endpoints, Route};
use crate::read::not_found_or_no_access;
use crate::write::index;
use crate::{call, decode};

/// How many objects a page is asked for: Forgejo's own default maximum. An instance may set a
/// lower one, which it cuts a page to without a word.
const PAGE_SIZE: u64 = 50;

/// Hands `each` every object `route` lists of a replica, with its id, once each. A listing cut
/// off is its outcome, never a shorter one; its `404` is never `not_found`, which would tell
/// the engine that a copy is gone.
pub(crate) async fn each<T: DeserializeOwned>(
    (transport, endpoints): (&HttpService, &Endpoints),
    replica: &ReplicaKey,
    (route, query): (Route<'_>, &[(&str, &str)]),
    id: impl Fn(&T) -> Option<i64>,
    mut each: impl FnMut(u64, T) -> Result<(), Outcome>,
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
        let objects: Vec<T> = match call(transport, request).await {
            Err(Outcome::NotFound) => {
                return Err(
                    match not_found_or_no_access(transport, endpoints, replica).await {
                        Outcome::NotFound => Outcome::refused("a listing of what a replica holds"),
                        outcome => outcome,
                    },
                );
            }
            listed => decode(listed?)?,
        };
        // A short page may be the instance's own maximum, so only one with nothing new is the
        // last.
        let mut last = true;
        for object in objects {
            let key = index(id(&object), "id")?;
            if seen.insert(key) {
                last = false;
                each(key, object)?;
            }
        }
        if last {
            break;
        }
    }
    Ok(())
}
