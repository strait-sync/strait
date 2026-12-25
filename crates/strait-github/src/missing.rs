// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What became of an issue, or of a comment, that no longer answers at its old URL (GH-22, ADR
//! 0008).
//!
//! GitHub redirects the URL of an issue transferred to another repository to its successor,
//! and that of one converted to a discussion to the discussion, which Strait doesn't sync. It
//! answers `404` or `410` for any other, one transferred out of the credential's reach among
//! them, and for every issue of a repository it can't read or whose issues are turned off,
//! which still holds them: the repository is read before a deletion is reported.

use serde::Deserialize;
use strait_sdk::model::Origin;
use strait_sdk::protocol::{Outcome, RepositoryPath, Successor};
use strait_sdk::request::url_with_segments;
use url::Url;

use crate::client::Client;
use crate::endpoints::Endpoints;
use crate::rest;

/// Whether a redirect leads to a discussion's page, on the site or on the API: it ends with
/// `discussions/{number}`, where a repository may have that name too.
pub(crate) fn is_discussion(url: &Url) -> bool {
    let mut segments = url.path_segments().into_iter().flatten().rev();
    let number = segments.next().and_then(|last| last.parse::<u64>().ok());
    number.is_some() && segments.next() == Some("discussions")
}

/// `moved`, naming as the successor the issue the old URL redirected to: `id`, the `number`
/// of the repository at `repository`, an API URL.
pub(crate) async fn moved(client: &Client, (id, number): (u64, u64), repository: &str) -> Outcome {
    let read = rest::get(client, repository).await;
    let there: Result<RestRepository, _> = read.and_then(|answer| rest::decode(&answer.body));
    match there {
        Ok(there) => Outcome::Moved {
            successor: Box::new(Successor {
                key: id.to_string(),
                repository: there.id.to_string(),
                path: RepositoryPath {
                    owner: there.owner.login,
                    name: there.name,
                },
                number,
            }),
        },
        // The issue isn't gone, and where it is isn't known.
        Err(Outcome::NotFound | Outcome::NoAccess) => Outcome::Incomplete {
            reason: "the repository the issue was transferred to doesn't read".into(),
            fields: Vec::new(),
        },
        Err(outcome) => outcome,
    }
}

/// `not_found` for an issue or a comment gone from `repository`, last known at `path`, once the
/// repository reads there with its issues on; `no_access` otherwise, which is no deletion.
pub(crate) async fn gone(
    client: &Client,
    endpoints: &Endpoints,
    repository: &Origin,
    path: &RepositoryPath,
) -> Outcome {
    let url = url_with_segments(&endpoints.api, ["repos", &path.owner, &path.name]);
    let read = rest::get(client, url.as_str()).await;
    let found: Result<RestRepository, _> = read.and_then(|answer| rest::decode(&answer.body));
    match found {
        Ok(found) if found.id.to_string() == repository.key && found.has_issues => {
            Outcome::NotFound
        }
        Ok(_) | Err(Outcome::NotFound | Outcome::NoAccess) => Outcome::NoAccess,
        Err(outcome) => outcome,
    }
}

/// What a confirmation reads of a repository.
#[derive(Deserialize)]
struct RestRepository {
    id: u64,
    name: String,
    owner: RestOwner,
    has_issues: bool,
}

#[derive(Deserialize)]
struct RestOwner {
    login: String,
}
