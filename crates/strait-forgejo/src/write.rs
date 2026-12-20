// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Writing replica objects: the calls each item takes.

use bytes::Bytes;
use forgejo_api::structs::{
    CreateIssueOption, CreateRepoOption, EditIssueOption, EditRepoOption, Issue, IssueLabelsOption,
    IssueLockOption, ObjectFormatName, Repository, StateType,
};
use http::Request;
use serde::Serialize;
use serde_json::json;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{IssueState, LockReason, ObjectFormat, Visibility};
use strait_sdk::protocol::{
    Action, CopyKey, LOCK_SIGNPOST, NamespaceKind, Outcome, ReplicaIssue, ReplicaKey,
    ReplicaObject, ReplicaRepository, ReplicaSettings, RepositoryPath, WriteItem, Written,
};
use strait_sdk::transport::HttpService;

use crate::endpoints::{Endpoints, Route};
use crate::{call, comments, decode, labels, milestones, missing};

pub(crate) async fn item(
    transport: &HttpService,
    endpoints: &Endpoints,
    item: WriteItem,
) -> Result<Written, Outcome> {
    match (item.action, item.object, item.replica) {
        (Action::Create, ReplicaObject::Repository(repository), None) => {
            create_repository(transport, endpoints, repository).await
        }
        (Action::Update, ReplicaObject::Repository(repository), Some(replica)) => {
            update_repository(transport, endpoints, replica, repository, &item.mask).await
        }
        (Action::Update, ReplicaObject::ReplicaSettings(settings), Some(replica)) => {
            write_settings(transport, endpoints, &replica.path, settings).await?;
            Ok(Written {
                dropped: Vec::new(),
                unfinished: None,
                key: replica,
                degraded: Vec::new(),
                copy: None,
                fingerprint: None,
            })
        }
        (Action::Create, ReplicaObject::Issue(issue), Some(replica)) => {
            let mask = FieldMask::new(&item.mask);
            if !mask.has("title") {
                // Forgejo creates no issue without one.
                return Err(Outcome::Validation {
                    field: Some("title".into()),
                });
            }
            let lock = mask.has("locked") && issue.locked;
            let request = create_issue_request(endpoints, &replica.path, &issue, mask);
            let created: Issue = decode(call(transport, request).await?)?;
            let copy = CopyKey {
                key: index(created.id, "id")?.to_string(),
                number: Some(index(created.number, "number")?),
            };
            let number = copy.number.expect("just set");
            // From here the issue exists: a call that fails leaves the item unfinished, never
            // failed, so that it is never created again (ENG-83).
            let finished = async {
                if lock {
                    lock_issue(transport, endpoints, &replica.path, number, &issue).await?;
                }
                reread_issue(transport, endpoints, replica.clone(), number, &issue, mask).await
            };
            Ok(finished
                .await
                .unwrap_or_else(|outcome| unfinished(replica, copy, outcome)))
        }
        (Action::Update, ReplicaObject::Issue(issue), Some(replica)) => {
            let mask = FieldMask::new(&item.mask);
            let Some(number) = item.copy.and_then(|copy| copy.number) else {
                return Err(Outcome::ProtocolError {
                    detail: "an issue update names no copy number".into(),
                });
            };
            let request = edit_issue_request(endpoints, &replica.path, number, &issue, mask);
            let edited: Issue = decode(call(transport, request).await?)?;
            if mask.has("labels") && carried_labels(&edited)? != issue.labels {
                // An edit takes no labels: they are replaced, all of them, by id (FJ-23).
                let request = replace_labels_request(endpoints, &replica.path, number, &issue)?;
                call(transport, request).await?;
            }
            if mask.has("locked") {
                // Locked or unlocked only when it isn't already: never locked again to
                // change the reason (FJ-22).
                let is_locked = edited.is_locked.ok_or_else(|| missing("is_locked"))?;
                if issue.locked && !is_locked {
                    lock_issue(transport, endpoints, &replica.path, number, &issue).await?;
                } else if !issue.locked && is_locked {
                    let request =
                        endpoints.request(&Route::UnlockIssue(&replica.path, number), None);
                    call(transport, request).await?;
                }
            }
            reread_issue(transport, endpoints, replica, number, &issue, mask).await
        }
        (Action::Create, ReplicaObject::Comment(comment), Some(replica)) => {
            let mask = FieldMask::new(&item.mask);
            comments::create(transport, endpoints, replica, item.parent, comment, mask).await
        }
        (Action::Update, ReplicaObject::Comment(comment), Some(replica)) => {
            let mask = FieldMask::new(&item.mask);
            comments::update(transport, endpoints, replica, item.copy, comment, mask).await
        }
        (Action::Create, ReplicaObject::Label(label), Some(replica)) => {
            let mask = FieldMask::new(&item.mask);
            labels::create(transport, endpoints, replica, label, mask).await
        }
        (Action::Update, ReplicaObject::Label(label), Some(replica)) => {
            let mask = FieldMask::new(&item.mask);
            labels::update(transport, endpoints, replica, item.copy, label, mask).await
        }
        (Action::Create, ReplicaObject::Milestone(milestone), Some(replica)) => {
            let mask = FieldMask::new(&item.mask);
            milestones::create(transport, endpoints, replica, milestone, mask).await
        }
        (Action::Update, ReplicaObject::Milestone(milestone), Some(replica)) => {
            let mask = FieldMask::new(&item.mask);
            milestones::update(transport, endpoints, replica, item.copy, milestone, mask).await
        }
        _ => Err(Outcome::ProtocolError {
            detail: "a write item the Forgejo connector doesn't take".into(),
        }),
    }
}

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
async fn create_repository(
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
async fn update_repository(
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

/// Creates an issue: its title, and its body, state, labels and milestone when the mask holds
/// them, the labels and milestone by their copies' ids; a closed issue is created closed,
/// with no reason, which Forgejo doesn't hold (FJ-20, FJ-23). The lock is a second call
/// (FJ-22).
pub(crate) fn create_issue_request(
    endpoints: &Endpoints,
    replica: &RepositoryPath,
    issue: &ReplicaIssue,
    mask: FieldMask<'_>,
) -> Request<Bytes> {
    #[allow(deprecated)]
    let option = CreateIssueOption {
        assignee: None,
        assignees: None,
        body: mask.has("body").then(|| issue.body.clone()),
        closed: mask
            .has("state")
            .then_some(issue.state == IssueState::Closed),
        due_date: None,
        labels: mask.has("labels").then(|| {
            issue
                .labels
                .iter()
                .filter_map(|id| id.parse().ok())
                .collect()
        }),
        milestone: mask
            .has("milestone")
            .then(|| issue.milestone.as_deref().and_then(|id| id.parse().ok()))
            .flatten(),
        r#ref: None,
        title: issue.title.clone(),
    };
    json_request(endpoints, &Route::CreateIssue(replica), &option)
}

/// Updates an issue's title, body, state and milestone, those of them in the mask, and
/// nothing else; a milestone cleared is `0`, as Forgejo takes it. The lock and the labels
/// are calls of their own.
pub(crate) fn edit_issue_request(
    endpoints: &Endpoints,
    replica: &RepositoryPath,
    number: u64,
    issue: &ReplicaIssue,
    mask: FieldMask<'_>,
) -> Request<Bytes> {
    let mut option = json!({});
    if mask.has("title") {
        option["title"] = json!(issue.title);
    }
    if mask.has("body") {
        option["body"] = json!(issue.body);
    }
    if mask.has("state") {
        option["state"] = json!(issue.state.to_string());
    }
    if mask.has("milestone") {
        let id: u64 = issue
            .milestone
            .as_deref()
            .and_then(|id| id.parse().ok())
            .unwrap_or(0);
        option["milestone"] = json!(id);
    }
    let option: EditIssueOption =
        serde_json::from_value(option).expect("every field of EditIssueOption is optional");
    json_request(endpoints, &Route::EditIssue(replica, number), &option)
}

/// Replaces an issue's labels with the replica issue's, by their copies' ids: none clears
/// them (FJ-23).
pub(crate) fn replace_labels_request(
    endpoints: &Endpoints,
    replica: &RepositoryPath,
    number: u64,
    issue: &ReplicaIssue,
) -> Result<Request<Bytes>, Outcome> {
    let ids = issue
        .labels
        .iter()
        .map(|id| {
            id.parse::<u64>()
                .map(|id| json!(id))
                .map_err(|_| Outcome::ProtocolError {
                    detail: "a label copy key that isn't a Forgejo id".into(),
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let option = IssueLabelsOption {
        labels: Some(ids),
        updated_at: None,
    };
    Ok(json_request(
        endpoints,
        &Route::ReplaceIssueLabels(replica, number),
        &option,
    ))
}

/// The ids of the labels an issue carries, sorted, as a replica issue holds them.
fn carried_labels(stored: &Issue) -> Result<Vec<String>, Outcome> {
    let mut ids = stored
        .labels
        .iter()
        .flatten()
        .map(|label| index(label.id, "labels.id").map(|id| id.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    ids.sort();
    Ok(ids)
}

/// Locks an issue with a reason, which Forgejo requires whatever its API description says:
/// GitHub's words for the model's reason, the signposting text for none (FJ-22).
async fn lock_issue(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: &RepositoryPath,
    number: u64,
    issue: &ReplicaIssue,
) -> Result<(), Outcome> {
    let option = IssueLockOption {
        reason: Some(lock_words(issue.lock_reason).to_string()),
    };
    let request = json_request(endpoints, &Route::LockIssue(replica, number), &option);
    call(transport, request).await?;
    Ok(())
}

/// The written result from a re-read, never the write's response: a create response
/// carried the Unix epoch for its dates (FJ-35). The fingerprint covers the fields in the
/// mask, as Forgejo stored them, and the result names each of them Forgejo didn't store as
/// sent (FJ-35, PROTO-29). The lock reason is neither: Forgejo shows it only in a timeline
/// comment, so it is never compared (FJ-22).
async fn reread_issue(
    transport: &HttpService,
    endpoints: &Endpoints,
    replica: ReplicaKey,
    number: u64,
    sent: &ReplicaIssue,
    mask: FieldMask<'_>,
) -> Result<Written, Outcome> {
    let request = endpoints.request(&Route::Issue(&replica.path, number), None);
    let (copy, written) = stored_issue(decode(call(transport, request).await?)?)?;
    Ok(Written {
        dropped: Vec::new(),
        unfinished: None,
        key: replica,
        degraded: mask.differing(sent, &written),
        copy: Some(copy),
        fingerprint: Some(mask.fingerprint(&written)),
    })
}

/// An issue as Forgejo stores it, with its copy's key and number: the replica issue a
/// written fingerprint and a read before write take, its lock reason left out, since
/// Forgejo shows it only in a timeline comment (FJ-22, FJ-35).
pub(crate) fn stored_issue(stored: Issue) -> Result<(CopyKey, ReplicaIssue), Outcome> {
    let copy = CopyKey {
        key: index(stored.id, "id")?.to_string(),
        number: Some(index(stored.number, "number")?),
    };
    let state = match stored.state.ok_or_else(|| missing("state"))? {
        StateType::Open => IssueState::Open,
        StateType::Closed => IssueState::Closed,
    };
    let issue = ReplicaIssue {
        labels: carried_labels(&stored)?,
        milestone: match &stored.milestone {
            Some(milestone) => Some(index(milestone.id, "milestone.id")?.to_string()),
            None => None,
        },
        title: stored.title.ok_or_else(|| missing("title"))?,
        body: stored.body.unwrap_or_default(),
        state,
        locked: stored.is_locked.ok_or_else(|| missing("is_locked"))?,
        lock_reason: None,
    };
    Ok((copy, issue))
}

/// The words a lock gives for a replica issue's reason: GitHub's, which Forgejo shows as
/// they are, for the model's reason, and the signposting text for none (FJ-22).
fn lock_words(reason: Option<LockReason>) -> &'static str {
    match reason {
        Some(LockReason::OffTopic) => "off-topic",
        Some(LockReason::TooHeated) => "too heated",
        Some(LockReason::Resolved) => "resolved",
        Some(LockReason::Spam) => "spam",
        None => LOCK_SIGNPOST,
    }
}

/// The result of a create whose object exists but whose later calls failed: unfinished,
/// never failed, naming its copy so that it is never created again (ENG-83).
pub(crate) fn unfinished(replica: ReplicaKey, copy: CopyKey, outcome: Outcome) -> Written {
    Written {
        dropped: Vec::new(),
        key: replica,
        copy: Some(copy),
        degraded: Vec::new(),
        fingerprint: None,
        unfinished: Some(outcome),
    }
}

/// A Forgejo id or number, which is never negative.
pub(crate) fn index(value: Option<i64>, field: &'static str) -> Result<u64, Outcome> {
    value
        .and_then(|value| u64::try_from(value).ok())
        .ok_or_else(|| missing(field))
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

pub(crate) fn json_request(
    endpoints: &Endpoints,
    route: &Route<'_>,
    body: &impl Serialize,
) -> Request<Bytes> {
    let body = serde_json::to_vec(body).expect("forgejo-api options always serialize");
    endpoints.request(route, Some(body))
}
