// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `find`: what Strait may have written in a namespace (FJ-38, PROTO-26). A listing only
//! narrows it down: each candidate's marker is checked exactly, since anyone can copy one into
//! a text of theirs, or push one to a repository they can push to.
//!
//! What was created is asked for by when it was, which Forgejo's database answers at once: a
//! search with no text reads no index. The index of texts is written behind, so a marker is
//! searched only to adopt (ADR 0006).

use std::ops::ControlFlow;

use forgejo_api::structs::{
    Comment, Commit, Issue, Label, Milestone, Reference, Release, Repository,
};
use jiff::Timestamp;
use serde::Deserialize;
use strait_sdk::marker;
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{
    Account, Candidate, CandidatesFound, CopyKey, Find, FindFilter, Namespace, NamespaceKind,
    Outcome, ReplicaKey, ReplicaObject, ReportReason, ReportedReplica, RepositoryPath,
};
use strait_sdk::request::with_query;
use strait_sdk::transport::HttpService;
use time::OffsetDateTime;

use crate::comments::stored_comment;
use crate::endpoints::{Endpoints, Route};
use crate::feeds::{self, one_of};
use crate::labels::stored_label;
use crate::milestones::stored_milestone;
use crate::read::not_found_or_no_access;
use crate::releases::key;
use crate::repositories::path_of;
use crate::write::index;
use crate::{call, decode, listing, missing};

type At<'a> = (&'a HttpService, &'a Endpoints);

pub(crate) async fn candidates(
    transport: &HttpService,
    endpoints: &Endpoints,
    arguments: Find,
) -> Result<CandidatesFound, Outcome> {
    let at = (transport, endpoints);
    let asked = &arguments;
    let kind = asked.kind;
    match (kind, &asked.filter) {
        (ObjectKind::Repository, FindFilter::CreatedBySelfSince { since }) => {
            let mut held = repositories(at, &asked.namespace).await?;
            held.retain(|one| is_since(one.created_at, *since));
            replicas(at, asked, held).await
        }
        (ObjectKind::Repository, FindFilter::Path { name }) => {
            let held = at_path(at, &asked.namespace, name).await?;
            replicas(at, asked, held.into_iter().collect()).await
        }
        (ObjectKind::Issue, FindFilter::CreatedBySelfSince { since }) => {
            let accounts = accounts(asked)?;
            let mut query = vec![("since", second(*since))];
            // The token's own account's, which it has to be when there is no other.
            if accounts.len() == 1 {
                query.push(("created", "true".into()));
            }
            issues(at, asked, &query, |issue| {
                let created_at = issue.created_at.ok_or_else(|| missing("created_at"))?;
                Ok(is_since(created_at, *since) && is_theirs(accounts, &issue.user))
            })
            .await
            .map(found)
        }
        (ObjectKind::Issue, FindFilter::ActivitySince { since }) => {
            let query = [("since", second(*since))];
            issues(at, asked, &query, |_| Ok(true)).await.map(found)
        }
        (ObjectKind::Issue, FindFilter::OriginMarker { origin }) => {
            carrying(at, asked, origin).await.map(found)
        }
        (ObjectKind::Comment, FindFilter::CreatedBySelfSince { since }) => {
            created_comments(at, asked, *since).await.map(found)
        }
        (ObjectKind::Comment, FindFilter::ActivitySince { since }) => {
            let mut candidates = Vec::new();
            for replica in within(at, asked).await? {
                let listed = comments(at, &replica, *since, |_| Ok(true));
                candidates.extend(listed.await?);
            }
            Ok(found(candidates))
        }
        (ObjectKind::Release, FindFilter::CreatedBySelfSince { .. }) => {
            let accounts = accounts(asked)?;
            let mut candidates = Vec::new();
            for replica in within(at, asked).await? {
                candidates.extend(releases(at, &replica, accounts).await?);
            }
            Ok(found(candidates))
        }
        (ObjectKind::Label | ObjectKind::Milestone, FindFilter::CreatedBySelfSince { since }) => {
            let mut candidates = Vec::new();
            for replica in within(at, asked).await? {
                candidates.extend(match kind {
                    ObjectKind::Label => labels(at, &replica).await?,
                    _ => milestones(at, &replica, *since).await?,
                });
            }
            Ok(found(candidates))
        }
        _ => Err(Outcome::refused(format!("a find of {kind} so"))),
    }
}

fn found(candidates: Vec<Candidate>) -> CandidatesFound {
    CandidatesFound {
        candidates,
        reported: Vec::new(),
    }
}

/// Strait's accounts, by whose id what it wrote is told. With none named, nothing would be, and
/// the engine would write it again.
fn accounts(asked: &Find) -> Result<&[Account], Outcome> {
    if asked.accounts.is_empty() {
        return Err(Outcome::ProtocolError {
            detail: "a find of what Strait created names none of its accounts".into(),
        });
    }
    Ok(&asked.accounts)
}

fn is_theirs(accounts: &[Account], author: &Option<forgejo_api::structs::User>) -> bool {
    one_of(accounts, author.as_ref().and_then(|author| author.id))
}

/// Whether a date is of `since` or later. Forgejo's are cut down to the second: what it dates
/// of the second `since` is in may be later.
fn is_since(at: OffsetDateTime, since: Timestamp) -> bool {
    at.unix_timestamp() >= since.as_second()
}

/// `since` as a listing's filter takes it, to the second.
fn second(since: Timestamp) -> String {
    let second = Timestamp::from_second(since.as_second());
    second.unwrap_or(since).to_string()
}

/// Whether what is in a repository was asked for.
fn is_asked(asked: &Find, repository: &ReplicaKey) -> bool {
    let replica = asked.replica.as_ref();
    replica.is_none_or(|replica| replica.key == repository.key)
}

/// A repository of the namespace, which may be a replica.
struct Held {
    replica: ReplicaKey,
    created_at: OffsetDateTime,
}

fn held(repository: Repository) -> Result<Held, Outcome> {
    Ok(Held {
        created_at: repository.created_at.ok_or_else(|| missing("created_at"))?,
        replica: replica_key(repository)?,
    })
}

fn replica_key(repository: Repository) -> Result<ReplicaKey, Outcome> {
    Ok(ReplicaKey {
        key: index(repository.id, "id")?.to_string(),
        path: path_of(repository)?,
    })
}

/// The repositories of the namespace that the account may see.
async fn repositories(at: At<'_>, namespace: &Namespace) -> Result<Vec<Held>, Outcome> {
    let route = match namespace.kind {
        NamespaceKind::Organization => Route::OrganizationRepositories(&namespace.login),
        NamespaceKind::User => Route::UserRepositories(&namespace.login),
    };
    let mut repositories = Vec::new();
    let id = |repository: &Repository| repository.id;
    let listed = listing::pages(at, (route, &[]), id, |_, repository| {
        repositories.push(held(repository)?);
        Ok(ControlFlow::Continue(()))
    });
    match listed.await {
        // The namespace, gone or out of reach. Nothing of it is told missing for that.
        Err(Outcome::NotFound) => Err(Outcome::NoAccess),
        listed => listed.map(|()| repositories),
    }
}

/// The one replica asked about, or every repository of the namespace.
async fn within(at: At<'_>, asked: &Find) -> Result<Vec<ReplicaKey>, Outcome> {
    if let Some(replica) = &asked.replica {
        return Ok(vec![replica.clone()]);
    }
    let held = repositories(at, &asked.namespace).await?;
    Ok(held.into_iter().map(|one| one.replica).collect())
}

/// The repository at a path of the namespace. Forgejo leads a renamed one's old path to it: it
/// isn't there any more, and the path is free.
async fn at_path(
    (transport, endpoints): At<'_>,
    namespace: &Namespace,
    name: &str,
) -> Result<Option<Held>, Outcome> {
    let path = RepositoryPath {
        owner: namespace.login.clone(),
        name: name.to_string(),
    };
    let request = endpoints.request(&Route::Repository(&path), None);
    let there = match call(transport, request).await {
        Ok(body) => held(decode(body)?)?,
        Err(Outcome::NotFound) => return Ok(None),
        Err(outcome) => return Err(outcome),
    };
    let RepositoryPath { owner, name } = &there.replica.path;
    let same = owner.eq_ignore_ascii_case(&path.owner) && name.eq_ignore_ascii_case(&path.name);
    Ok(same.then_some(there))
}

/// Which repositories are replicas: those one of Strait's accounts created that hold its
/// marker. Forgejo names no creator but in a feed, which an administrator may have cleaned up,
/// and whoever may push can push the marker: either alone is for a person to confirm (ADR
/// 0010), and neither is nobody's business.
async fn replicas(
    at: At<'_>,
    asked: &Find,
    repositories: Vec<Held>,
) -> Result<CandidatesFound, Outcome> {
    let mut found = CandidatesFound::default();
    for Held {
        replica,
        created_at,
    } in repositories
    {
        if !is_asked(asked, &replica) {
            continue;
        }
        let origin = marker_of(at, &replica).await?;
        let ours = feeds::created_by(at, &replica, created_at, &asked.accounts).await?;
        let reason = match (&origin, ours) {
            (Some(_), true) => {
                found.candidates.push(Candidate {
                    replica,
                    copy: None,
                    origin,
                    object: None,
                });
                continue;
            }
            (Some(_), false) => ReportReason::Unattributed,
            (None, true) => ReportReason::Unmarked,
            (None, false) => continue,
        };
        found.reported.push(ReportedReplica {
            replica,
            reason,
            origin,
        });
    }
    Ok(found)
}

/// Forgejo answers a ref's route with every ref whose name starts so, in a list, or, for
/// another version, with the one ref itself.
#[derive(Deserialize)]
#[serde(untagged)]
enum Refs {
    Every(Vec<Reference>),
    One(Box<Reference>),
}

/// The origin a repository's `refs/strait/replica` holds (GIT-20).
///
/// Read in Forgejo v17.0's source (`routers/api/v1/api.go`, `routers/api/v1/repo/git_ref.go`,
/// `routers/api/v1/repo/commits.go`), and the same from v11 on: both routes open an empty
/// repository like another, and one that holds this ref alone still counts as empty. With no
/// such ref the first is a `404`, never a `409` or a `5xx`, as with the code turned off; the
/// second is a `404` for an id that is no commit. So a `404` is no marker, once the repository
/// answers, and a `5xx` is a failure like any other.
async fn marker_of(
    (transport, endpoints): At<'_>,
    replica: &ReplicaKey,
) -> Result<Option<Origin>, Outcome> {
    let read = async {
        let request = endpoints.request(&Route::ReplicaRef(&replica.path), None);
        let refs = match decode(call(transport, request).await?)? {
            Refs::Every(refs) => refs,
            Refs::One(one) => vec![*one],
        };
        let marking = refs
            .into_iter()
            .find(|one| one.r#ref.as_deref() == Some(marker::REPLICA_REF))
            .and_then(|one| one.object)
            .filter(|object| object.r#type.as_deref() == Some("commit"));
        let Some(object) = marking else {
            return Ok(None);
        };
        let sha = object.sha.ok_or_else(|| missing("object.sha"))?;
        let route = Route::Commit(&replica.path, &sha);
        let mut url = endpoints.url(&route);
        // What costs Forgejo more to say, and isn't read.
        for costly in ["stat", "files", "verification"] {
            url = with_query(url, costly, "false");
        }
        let mut request = endpoints.request(&route, None);
        *request.uri_mut() = url.as_str().parse().map_err(|_| Outcome::ProtocolError {
            detail: "a Forgejo commit's URL couldn't be built".into(),
        })?;
        let commit: Commit = decode(call(transport, request).await?)?;
        let message = commit.commit.and_then(|commit| commit.message);
        let message = message.ok_or_else(|| missing("commit.message"))?;
        Ok(marker::decode(&message).filter(|origin| origin.kind == ObjectKind::Repository))
    };
    match read.await {
        Err(Outcome::NotFound) => {
            match not_found_or_no_access(transport, endpoints, replica).await {
                Outcome::NotFound => Ok(None),
                outcome => Err(outcome),
            }
        }
        read => read,
    }
}

/// The issues of the namespace a search answers, those `keep` keeps that carry a marker.
///
/// Read in Forgejo v17.0's source (`routers/api/v1/repo/issue.go`,
/// `modules/indexer/issues/indexer.go`): with no text, the search is a query of the database,
/// and `since` is by the last update, which is never before the creation.
async fn issues(
    at: At<'_>,
    asked: &Find,
    query: &[(&str, String)],
    keep: impl Fn(&Issue) -> Result<bool, Outcome>,
) -> Result<Vec<Candidate>, Outcome> {
    // The oldest first, so that one created meanwhile moves none to a page already read.
    let mut asks = vec![
        ("owner", asked.namespace.login.as_str()),
        ("type", "issues"),
        ("state", "all"),
        ("sort", "oldest"),
    ];
    asks.extend(query.iter().map(|(name, value)| (*name, value.as_str())));
    let mut candidates = Vec::new();
    let id = |issue: &Issue| issue.id;
    let listed = listing::pages(at, (Route::SearchIssues, &asks), id, |_, issue| {
        if issue.pull_request.is_none()
            && keep(&issue)?
            && let Some(origin) = issue.body.as_deref().and_then(marker::in_body)
        {
            let copy = issue_key(&issue)?;
            let held_in = issue.repository.ok_or_else(|| missing("repository"))?;
            let replica = ReplicaKey {
                key: index(held_in.id, "repository.id")?.to_string(),
                path: RepositoryPath {
                    owner: held_in.owner.ok_or_else(|| missing("repository.owner"))?,
                    name: held_in.name.ok_or_else(|| missing("repository.name"))?,
                },
            };
            if is_asked(asked, &replica) {
                candidates.push(candidate(replica, copy, origin));
            }
        }
        Ok(ControlFlow::Continue(()))
    });
    match listed.await {
        Err(Outcome::NotFound) => Err(Outcome::NoAccess),
        listed => listed.map(|()| candidates),
    }
}

/// The issues that carry one marker, through the index of texts, each then read on its own.
async fn carrying(at: At<'_>, asked: &Find, origin: &Origin) -> Result<Vec<Candidate>, Outcome> {
    let (transport, endpoints) = at;
    // One phrase: without the quotes, each word is searched apart.
    let query = [("q", format!("\"{}\"", marker::encode(origin)))];
    let mut candidates = issues(at, asked, &query, |_| Ok(true)).await?;
    candidates.retain(|one| one.origin.as_ref() == Some(origin));
    let mut carrying = Vec::new();
    for one in candidates {
        let copy = one.copy.as_ref();
        let number = copy.and_then(|copy| copy.number);
        let number = number.ok_or_else(|| missing("number"))?;
        let request = endpoints.request(&Route::Issue(&one.replica.path, number), None);
        let issue: Issue = match call(transport, request).await {
            Ok(body) => decode(body)?,
            Err(Outcome::NotFound) => {
                match not_found_or_no_access(transport, endpoints, &one.replica).await {
                    Outcome::NotFound => continue,
                    outcome => return Err(outcome),
                }
            }
            Err(outcome) => return Err(outcome),
        };
        let held = issue.body.as_deref().and_then(marker::in_body);
        if held.as_ref() == Some(origin) && copy == Some(&issue_key(&issue)?) {
            carrying.push(one);
        }
    }
    Ok(carrying)
}

/// The comments Strait's accounts created. A replica's own listing answers from the database,
/// for every account; the whole namespace's come from each account's feed, a page or two where
/// the listings would be one per repository, which a queue writes and which hides the private
/// entries of any account but the token's own (see [`crate::feeds`]).
async fn created_comments(
    at: At<'_>,
    asked: &Find,
    since: Timestamp,
) -> Result<Vec<Candidate>, Outcome> {
    let accounts = accounts(asked)?;
    let created_since = |comment: &Comment| -> Result<bool, Outcome> {
        let created_at = comment.created_at.ok_or_else(|| missing("created_at"))?;
        Ok(is_since(created_at, since))
    };
    if let Some(replica) = &asked.replica {
        return comments(at, replica, since, |comment| {
            Ok(created_since(comment)? && is_theirs(accounts, &comment.user))
        })
        .await;
    }
    let mut candidates = Vec::new();
    for (position, account) in accounts.iter().enumerate() {
        let read = feeds::comments_by(at, account, since, |repository, comment| {
            let replica = replica_key(repository)?;
            let owner = &replica.path.owner;
            if owner.eq_ignore_ascii_case(&asked.namespace.login) && created_since(&comment)? {
                candidates.extend(marked_comment(&replica, comment)?);
            }
            Ok(())
        });
        match read.await {
            // The credential's own comes first, and has a feed.
            Err(Outcome::NotFound) if position == 0 => return Err(Outcome::NoAccess),
            // An account deleted since, and its feed with it.
            Err(Outcome::NotFound) => {}
            read => read?,
        }
    }
    Ok(candidates)
}

/// The comments of a replica's issues changed since, those `keep` keeps that carry a marker.
async fn comments(
    at: At<'_>,
    replica: &ReplicaKey,
    since: Timestamp,
    keep: impl Fn(&Comment) -> Result<bool, Outcome>,
) -> Result<Vec<Candidate>, Outcome> {
    let since = second(since);
    let query = [("since", since.as_str())];
    let listed = (Route::Comments(&replica.path), &query[..]);
    let mut candidates = Vec::new();
    let id = |comment: &Comment| comment.id;
    listing::each_if_on(at, replica, listed, id, |_, comment| {
        if comment.pull_request_url.is_none() && keep(&comment)? {
            candidates.extend(marked_comment(replica, comment)?);
        }
        Ok(ControlFlow::Continue(()))
    })
    .await?;
    Ok(candidates)
}

fn marked_comment(replica: &ReplicaKey, comment: Comment) -> Result<Option<Candidate>, Outcome> {
    let (copy, comment) = stored_comment(comment)?;
    let origin = marker::in_body(&comment.body);
    Ok(origin.map(|origin| candidate(replica.clone(), copy, origin)))
}

/// The releases of a replica that Strait's accounts published and that carry a marker, of any
/// date: Forgejo gives one its tag's, which may be years past (ADR 0004).
async fn releases(
    at: At<'_>,
    replica: &ReplicaKey,
    accounts: &[Account],
) -> Result<Vec<Candidate>, Outcome> {
    let listed = (Route::Releases(&replica.path), &[][..]);
    let mut candidates = Vec::new();
    let id = |release: &Release| release.id;
    listing::each_if_on(at, replica, listed, id, |id, release| {
        if is_theirs(accounts, &release.author)
            && let Some(origin) = release.body.as_deref().and_then(marker::in_body)
        {
            candidates.push(candidate(replica.clone(), key(id), origin));
        }
        Ok(ControlFlow::Continue(()))
    })
    .await?;
    Ok(candidates)
}

/// A replica's labels, which have no author, no marker and no date: the engine tells its own by
/// their fields (ENG-83).
async fn labels(at: At<'_>, replica: &ReplicaKey) -> Result<Vec<Candidate>, Outcome> {
    let listed = (Route::Labels(&replica.path), &[][..]);
    let mut candidates = Vec::new();
    let id = |label: &Label| label.id;
    listing::each_if_on(at, replica, listed, id, |_, label| {
        let (copy, label) = stored_label(label)?;
        candidates.push(fields(replica, copy, ReplicaObject::Label(label)));
        Ok(ControlFlow::Continue(()))
    })
    .await?;
    Ok(candidates)
}

/// A replica's milestones created since, told by their fields too.
async fn milestones(
    at: At<'_>,
    replica: &ReplicaKey,
    since: Timestamp,
) -> Result<Vec<Candidate>, Outcome> {
    let listed = (Route::Milestones(&replica.path), &[("state", "all")][..]);
    let mut candidates = Vec::new();
    let id = |milestone: &Milestone| milestone.id;
    listing::each_if_on(at, replica, listed, id, |_, milestone| {
        let created_at = milestone.created_at.ok_or_else(|| missing("created_at"))?;
        if is_since(created_at, since) {
            let (copy, milestone) = stored_milestone(milestone)?;
            candidates.push(fields(replica, copy, ReplicaObject::Milestone(milestone)));
        }
        Ok(ControlFlow::Continue(()))
    })
    .await?;
    Ok(candidates)
}

fn issue_key(issue: &Issue) -> Result<CopyKey, Outcome> {
    Ok(CopyKey {
        key: index(issue.id, "id")?.to_string(),
        number: Some(index(issue.number, "number")?),
    })
}

fn candidate(replica: ReplicaKey, copy: CopyKey, origin: Origin) -> Candidate {
    Candidate {
        replica,
        copy: Some(copy),
        origin: Some(origin),
        object: None,
    }
}

fn fields(replica: &ReplicaKey, copy: CopyKey, object: ReplicaObject) -> Candidate {
    Candidate {
        replica: replica.clone(),
        copy: Some(copy),
        origin: None,
        object: Some(object),
    }
}
