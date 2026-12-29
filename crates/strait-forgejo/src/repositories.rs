// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Repositories as replicas: creating one, its settings, and updating its fields.

use bytes::Bytes;
use forgejo_api::structs::{
    CreateRepoOption, EditRepoOption, ObjectFormatName, RepoTopicOptions, Repository,
};
use http::Request;
use serde_json::json;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{ObjectFormat, Visibility};
use strait_sdk::protocol::{
    NamespaceKind, Outcome, ReplicaKey, ReplicaRepository, ReplicaSettings, RepositoryPath, Written,
};
use strait_sdk::transport::{HttpService, TransportError, send};

use crate::endpoints::{Endpoints, Route};
use crate::write::json_request;
use crate::{call, decode, missing, outcome};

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
/// own force pushes (FJ-15). LFS off asks for nothing: Forgejo's LFS server is the
/// instance's, with no per-repository switch (ENG-67, GIT-24).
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
    let response = match send(transport, request).await {
        // Forgejo 17 checks the limit before anything else of a create, and says no more than a
        // `500` of it: with an instance that answers, it is probably that (FJ-42).
        Err(TransportError::FailedAlone) => return Err(Outcome::NamespaceFull),
        answered => answered?,
    };
    let status = response.status();
    if outcome::namespace_full(status, response.body()) {
        return Err(Outcome::NamespaceFull);
    }
    if !status.is_success() {
        return Err(outcome::from_response(
            status,
            response.headers(),
            response.body(),
        ));
    }
    let created: Repository = decode(response.into_body())?;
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
        url: None,
        fingerprint: None,
        failed_escapes: Vec::new(),
    })
}

/// Sets the replica's fields the mask names (FJ-9, FJ-17, FJ-18, FJ-19). The replica is
/// found by its id first, so that a repository that took its path is never written
/// (ENG-32); a rename then comes first ([`rename`]); then one edit of its visibility,
/// whether it is archived, its description and its default branch; then its topics, all
/// of them. A default branch the answer doesn't hold, which Forgejo ignores without a
/// word when the replica lacks the branch, is degraded.
///
/// An instance with `FORCE_PRIVATE` answers a widening `422`, and Forgejo answers no other
/// `422` to an edit that only widens: the replica stays private, which is fail-closed, and
/// its visibility is reported dropped. A widening read back as private is the same loss,
/// and a narrowing read back as public too. An answer for another repository than the
/// replica, which took its path meanwhile, is `not_found`. A description over
/// [`DESCRIPTION_LIMIT`] is cut, and a topic Forgejo refuses left out, each degraded.
pub(crate) async fn update(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    repository: ReplicaRepository,
    mask: &[String],
) -> Result<Written, Outcome> {
    let mask = FieldMask::new(mask);
    let replica = if mask.has("name") {
        rename(transport, endpoints, replica, &repository.name).await?
    } else {
        locate(transport, endpoints, replica).await?
    };
    let mut degraded = Vec::new();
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
    if mask.has("description") {
        let description = repository.description.as_deref().unwrap_or_default();
        let cut: String = description.chars().take(DESCRIPTION_LIMIT).collect();
        if cut.len() != description.len() {
            degraded.push("description".to_string());
        }
        option["description"] = json!(cut);
    }
    if mask.has("default_branch")
        && let Some(branch) = &repository.default_branch
    {
        option["default_branch"] = json!(branch);
    }
    let dropped = if option.as_object().is_some_and(|fields| !fields.is_empty()) {
        let edit = Edit {
            replica: &replica,
            repository: &repository,
            mask,
            option,
        };
        edit.send(transport, endpoints, &mut degraded).await?
    } else {
        Vec::new()
    };
    if mask.has("topics") {
        let topics = topics(&repository.topics);
        if topics != repository.topics {
            degraded.push("topics".to_string());
        }
        let option = RepoTopicOptions {
            topics: Some(topics),
        };
        let request = json_request(endpoints, &Route::ReplaceTopics(&replica.path), &option);
        // The edit before it landed: only the topics were refused.
        match call(transport, request).await {
            Ok(_) => {}
            Err(Outcome::Validation { .. }) => {
                return Err(Outcome::Validation {
                    field: Some("topics".into()),
                });
            }
            Err(outcome) => return Err(outcome),
        }
    }
    Ok(Written {
        dropped,
        unfinished: None,
        key: replica,
        degraded,
        copy: None,
        url: None,
        fingerprint: None,
        failed_escapes: Vec::new(),
    })
}

/// The longest description Forgejo takes, in characters.
pub(crate) const DESCRIPTION_LIMIT: usize = 2048;

/// The longest topic Forgejo takes, and how many a repository holds.
pub(crate) const TOPIC_LIMIT: usize = 35;
const TOPICS_PER_REPOSITORY: usize = 25;

/// The topics Forgejo keeps of `topics`, as it validates them: trimmed and lowercased,
/// starting with a letter or a digit, then letters, digits, `-` and `.`, at most
/// [`TOPIC_LIMIT`] characters, each once, and no more than [`TOPICS_PER_REPOSITORY`]. It
/// refuses the whole list otherwise; the connector leaves out the ones it would refuse.
fn topics(topics: &[String]) -> Vec<String> {
    let mut kept: Vec<String> = Vec::new();
    for topic in topics {
        let topic = topic.trim().to_lowercase();
        let valid = topic.len() <= TOPIC_LIMIT
            && topic
                .chars()
                .next()
                .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
            && topic
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.');
        if valid && !kept.contains(&topic) {
            kept.push(topic);
        }
    }
    kept.truncate(TOPICS_PER_REPOSITORY);
    kept
}

/// One edit of the replica, at its path: the fields of `option`, as `mask` names them.
struct Edit<'a> {
    replica: &'a ReplicaKey,
    repository: &'a ReplicaRepository,
    mask: FieldMask<'a>,
    option: serde_json::Value,
}

impl Edit<'_> {
    /// Sends the edit. Returns the fields Forgejo dropped, and adds to `degraded` a
    /// default branch it didn't set.
    async fn send(
        self,
        transport: &HttpService,
        endpoints: &Endpoints,
        degraded: &mut Vec<String>,
    ) -> Result<Vec<String>, Outcome> {
        let Edit {
            replica,
            repository,
            mask,
            option,
        } = self;
        let option: EditRepoOption =
            serde_json::from_value(option).expect("every field of EditRepoOption is optional");
        let widens_alone = repository.visibility == Visibility::Public
            && mask.has("visibility")
            && !mask.has("archived");
        let request = json_request(endpoints, &Route::EditRepository(&replica.path), &option);
        match call(transport, request).await {
            Ok(body) => {
                let edited: Repository = decode(body)?;
                expect_replica(&edited, replica)?;
                if let Some(branch) = &option.default_branch
                    && edited.default_branch.as_ref() != Some(branch)
                {
                    degraded.push("default_branch".to_string());
                }
                if mask.has("visibility") {
                    let private = edited.private.ok_or_else(|| missing("private"))?;
                    Ok(kept_other(repository, private))
                } else {
                    Ok(Vec::new())
                }
            }
            Err(Outcome::Validation { field: None }) if widens_alone => {
                Ok(vec!["visibility".to_string()])
            }
            Err(outcome) => Err(outcome),
        }
    }
}

/// The replica, found by its id at its path now (ENG-32).
async fn locate(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
) -> Result<ReplicaKey, Outcome> {
    let by_id = endpoints.request(&Route::RepositoryById(&replica.key), None);
    let path = path_of(&decode(call(transport, by_id).await?)?)?;
    Ok(ReplicaKey {
        key: replica.key,
        path,
    })
}

/// Refuses an edit's answer for another repository than the replica, which took its path
/// between its lookup and the edit: it is never taken for it, but `not_found` (ENG-32).
fn expect_replica(edited: &Repository, replica: &ReplicaKey) -> Result<(), Outcome> {
    if edited.id.ok_or_else(|| missing("id"))?.to_string() == replica.key {
        Ok(())
    } else {
        Err(Outcome::NotFound)
    }
}

/// Deletes the replica, found by its id at its path now (CLI-22): one gone already is
/// `not_found`, and a path it isn't at is never deleted. Forgejo lets only an Owner of
/// the organization delete a repository there, and answers anyone else `403`, `refused`.
pub(crate) async fn delete(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
) -> Result<Written, Outcome> {
    let key = locate(transport, endpoints, replica).await?;
    let request = endpoints.request(&Route::DeleteRepository(&key.path), None);
    call(transport, request).await?;
    Ok(Written {
        dropped: Vec::new(),
        unfinished: None,
        key,
        degraded: Vec::new(),
        copy: None,
        url: None,
        fingerprint: None,
        failed_escapes: Vec::new(),
    })
}

/// Renames the replica to `name` by its id (FJ-17): it is found at its path now, so a
/// replayed rename finds it renamed already, and the key returned carries its new path.
/// Forgejo answers a name another repository holds as it answers one it refuses, `422`,
/// so that path is read first: another repository there is `path_taken`. Forgejo keeps a
/// redirect from the old path for the web, the API and Git over HTTP, not for SSH.
async fn rename(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    name: &str,
) -> Result<ReplicaKey, Outcome> {
    let replica = locate(transport, endpoints, replica).await?;
    let current = replica.path.clone();
    if current.name == name {
        return Ok(replica);
    }
    let new_path = RepositoryPath {
        owner: current.owner.clone(),
        name: name.to_string(),
    };
    let at_new_path = endpoints.request(&Route::Repository(&new_path), None);
    match call(transport, at_new_path).await {
        // Another repository holds the name. The replica itself may, by a name that
        // differs only in case; and an answer under another name came through the
        // redirect a rename left, which a rename onto that name takes over.
        Ok(body) => {
            let held: Repository = decode(body)?;
            let other = held.id.ok_or_else(|| missing("id"))?.to_string() != replica.key;
            let holds = held
                .name
                .as_deref()
                .is_some_and(|held| held.eq_ignore_ascii_case(name));
            if other && holds {
                return Err(Outcome::PathTaken);
            }
        }
        Err(Outcome::NotFound) => {}
        Err(outcome) => return Err(outcome),
    }
    let option: EditRepoOption = serde_json::from_value(json!({ "name": name }))
        .expect("every field of EditRepoOption is optional");
    let request = json_request(endpoints, &Route::EditRepository(&current), &option);
    let renamed: Repository = match call(transport, request).await {
        Ok(body) => decode(body)?,
        Err(Outcome::Validation { .. }) => {
            return Err(Outcome::Validation {
                field: Some("name".into()),
            });
        }
        Err(outcome) => return Err(outcome),
    };
    expect_replica(&renamed, &replica)?;
    Ok(ReplicaKey {
        key: replica.key,
        path: path_of(&renamed)?,
    })
}

/// A repository's path, as Forgejo answers it.
pub(crate) fn path_of(repository: &Repository) -> Result<RepositoryPath, Outcome> {
    let owner = repository.owner.as_ref();
    Ok(RepositoryPath {
        owner: owner
            .and_then(|owner| owner.login.clone())
            .ok_or_else(|| missing("owner"))?,
        name: repository.name.clone().ok_or_else(|| missing("name"))?,
    })
}

/// The longest repository name Forgejo takes, in characters.
const NAME_LIMIT: usize = 100;

/// The suffixes Forgejo reserves for a repository's wiki and feeds, and its Git path,
/// compared without case.
pub(crate) const RESERVED_SUFFIXES: [&str; 4] = [".git", ".wiki", ".rss", ".atom"];

/// The path a source repository named `name` takes on Forgejo, by the rule the kit pins
/// (FJ-16): each run of characters other than ASCII letters, digits, `_`, `-` and `.`
/// becomes one `-`; the `.` of a reserved suffix becomes a `-`; a name over
/// [`NAME_LIMIT`] is cut to it, and its suffix checked again. A name with nothing left, or
/// one Forgejo reserves whole (`.`, `..`, `-`), has no path. The engine checks that a
/// derived path takes no other source repository's name (ENG-66).
pub(crate) fn derive_path(name: &str) -> Result<String, Outcome> {
    let mut derived = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
            derived.push(c);
        } else if !derived.ends_with('-') {
            derived.push('-');
        }
    }
    let derived = clear_suffix(derived);
    let derived = clear_suffix(derived.chars().take(NAME_LIMIT).collect());
    if derived.is_empty() || matches!(derived.as_str(), "." | ".." | "-") {
        return Err(Outcome::Validation {
            field: Some("name".into()),
        });
    }
    Ok(derived)
}

/// `name` with the `.` of a reserved suffix turned into a `-`.
fn clear_suffix(mut name: String) -> String {
    let lower = name.to_ascii_lowercase();
    if let Some(suffix) = RESERVED_SUFFIXES
        .iter()
        .find(|suffix| lower.ends_with(*suffix))
    {
        let dot = name.len() - suffix.len();
        name.replace_range(dot..=dot, "-");
    }
    name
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

/// Writes the replica's settings (FJ-15, ENG-67) where its id is: it is found by its id
/// first, as for every write of the repository itself, so that they never land on another
/// repository that took the path it was recorded at. The key written carries its path now.
pub(crate) async fn write_settings(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    settings: ReplicaSettings,
) -> Result<Written, Outcome> {
    let replica = locate(transport, endpoints, replica).await?;
    let request = settings_request(endpoints, &replica.path, &settings);
    let edited: Repository = decode(call(transport, request).await?)?;
    expect_replica(&edited, &replica)?;
    Ok(Written {
        dropped: Vec::new(),
        unfinished: None,
        key: ReplicaKey {
            key: replica.key,
            path: path_of(&edited)?,
        },
        degraded: Vec::new(),
        copy: None,
        url: None,
        fingerprint: None,
        failed_escapes: Vec::new(),
    })
}
