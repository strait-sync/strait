// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Forgejo endpoints Strait calls, from a closed list of route templates (FJ-41).
//!
//! A personal destination's token reaches its owner's whole account, so what the connector
//! can do with it holds by construction: every API request is built from a [`Route`], and
//! every route is one of [`ROUTES`]. Under `/user`, the list holds exactly `GET /user` and
//! `POST /user/repos`, for any credential: never the account's settings, keys, emails,
//! applications or hooks (ADR 0017). Every value from a source goes into its own path
//! segment (FJ-2).

use bytes::Bytes;
use http::{Method, Request};
use strait_sdk::protocol::RepositoryPath;
use strait_sdk::request::url_with_segments;
use url::Url;

use crate::API;

/// A route template: a method and a path under the API root, `{name}` standing for one
/// segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Template {
    pub method: &'static str,
    pub path: &'static str,
}

const fn template(method: &'static str, path: &'static str) -> Template {
    Template { method, path }
}

const CURRENT_USER: Template = template("GET", "/user");
const CREATE_USER_REPOSITORY: Template = template("POST", "/user/repos");
const USER: Template = template("GET", "/users/{username}");
const ORGANIZATION: Template = template("GET", "/orgs/{org}");
const CREATE_ORGANIZATION_REPOSITORY: Template = template("POST", "/orgs/{org}/repos");
const EDIT_REPOSITORY: Template = template("PATCH", "/repos/{owner}/{repo}");

/// Every route the connector can build, and nothing else (FJ-41).
pub const ROUTES: [Template; 6] = [
    CURRENT_USER,
    CREATE_USER_REPOSITORY,
    USER,
    ORGANIZATION,
    CREATE_ORGANIZATION_REPOSITORY,
    EDIT_REPOSITORY,
];

/// The template on the list a request's method and path, under the API root, match.
pub fn route_of(method: &str, path: &str) -> Option<Template> {
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    ROUTES.into_iter().find(|route| {
        let pattern: Vec<&str> = route.path.trim_start_matches('/').split('/').collect();
        route.method == method
            && pattern.len() == segments.len()
            && pattern.iter().zip(&segments).all(|(pattern, segment)| {
                if pattern.starts_with('{') {
                    !segment.is_empty()
                } else {
                    pattern == segment
                }
            })
    })
}

/// One request the connector makes, by its route on the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Route<'a> {
    /// `GET /user`: the token's own account.
    CurrentUser,
    /// `POST /user/repos`: a repository in the token's own namespace.
    CreateUserRepository,
    /// `GET /users/{username}`.
    User(&'a str),
    /// `GET /orgs/{org}`.
    Organization(&'a str),
    /// `POST /orgs/{org}/repos`.
    CreateOrganizationRepository(&'a str),
    /// `PATCH /repos/{owner}/{repo}`.
    EditRepository(&'a RepositoryPath),
}

impl Route<'_> {
    pub(crate) fn template(&self) -> Template {
        match self {
            Route::CurrentUser => CURRENT_USER,
            Route::CreateUserRepository => CREATE_USER_REPOSITORY,
            Route::User(_) => USER,
            Route::Organization(_) => ORGANIZATION,
            Route::CreateOrganizationRepository(_) => CREATE_ORGANIZATION_REPOSITORY,
            Route::EditRepository(_) => EDIT_REPOSITORY,
        }
    }

    /// The path's segments under the API root.
    fn segments(&self) -> Vec<&str> {
        match self {
            Route::CurrentUser => vec!["user"],
            Route::CreateUserRepository => vec!["user", "repos"],
            Route::User(username) => vec!["users", username],
            Route::Organization(org) => vec!["orgs", org],
            Route::CreateOrganizationRepository(org) => vec!["orgs", org, "repos"],
            Route::EditRepository(repository) => {
                vec!["repos", repository.owner.as_str(), &repository.name]
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Endpoints {
    api: Url,
    web: Url,
}

impl Endpoints {
    pub(crate) fn for_instance(url: &Url) -> Self {
        Endpoints {
            api: url_with_segments(url, ["api", "v1", ""]),
            web: url_with_segments(url, [""]),
        }
    }

    /// A route's URL.
    pub(crate) fn url(&self, route: &Route<'_>) -> Url {
        url_with_segments(&self.api, route.segments())
    }

    /// The API request for a route, in the API bucket, with a JSON body if it has one.
    pub(crate) fn request(&self, route: &Route<'_>, body: Option<Vec<u8>>) -> Request<Bytes> {
        let method = Method::from_bytes(route.template().method.as_bytes())
            .expect("the route list holds valid methods");
        let mut builder = Request::builder()
            .method(method)
            .uri(self.url(route).as_str())
            .header(http::header::ACCEPT, "application/json");
        if body.is_some() {
            builder = builder.header(http::header::CONTENT_TYPE, "application/json");
        }
        let mut request = builder
            .body(Bytes::from(body.unwrap_or_default()))
            .expect("a valid request");
        request.extensions_mut().insert(API);
        request
    }

    pub(crate) fn git_remote(&self, repository: &RepositoryPath) -> Url {
        url_with_segments(
            &self.web,
            [
                repository.owner.as_str(),
                &format!("{}.git", repository.name),
            ],
        )
    }
}
