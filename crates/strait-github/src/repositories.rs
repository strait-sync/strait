// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A vanished repository's read (GH-23, ENG-63): the engine asks for a repository the
//! sweep no longer lists, by its id and its last path, to tell a transfer from a deletion.
//!
//! The old path is read first. GitHub answers a repository transferred or renamed away
//! with a `301` to `/repositories/<id>`, which the engine's transport may have followed
//! already: either way the repository is then read by its id, and its namespace says
//! whether it left (a transfer) or stayed (a rename). A path that answers `404`, or holds
//! another repository, is read past by the id too.
//!
//! GitHub answers a deleted repository `404`, never `410`, by name and by id alike, as it
//! answers one the credential lost; a `403` by id, such as an organization's single
//! sign-on refusing the credential, is `no_access` at once. The access check reads the namespace the repository
//! was in, `GET /users/{login}`, which answers for an organization too: readable, the
//! repository is `not_found`; unreadable, `no_access`. A namespace reads for any
//! credential, so the check tells a deletion only from a namespace gone or out of reach: a
//! repository the credential alone lost reads as deleted, which ADR 0009 records as
//! "deleted or inaccessible".

use jiff::Timestamp;
use serde::Deserialize;
use strait_sdk::model::{
    Features, ObjectFormat, ObjectKind, Origin, Repository, Snapshot, Visibility,
};
use strait_sdk::protocol::{Outcome, Read};
use strait_sdk::request::url_with_segments;

use crate::client::Client;
use crate::endpoints::Endpoints;
use crate::{outcome, rest};

pub(crate) async fn read(
    client: &Client,
    endpoints: &Endpoints,
    instance: &str,
    arguments: Read,
) -> Result<Snapshot, Outcome> {
    let key = &arguments.origin.key;
    let path = &arguments.path;
    let by_path = url_with_segments(&endpoints.api, ["repos", &path.owner, &path.name]);
    let (status, headers, answer) = rest::send(client, by_path.as_str()).await?;
    if status.is_success() {
        if let Some(repository) = the_one(&answer.body, key, instance)? {
            return Ok(Snapshot::Repository(repository));
        }
    } else if !matches!(status.as_u16(), 301 | 404) {
        return Err(outcome::from_response(status, &headers, &answer.body));
    }
    // A redirect names the repository's id, which the lookup by id follows; another
    // repository at the path, or none, leaves the id the one way left to find it.
    let by_id = url_with_segments(&endpoints.api, ["repositories", key]);
    match rest::get(client, by_id.as_str()).await {
        Ok(answer) => {
            if let Some(repository) = the_one(&answer.body, key, instance)? {
                return Ok(Snapshot::Repository(repository));
            }
        }
        // A `403` by id refuses the credential outright: lost access, never a deletion.
        Err(Outcome::NotFound) => {}
        Err(outcome) => return Err(outcome),
    }
    let owner = url_with_segments(&endpoints.api, ["users", &path.owner]);
    match rest::get(client, owner.as_str()).await {
        Ok(_) => Err(Outcome::NotFound),
        Err(Outcome::NotFound | Outcome::NoAccess) => Err(Outcome::NoAccess),
        Err(outcome) => Err(outcome),
    }
}

/// The repository an answer holds, if it is the one whose id is `key`.
fn the_one(body: &[u8], key: &str, instance: &str) -> Result<Option<Repository>, Outcome> {
    let found: RestRepository = rest::decode(body)?;
    if found.id.to_string() != key {
        return Ok(None);
    }
    found.into_repository(instance).map(Some)
}

/// A repository as `GET /repos/{owner}/{repo}` and `GET /repositories/{id}` answer it,
/// with the fields the model holds.
#[derive(Deserialize)]
struct RestRepository {
    id: u64,
    name: String,
    owner: RestOwner,
    private: bool,
    visibility: Option<String>,
    default_branch: Option<String>,
    archived: bool,
    #[serde(default)]
    is_template: bool,
    parent: Option<RestParent>,
    #[serde(default)]
    topics: Vec<String>,
    description: Option<String>,
    homepage: Option<String>,
    has_issues: bool,
    has_wiki: bool,
    has_projects: bool,
    #[serde(default)]
    has_discussions: bool,
    created_at: Timestamp,
}

#[derive(Deserialize)]
struct RestOwner {
    login: String,
}

#[derive(Deserialize)]
struct RestParent {
    id: u64,
}

impl RestRepository {
    fn into_repository(self, instance: &str) -> Result<Repository, Outcome> {
        let origin = |id: u64| Origin {
            instance: instance.to_string(),
            kind: ObjectKind::Repository,
            key: id.to_string(),
        };
        let visibility = match self.visibility.as_deref() {
            Some("public") => Visibility::Public,
            Some("internal") => Visibility::Internal,
            Some("private") => Visibility::Private,
            None if self.private => Visibility::Private,
            None => Visibility::Public,
            Some(_) => {
                return Err(Outcome::Incomplete {
                    reason: "a repository with an unknown visibility".into(),
                    fields: vec!["visibility".into()],
                });
            }
        };
        Ok(Repository {
            origin: origin(self.id),
            owner: self.owner.login,
            name: self.name,
            visibility,
            default_branch: self.default_branch,
            archived: self.archived,
            template: self.is_template,
            fork_of: self.parent.map(|parent| origin(parent.id)),
            topics: self.topics,
            description: self.description.filter(|text| !text.is_empty()),
            homepage: self.homepage.filter(|url| !url.is_empty()),
            features: Features {
                issues: self.has_issues,
                wiki: self.has_wiki,
                projects: self.has_projects,
                discussions: self.has_discussions,
            },
            // GitHub hosts SHA-1 repositories only.
            object_format: ObjectFormat::Sha1,
            created_at: self.created_at,
        })
    }
}
