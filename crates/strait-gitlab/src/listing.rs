// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GitLab's REST listings, read a page at a time to their end. The `gitlab` crate's endpoints
//! take no page, and what pages them stops at the first short one: GitLab takes what an account
//! can't see out of some pages after it cut them, so a short page, or an empty one, may have
//! others after it. A listing that fails on the way is its failure, never a shorter one.

use std::collections::BTreeSet;

use gitlab::api::endpoint_prelude::*;
use serde::de::DeserializeOwned;

use crate::client::Client;
use crate::outcome::Refusal;

/// The largest page GitLab answers.
const PAGE_SIZE: u64 = 100;

/// How many entries GitLab counts of a listing. Past them, what it says of a next page is of
/// those it counted.
const COUNTED: u64 = 10_000;

/// A page of a listing: `GET` its path, with its filters.
#[derive(Debug, Clone)]
pub(crate) struct Listing {
    path: String,
    query: Vec<(&'static str, String)>,
    page: u64,
    per_page: u64,
}

impl Listing {
    /// The first page of the listing at `path`, whose segments are encoded already.
    pub(crate) fn new(path: String) -> Self {
        Listing {
            path,
            query: Vec::new(),
            page: 1,
            per_page: PAGE_SIZE,
        }
    }

    pub(crate) fn with(mut self, name: &'static str, value: impl ToString) -> Self {
        self.query.push((name, value.to_string()));
        self
    }

    /// The first page alone, of its first `entries`.
    pub(crate) fn first(mut self, entries: u64) -> Self {
        self.per_page = entries;
        self
    }

    /// Every entry of the listing, once each by its `key`, up to the page that holds one `last`
    /// is true of: a listing in order goes no further than the entries asked for.
    pub(crate) async fn entries<T, K>(
        mut self,
        client: &Client,
        key: impl Fn(&T) -> K,
        last: impl Fn(&T) -> bool,
    ) -> Result<Vec<T>, Refusal>
    where
        T: DeserializeOwned,
        K: Ord,
    {
        let mut entries = Vec::new();
        let mut seen = BTreeSet::new();
        loop {
            let (held, follows) = client.page::<Vec<T>, _>(&self).await?;
            let (mut ended, mut new) = (false, false);
            for entry in held {
                ended |= last(&entry);
                if seen.insert(key(&entry)) {
                    new = true;
                    entries.push(entry);
                }
            }
            let counted = self.page * self.per_page <= COUNTED;
            ended |= match follows {
                Some(true) => false,
                Some(false) => counted || !new,
                None => !new,
            };
            if ended {
                return Ok(entries);
            }
            self.page += 1;
        }
    }
}

impl Endpoint for Listing {
    fn method(&self) -> Method {
        Method::GET
    }

    fn endpoint(&self) -> Cow<'static, str> {
        self.path.clone().into()
    }

    fn parameters(&self) -> QueryParams<'_> {
        let mut parameters = QueryParams::default();
        for (name, value) in &self.query {
            parameters.push(*name, value.as_str());
        }
        parameters
            .push("page", self.page)
            .push("per_page", self.per_page);
        parameters
    }
}
