// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Writing replica objects: the calls each item takes.

use bytes::Bytes;
use forgejo_api::structs::{
    CreateIssueOption, EditIssueOption, Issue, IssueLabelsOption, IssueLockOption, StateType,
};
use http::Request;
use serde::Serialize;
use serde_json::json;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{IssueState, LockReason};
use strait_sdk::protocol::{
    Action, CopyKey, LOCK_SIGNPOST, Outcome, ReplicaIssue, ReplicaKey, ReplicaObject,
    RepositoryPath, WriteItem, Written,
};
use strait_sdk::transport::HttpService;

use crate::assets::AssetCopies;
use crate::endpoints::{Endpoints, Route};
use crate::{
    assets, attachments, call, comments, decode, labels, milestones, missing, releases,
    repositories,
};

pub(crate) async fn item(
    transport: &HttpService,
    endpoints: &Endpoints,
    item: WriteItem,
) -> Result<Written, Outcome> {
    match (item.action, item.object, item.replica) {
        (Action::Create, ReplicaObject::Repository(repository), None) => {
            repositories::create(transport, endpoints, repository).await
        }
        (Action::Update, ReplicaObject::Repository(repository), Some(replica)) => {
            repositories::update(transport, endpoints, replica, repository, &item.mask).await
        }
        (Action::Delete, ReplicaObject::Repository(_), Some(replica)) => {
            repositories::delete(transport, endpoints, replica).await
        }
        (Action::Update, ReplicaObject::ReplicaSettings(settings), Some(replica)) => {
            repositories::write_settings(transport, endpoints, &replica.path, settings).await?;
            Ok(Written {
                dropped: Vec::new(),
                unfinished: None,
                key: replica,
                degraded: Vec::new(),
                copy: None,
                url: None,
                fingerprint: None,
                failed_escapes: Vec::new(),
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
        (Action::Delete, ReplicaObject::Comment(_), Some(replica)) => {
            comments::delete(transport, endpoints, replica, item.copy).await
        }
        (Action::Create, ReplicaObject::Label(label), Some(replica)) => {
            let mask = FieldMask::new(&item.mask);
            labels::create(transport, endpoints, replica, label, mask).await
        }
        (Action::Update, ReplicaObject::Label(label), Some(replica)) => {
            let mask = FieldMask::new(&item.mask);
            labels::update(transport, endpoints, replica, item.copy, label, mask).await
        }
        (Action::Delete, ReplicaObject::Label(_), Some(replica)) => {
            labels::delete(transport, endpoints, replica, item.copy).await
        }
        (Action::Create, ReplicaObject::Milestone(milestone), Some(replica)) => {
            let mask = FieldMask::new(&item.mask);
            milestones::create(transport, endpoints, replica, milestone, mask).await
        }
        (Action::Update, ReplicaObject::Milestone(milestone), Some(replica)) => {
            let mask = FieldMask::new(&item.mask);
            milestones::update(transport, endpoints, replica, item.copy, milestone, mask).await
        }
        (Action::Delete, ReplicaObject::Milestone(_), Some(replica)) => {
            milestones::delete(transport, endpoints, replica, item.copy).await
        }
        (Action::Create, ReplicaObject::Release(release), Some(replica)) => {
            let mask = FieldMask::new(&item.mask);
            releases::create(transport, endpoints, replica, release, mask).await
        }
        (Action::Update, ReplicaObject::Release(release), Some(replica)) => {
            let mask = FieldMask::new(&item.mask);
            releases::update(transport, endpoints, replica, item.copy, release, mask).await
        }
        (Action::Delete, ReplicaObject::Release(_), Some(replica)) => {
            releases::delete(transport, endpoints, replica, item.copy).await
        }
        (Action::Update, ReplicaObject::Asset(asset), Some(replica)) => {
            let mask = FieldMask::new(&item.mask);
            let copies = AssetCopies {
                release: item.parent,
                asset: item.copy,
            };
            assets::update(transport, endpoints, replica, copies, asset, mask).await
        }
        (Action::Delete, ReplicaObject::Asset(_), Some(replica)) => {
            let copies = AssetCopies {
                release: item.parent,
                asset: item.copy,
            };
            assets::delete(transport, endpoints, replica, copies).await
        }
        (Action::Delete, ReplicaObject::Attachment(attachment), Some(replica)) => {
            let named = (attachment, item.copy, item.parent);
            attachments::delete(transport, endpoints, replica, named).await
        }
        _ => Err(Outcome::ProtocolError {
            detail: "a write item the Forgejo connector doesn't take".into(),
        }),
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
        url: None,
        fingerprint: Some(mask.fingerprint(&written)),
        failed_escapes: Vec::new(),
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
        number: None,
        created_at: None,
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
        url: None,
        fingerprint: None,
        unfinished: Some(outcome),
        failed_escapes: Vec::new(),
    }
}

/// A Forgejo id or number, which is never negative.
pub(crate) fn index(value: Option<i64>, field: &'static str) -> Result<u64, Outcome> {
    value
        .and_then(|value| u64::try_from(value).ok())
        .ok_or_else(|| missing(field))
}

pub(crate) fn json_request(
    endpoints: &Endpoints,
    route: &Route<'_>,
    body: &impl Serialize,
) -> Request<Bytes> {
    let body = serde_json::to_vec(body).expect("forgejo-api options always serialize");
    endpoints.request(route, Some(body))
}

/// The Forgejo id a write names its copy by.
pub(crate) fn named(copy: Option<&CopyKey>) -> Result<u64, Outcome> {
    copy.and_then(|copy| copy.key.parse().ok())
        .ok_or_else(|| Outcome::ProtocolError {
            detail: "a write names no copy id".into(),
        })
}

/// What a delete answers: what a write says beside its copy.
pub(crate) fn answer(replica: ReplicaKey) -> Written {
    Written {
        dropped: Vec::new(),
        unfinished: None,
        key: replica,
        degraded: Vec::new(),
        copy: None,
        url: None,
        fingerprint: None,
        failed_escapes: Vec::new(),
    }
}
