// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Writing replica objects: the calls each item takes.

use bytes::Bytes;
use forgejo_api::structs::{CreateRepoOption, EditRepoOption, ObjectFormatName, Repository};
use http::Request;
use serde::Serialize;
use serde_json::json;
use strait_sdk::model::ObjectFormat;
use strait_sdk::protocol::{
    Action, NamespaceKind, Outcome, ReplicaKey, ReplicaObject, ReplicaRepository, ReplicaSettings,
    RepositoryPath, WriteItem, Written,
};
use strait_sdk::transport::HttpService;

use crate::endpoints::{Endpoints, Route};
use crate::{call, decode, missing};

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
            Ok(Written {
                key: replica,
                degraded: Vec::new(),
            })
        }
        _ => Err(Outcome::ProtocolError {
            detail: "a write item the Forgejo connector doesn't take".into(),
        }),
    }
}

/// Creates a repository of the destination namespace through REST, never
/// `POST /repos/migrate`: empty, with the source's object format (FJ-14). A personal
/// namespace's is created through `POST /user/repos`, in the token's own namespace, which
/// the probe checked is the destination's (FJ-6).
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
    let route = match repository.namespace.kind {
        NamespaceKind::Organization => {
            Route::CreateOrganizationRepository(&repository.namespace.login)
        }
        NamespaceKind::User => Route::CreateUserRepository,
    };
    json_request(endpoints, &route, &option)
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
    json_request(endpoints, &Route::EditRepository(replica), &option)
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
        .unwrap_or(repository.namespace.login);
    Ok(Written {
        key: ReplicaKey {
            key: id.to_string(),
            path: RepositoryPath { owner, name },
        },
        degraded: Vec::new(),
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

fn json_request(endpoints: &Endpoints, route: &Route<'_>, body: &impl Serialize) -> Request<Bytes> {
    let body = serde_json::to_vec(body).expect("forgejo-api options always serialize");
    endpoints.request(route, Some(body))
}
