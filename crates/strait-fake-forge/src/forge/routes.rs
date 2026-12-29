// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The forge's routes, and what every request goes through before one: recorded, then
//! answered as a test scripts it, or served. The routes of an object kind are in its module;
//! those of the forge itself, its account, limits, fields and namespaces, are here.

use axum::extract::{DefaultBodyLimit, Path as Segments, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use base64::Engine as _;

use super::{
    Answer, Disagreement, Forge, Recorded, accounts, assets, attachments, capabilities, carriers,
    comments, downloads, git, issues, keys, labels, milestones, relations, releases, rendering,
    repositories, search,
};
use crate::api;

impl Forge {
    pub(super) fn router(&self) -> Router {
        Router::new()
            .route("/api/account", get(account))
            .route("/api/limits", get(limits))
            .route("/api/fields", get(fields))
            .route("/api/users", get(accounts::list_users))
            .route("/api/users/{id}", get(accounts::get_user))
            .route("/api/namespaces/{login}", get(namespace))
            .route("/api/namespaces/{login}/role", get(role))
            .route(
                "/api/namespaces/{login}/repositories",
                get(repositories::repositories).post(repositories::create),
            )
            .route("/api/namespaces/{login}/search", get(search::search))
            .route("/api/repository-ids/{id}", get(repositories::by_id))
            .route(
                "/api/repositories/{owner}/{name}",
                get(repositories::get_repository)
                    .patch(repositories::edit)
                    .delete(repositories::delete_repository),
            )
            .route(
                "/api/repositories/{owner}/{name}/commit",
                get(search::commit),
            )
            .route(
                "/api/repositories/{owner}/{name}/permissions",
                get(capabilities::permissions),
            )
            .route(
                "/api/repositories/{owner}/{name}/issues",
                get(issues::list_issues).post(issues::create_issue),
            )
            .route(
                "/api/repositories/{owner}/{name}/rendered",
                get(rendering::render),
            )
            .route(
                "/api/repositories/{owner}/{name}/issues/{number}/rendered",
                get(rendering::issue),
            )
            .route(
                "/api/repositories/{owner}/{name}/issue-ids",
                get(issues::list_issue_ids),
            )
            .route(
                "/api/repositories/{owner}/{name}/keys",
                get(keys::list_keys),
            )
            .route(
                "/api/repositories/{owner}/{name}/issues/{number}",
                get(issues::get_issue).patch(issues::edit_issue),
            )
            .route(
                "/api/repositories/{owner}/{name}/issues/{number}/lock",
                put(issues::lock_issue).delete(issues::unlock_issue),
            )
            .route(
                "/api/repositories/{owner}/{name}/issues/{number}/comments",
                get(comments::list_comments).post(comments::create_comment),
            )
            .route(
                "/api/repositories/{owner}/{name}/comments/{id}",
                get(comments::get_comment)
                    .patch(comments::edit_comment)
                    .delete(comments::delete_comment),
            )
            .route(
                "/api/repositories/{owner}/{name}/relations",
                get(relations::list_relations),
            )
            .route(
                "/api/repositories/{owner}/{name}/relation-changes",
                get(relations::list_changes),
            )
            .route(
                "/api/repositories/{owner}/{name}/labels",
                get(labels::list_labels).post(labels::create_label),
            )
            .route(
                "/api/repositories/{owner}/{name}/labels/{id}",
                get(labels::get_label)
                    .patch(labels::edit_label)
                    .delete(labels::delete_label),
            )
            .route(
                "/api/repositories/{owner}/{name}/labels/{id}/carriers",
                get(carriers::of_label),
            )
            .route(
                "/api/repositories/{owner}/{name}/milestones",
                get(milestones::list_milestones).post(milestones::create_milestone),
            )
            .route(
                "/api/repositories/{owner}/{name}/milestones/{id}",
                get(milestones::get_milestone)
                    .patch(milestones::edit_milestone)
                    .delete(milestones::delete_milestone),
            )
            .route(
                "/api/repositories/{owner}/{name}/milestones/{id}/carriers",
                get(carriers::of_milestone),
            )
            .route(
                "/api/repositories/{owner}/{name}/releases",
                get(releases::list_releases).post(releases::create_release),
            )
            .route(
                "/api/repositories/{owner}/{name}/releases/{id}",
                get(releases::get_release)
                    .patch(releases::edit_release)
                    .delete(releases::delete_release),
            )
            .route(
                "/api/repositories/{owner}/{name}/releases/{id}/assets",
                post(assets::create_asset).layer(DefaultBodyLimit::disable()),
            )
            .route(
                "/api/repositories/{owner}/{name}/releases/{id}/assets/{asset}",
                get(assets::get_asset)
                    .patch(assets::edit_asset)
                    .delete(assets::delete_asset),
            )
            .route(
                "/api/repositories/{owner}/{name}/assets/{asset}",
                get(assets::download_asset),
            )
            .route(
                "/api/repositories/{owner}/{name}/attachments",
                get(attachments::list_on_repository)
                    .post(attachments::create_on_repository)
                    .layer(DefaultBodyLimit::disable()),
            )
            .route(
                "/api/repositories/{owner}/{name}/attachments/{id}",
                delete(attachments::delete_from_repository),
            )
            .route(
                "/api/repositories/{owner}/{name}/issues/{number}/attachments",
                get(attachments::list_on_issue)
                    .post(attachments::create_on_issue)
                    .layer(DefaultBodyLimit::disable()),
            )
            .route(
                "/api/repositories/{owner}/{name}/issues/{number}/attachments/{id}",
                get(attachments::embedded_in_issue).delete(attachments::delete_from_issue),
            )
            .route(
                "/api/repositories/{owner}/{name}/comments/{id}/attachments",
                get(attachments::list_on_comment)
                    .post(attachments::create_on_comment)
                    .layer(DefaultBodyLimit::disable()),
            )
            .route(
                "/api/repositories/{owner}/{name}/comments/{comment}/attachments/{id}",
                get(attachments::embedded_in_comment).delete(attachments::delete_from_comment),
            )
            .route(
                "/{owner}/{name}/releases/download/{tag}/{asset}",
                get(downloads::asset),
            )
            .route("/attachments/{id}", get(downloads::attachment))
            .fallback(git::git)
            .layer(middleware::from_fn_with_state(self.clone(), record))
            .with_state(self.clone())
    }
}

/// The token a request presents: a bearer, or the password of basic auth.
pub(super) fn token(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(http::header::AUTHORIZATION)?.to_str().ok()?;
    if let Some(token) = value.strip_prefix("Bearer ") {
        return Some(token.to_string());
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(value.strip_prefix("Basic ")?)
        .ok()?;
    let decoded = String::from_utf8(decoded).ok()?;
    Some(decoded.split_once(':')?.1.to_string())
}

pub(super) async fn record(State(forge): State<Forge>, request: Request, next: Next) -> Response {
    if request.uri().path().starts_with("/api/") {
        // Out of the state's lock: the hook may change the forge.
        let hook = forge.state().on_api_request.clone();
        if let Some(hook) = hook {
            hook(request.method(), request.uri().path());
        }
    }
    let recorded = Recorded {
        method: request.method().clone(),
        path: request
            .uri()
            .path_and_query()
            .map(|path| path.to_string())
            .unwrap_or_default(),
        token: token(request.headers()),
        user_agent: request
            .headers()
            .get(http::header::USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string),
        at: forge.now(),
    };
    let at = recorded.at;
    let (method, route) = (request.method().clone(), request.uri().path().to_string());
    let api = recorded.path.starts_with("/api/");
    let answer = {
        let mut state = forge.state();
        state.requests.push(recorded);
        if state.down {
            Some(Answer::Unavailable(503))
        } else if api {
            state.answers.pop_front()
        } else {
            None
        }
    };
    let revoked = api && forge.revoked(request.uri().path());
    let locked = api && forge.writes_archived(request.method(), request.uri().path());
    let refused = api
        .then(|| forge.refused(request.method(), request.uri().path()))
        .flatten();
    let mut response = match answer {
        None | Some(Answer::Serve) if revoked => unauthorized(),
        None | Some(Answer::Serve) if locked => StatusCode::LOCKED.into_response(),
        None | Some(Answer::Serve) if refused.is_some() => {
            refused.expect("a refusal, as the guard checked")
        }
        None | Some(Answer::Serve | Answer::HangAfter | Answer::UnavailableAfter(_)) => {
            let served = match forge.screened(request).await {
                Ok(request) => next.run(request).await,
                Err(refusal) => refusal,
            };
            match answer {
                Some(Answer::HangAfter) => std::future::pending().await,
                Some(Answer::UnavailableAfter(status)) => failed(status),
                _ => served,
            }
        }
        Some(Answer::Hang) => std::future::pending().await,
        Some(Answer::RateLimited { retry_after }) => (
            StatusCode::TOO_MANY_REQUESTS,
            [(http::header::RETRY_AFTER, retry_after.to_string())],
        )
            .into_response(),
        Some(Answer::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Some(Answer::Unavailable(status) | Answer::Refused(status)) => failed(status),
    };
    forge
        .state()
        .announce(method.as_str(), &route, &mut response);
    // Every answer carries the forge's time when the request arrived, by its clock, which
    // a cursor keeps in place of the local one (GH-41).
    response.headers_mut().insert(
        http::header::DATE,
        strait_sdk::date::http_date(at)
            .parse()
            .expect("an HTTP date is a header value"),
    );
    response
}

fn failed(status: u16) -> Response {
    StatusCode::from_u16(status)
        .unwrap_or(StatusCode::SERVICE_UNAVAILABLE)
        .into_response()
}

/// The repository an API path is under, `/api/repositories/{owner}/{name}…`, and whether
/// the path goes further, inside it.
pub(super) fn under_repository(path: &str) -> Option<(&str, &str, bool)> {
    let mut segments = path.trim_start_matches('/').split('/');
    let (Some("api"), Some("repositories"), Some(owner), Some(name)) = (
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
    ) else {
        return None;
    };
    Some((owner, name, segments.next().is_some()))
}

/// The account the request's token is, or `401`.
pub(super) fn authenticated(forge: &Forge, headers: &HeaderMap) -> Result<api::Account, Response> {
    forge
        .account(token(headers).as_deref())
        .ok_or_else(unauthorized)
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(http::header::WWW_AUTHENTICATE, "Basic realm=\"fake forge\"")],
    )
        .into_response()
}

async fn account(State(forge): State<Forge>, headers: HeaderMap) -> Response {
    match authenticated(&forge, &headers) {
        Ok(account) => Json(account).into_response(),
        Err(response) => response,
    }
}

async fn fields(State(forge): State<Forge>, headers: HeaderMap) -> Response {
    if let Err(response) = authenticated(&forge, &headers) {
        return response;
    }
    Json(forge.state().fields.clone()).into_response()
}

async fn limits(State(forge): State<Forge>, headers: HeaderMap) -> Response {
    if let Err(response) = authenticated(&forge, &headers) {
        return response;
    }
    Json(forge.state().limits.clone()).into_response()
}

async fn namespace(
    State(forge): State<Forge>,
    Segments(login): Segments<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authenticated(&forge, &headers) {
        return response;
    }
    match forge.state().namespace(&login) {
        Some(namespace) => Json(namespace).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn role(
    State(forge): State<Forge>,
    Segments(login): Segments<String>,
    headers: HeaderMap,
) -> Response {
    let account = match authenticated(&forge, &headers) {
        Ok(account) => account,
        Err(response) => return response,
    };
    let state = forge.state();
    let Some(namespace) = state.namespace(&login) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut role = state.role(&namespace, &account.login);
    role.owner &= !state.disagrees(Disagreement::OwnersAreHidden);
    Json(role).into_response()
}
