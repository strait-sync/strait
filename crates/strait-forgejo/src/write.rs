// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Writing replica objects: the calls each item takes.

use bytes::Bytes;
use forgejo_api::structs::{CreateRepoOption, EditRepoOption, ObjectFormatName, Repository};
use http::{Method, Request};
use serde::Serialize;
use serde_json::json;
use strait_sdk::model::ObjectFormat;
use strait_sdk::protocol::{
    Action, Outcome, ReplicaKey, ReplicaObject, ReplicaRepository, ReplicaSettings, RepositoryPath,
    WriteItem, Written,
};
use strait_sdk::transport::{HttpService, send};
use url::Url;

use crate::API;
use crate::endpoints::Endpoints;
use crate::outcome;

pub(crate) async fn item(
    transport: &HttpService,
    endpoints: &Endpoints,
    item: WriteItem,
) -> Result<Written, Outcome> {
    match (item.action, item.object, item.replica) {
        (Action::Create, ReplicaObject::Repository(repository), None) => {
            create_repository(transport, endpoints, repository).await
        }
        (Action::Update, ReplicaObject::ReplicaSettings(settings), Some(replica)) => {
            write_settings(transport, endpoints, &replica.path, settings).await?;
            Ok(Written { key: replica })
        }
        _ => Err(Outcome::ProtocolError {
            detail: "a write item the Forgejo connector doesn't take".into(),
        }),
    }
}

/// Creates an organization repository through REST, never `POST /repos/migrate`: empty,
/// with the source's object format (FJ-14).
pub(crate) fn create_repository_request(
    endpoints: &Endpoints,
    repository: &ReplicaRepository,
) -> Request<Bytes> {
    let option = CreateRepoOption {
        auto_init: Some(false),
        default_branch: repository.default_branch.clone(),
        description: None,
        gitignores: None,
        issue_labels: None,
        license: None,
        name: repository.name.clone(),
        object_format_name: Some(match repository.object_format {
            ObjectFormat::Sha1 => ObjectFormatName::Sha1,
            ObjectFormat::Sha256 => ObjectFormatName::Sha256,
        }),
        private: Some(repository.private),
        readme: None,
        template: Some(false),
        trust_model: None,
    };
    json_request(
        Method::POST,
        endpoints.organization_repositories(&repository.organization),
        &option,
    )
}

/// The replica settings on Forgejo: Actions, packages, the wiki and pull requests off, and
/// the website field as signposting. No branch protection, which would refuse Strait's
/// own force pushes (FJ-15).
pub(crate) fn settings_request(
    endpoints: &Endpoints,
    replica: &RepositoryPath,
    settings: &ReplicaSettings,
) -> Request<Bytes> {
    let mut option = json!({});
    if settings.features_off {
        for feature in [
            "has_actions",
            "has_packages",
            "has_wiki",
            "has_pull_requests",
        ] {
            option[feature] = json!(false);
        }
    }
    if let Some(signpost) = &settings.signpost {
        option["website"] = json!(signpost.as_str());
    }
    let option: EditRepoOption =
        serde_json::from_value(option).expect("every field of EditRepoOption is optional");
    json_request(Method::PATCH, endpoints.repository(replica), &option)
}

async fn create_repository(
    transport: &HttpService,
    endpoints: &Endpoints,
    repository: ReplicaRepository,
) -> Result<Written, Outcome> {
    let request = create_repository_request(endpoints, &repository);
    let created: Repository = decode(call(transport, request).await?)?;
    let id = created.id.ok_or_else(|| missing("id"))?;
    let name = created.name.ok_or_else(|| missing("name"))?;
    let owner = created
        .owner
        .and_then(|owner| owner.login)
        .unwrap_or(repository.organization);
    Ok(Written {
        key: ReplicaKey {
            key: id.to_string(),
            path: RepositoryPath { owner, name },
        },
    })
}

async fn write_settings(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: &RepositoryPath,
    settings: ReplicaSettings,
) -> Result<(), Outcome> {
    let request = settings_request(endpoints, replica, &settings);
    let _: Repository = decode(call(transport, request).await?)?;
    Ok(())
}

fn json_request(method: Method, url: Url, body: &impl Serialize) -> Request<Bytes> {
    let body = serde_json::to_vec(body).expect("forgejo-api options always serialize");
    let mut request = Request::builder()
        .method(method)
        .uri(url.as_str())
        .header(http::header::CONTENT_TYPE, "application/json")
        .header(http::header::ACCEPT, "application/json")
        .body(Bytes::from(body))
        .expect("a valid request");
    request.extensions_mut().insert(API);
    request
}

/// Sends a request; any 2xx is success.
async fn call(transport: &HttpService, request: Request<Bytes>) -> Result<Bytes, Outcome> {
    let response = send(transport, request).await?;
    if response.status().is_success() {
        Ok(response.into_body())
    } else {
        Err(outcome::from_status(response.status(), response.headers()))
    }
}

fn decode<T: serde::de::DeserializeOwned>(body: Bytes) -> Result<T, Outcome> {
    serde_json::from_slice(&body).map_err(|error| Outcome::ProtocolError {
        // Where, never serde's message, which quotes the forge's values (ADR 0016).
        detail: format!(
            "a Forgejo response doesn't decode ({:?} at line {}, column {})",
            error.classify(),
            error.line(),
            error.column()
        ),
    })
}

fn missing(field: &str) -> Outcome {
    Outcome::ProtocolError {
        detail: format!("a Forgejo repository without its {field}"),
    }
}
