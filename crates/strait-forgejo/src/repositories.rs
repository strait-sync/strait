// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Repositories as replicas: creating one, its settings, and updating its fields.

use bytes::Bytes;
use forgejo_api::structs::{CreateRepoOption, EditRepoOption, ObjectFormatName, Repository};
use http::Request;
use serde_json::json;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{ObjectFormat, Visibility};
use strait_sdk::protocol::{
    NamespaceKind, Outcome, ReplicaKey, ReplicaRepository, ReplicaSettings, RepositoryPath, Written,
};
use strait_sdk::transport::HttpService;

use crate::endpoints::{Endpoints, Route};
use crate::write::json_request;
use crate::{call, decode, missing};

/// Creates a repository of the destination namespace through REST, never
/// `POST /repos/migrate`: empty, with the source's object format (FJ-14), private unless the
/// item asks for public, which the engine does only for a replica created at its final
/// visibility (GIT-30). A personal
/// namespace's is created through `POST /user/repos`, in the token's own namespace, which
/// the probe checked is the destination's (FJ-6).
pub(crate) fn create_repository_request(
    endpoints: &Endpoints,
    repository: &ReplicaRepository,
) -> Result<Request<Bytes>, Outcome> {
    let (Some(namespace), Some(object_format)) = (&repository.namespace, repository.object_format)
    else {
        return Err(Outcome::ProtocolError {
            detail: "a repository create names no namespace or object format".into(),
        });
    };
    let option = CreateRepoOption {
        auto_init: Some(false),
        default_branch: repository.default_branch.clone(),
        description: None,
        gitignores: None,
        issue_labels: None,
        license: None,
        name: repository.name.clone(),
        object_format_name: Some(match object_format {
            ObjectFormat::Sha1 => ObjectFormatName::Sha1,
            ObjectFormat::Sha256 => ObjectFormatName::Sha256,
        }),
        private: Some(repository.visibility != Visibility::Public),
        readme: None,
        template: Some(false),
        trust_model: None,
    };
    let route = match namespace.kind {
        NamespaceKind::Organization => Route::CreateOrganizationRepository(&namespace.login),
        NamespaceKind::User => Route::CreateUserRepository,
    };
    Ok(json_request(endpoints, &route, &option))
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

/// Creates the replica, and reads back the visibility it got: an instance with
/// `FORCE_PRIVATE` creates a public one private without a word, and its visibility is
/// reported dropped (FJ-18).
pub(crate) async fn create(
    transport: &HttpService,
    endpoints: &Endpoints,
    repository: ReplicaRepository,
) -> Result<Written, Outcome> {
    let request = create_repository_request(endpoints, &repository)?;
    let created: Repository = decode(call(transport, request).await?)?;
    let id = created.id.ok_or_else(|| missing("id"))?;
    let private = created.private.ok_or_else(|| missing("private"))?;
    let dropped = kept_other(&repository, private);
    let name = created.name.ok_or_else(|| missing("name"))?;
    let owner = created
        .owner
        .and_then(|owner| owner.login)
        .or(repository.namespace.map(|namespace| namespace.login))
        .ok_or_else(|| missing("owner"))?;
    Ok(Written {
        dropped,
        unfinished: None,
        key: ReplicaKey {
            key: id.to_string(),
            path: RepositoryPath { owner, name },
        },
        degraded: Vec::new(),
        copy: None,
        fingerprint: None,
    })
}

/// Sets the replica's visibility, or whether it is archived, as the mask names them (FJ-9,
/// FJ-18). An instance with `FORCE_PRIVATE` answers a widening `422`, and Forgejo answers
/// no other `422` to an edit that only widens: the replica stays private, which is
/// fail-closed, and its visibility is reported dropped. A widening read back as private
/// is the same loss, and a narrowing read back as public too. An answer for another
/// repository than the replica, which took its path meanwhile, is `not_found`.
pub(crate) async fn update(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    repository: ReplicaRepository,
    mask: &[String],
) -> Result<Written, Outcome> {
    let mask = FieldMask::new(mask);
    let mut option = json!({});
    if mask.has("visibility") {
        option["private"] = json!(repository.visibility != Visibility::Public);
    }
    if mask.has("archived") {
        let Some(archived) = repository.archived else {
            return Err(Outcome::Validation {
                field: Some("archived".into()),
            });
        };
        option["archived"] = json!(archived);
    }
    let option: EditRepoOption =
        serde_json::from_value(option).expect("every field of EditRepoOption is optional");
    let widens_alone = repository.visibility == Visibility::Public
        && mask.has("visibility")
        && !mask.has("archived");
    let request = json_request(endpoints, &Route::EditRepository(&replica.path), &option);
    let dropped = match call(transport, request).await {
        Ok(body) => {
            let edited: Repository = decode(body)?;
            // Another repository at the replica's path is never taken for it (ENG-32).
            if edited.id.ok_or_else(|| missing("id"))?.to_string() != replica.key {
                return Err(Outcome::NotFound);
            }
            if mask.has("visibility") {
                let private = edited.private.ok_or_else(|| missing("private"))?;
                kept_other(&repository, private)
            } else {
                Vec::new()
            }
        }
        Err(Outcome::Validation { field: None }) if widens_alone => {
            vec!["visibility".to_string()]
        }
        Err(outcome) => return Err(outcome),
    };
    Ok(Written {
        dropped,
        unfinished: None,
        key: replica,
        degraded: Vec::new(),
        copy: None,
        fingerprint: None,
    })
}

/// `visibility`, dropped, when Forgejo answered another visibility than the one asked
/// for: a public repository answered private, or a private one answered public (FJ-18).
/// An answer must state it, as a read must: one that doesn't is unreadable, and neither a
/// widening nor a narrowing is ever taken as landed on a guess.
fn kept_other(repository: &ReplicaRepository, private: bool) -> Vec<String> {
    let kept = match repository.visibility {
        Visibility::Public => private,
        Visibility::Internal | Visibility::Private => !private,
    };
    if kept {
        vec!["visibility".to_string()]
    } else {
        Vec::new()
    }
}

pub(crate) async fn write_settings(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: &RepositoryPath,
    settings: ReplicaSettings,
) -> Result<(), Outcome> {
    let request = settings_request(endpoints, replica, &settings);
    let _: Repository = decode(call(transport, request).await?)?;
    Ok(())
}
