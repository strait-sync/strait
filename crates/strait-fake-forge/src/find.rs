// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! `find`: what Strait may have written in a namespace, each candidate's marker checked exactly
//! (PROTO-26). A forge's listing only narrows them down: anyone can copy a marker into a text
//! of theirs, and push one to a repository they can push to.

use jiff::Timestamp;
use strait_sdk::marker;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{
    Account, Candidate, CandidatesFound, CopyKey, Find, FindFilter, Outcome, ReplicaKey,
    ReplicaObject, ReportReason, ReportedReplica, RepositoryPath,
};
use strait_sdk::request::with_query;

use crate::labels::stored_label;
use crate::milestones::stored_milestone;
use crate::{FakeForge, api};

impl FakeForge {
    pub(crate) async fn find_written(&self, arguments: Find) -> Result<CandidatesFound, Outcome> {
        let kind = arguments.kind;
        match (kind, &arguments.filter) {
            (ObjectKind::Repository, FindFilter::CreatedBySelfSince { since }) => {
                let held = self.repositories_of(&arguments.namespace.login).await?;
                let created = held.into_iter().filter(|one| one.created_at >= *since);
                self.replicas(created, &arguments).await
            }
            (ObjectKind::Repository, FindFilter::Path { name }) => {
                let url = self.api(["repositories", &arguments.namespace.login, name]);
                let held = match self.get::<api::Repository>(url).await {
                    Ok(repository) => Some(repository),
                    Err(Outcome::NotFound) => None,
                    Err(outcome) => return Err(outcome),
                };
                self.replicas(held, &arguments).await
            }
            (
                ObjectKind::Issue | ObjectKind::Comment | ObjectKind::Release,
                FindFilter::CreatedBySelfSince { since },
            ) => {
                // By its update: an owner may give a copy its source's date, long past, and it
                // is updated then all the same.
                let since = since.to_string();
                let mut found = self.search(&arguments, "updated_since", &since).await?;
                found.retain(|one| {
                    let author = one.author.as_ref();
                    author.is_some_and(|author| is_ours(&arguments.accounts, author.id))
                });
                Ok(marked(found))
            }
            (ObjectKind::Issue | ObjectKind::Comment, FindFilter::ActivitySince { since }) => {
                let since = since.to_string();
                let found = self.search(&arguments, "updated_since", &since).await?;
                Ok(marked(found))
            }
            (ObjectKind::Issue | ObjectKind::Comment, FindFilter::OriginMarker { origin }) => {
                let text = marker::encode(origin);
                let found = self.search(&arguments, "text", &text).await?;
                let mut found = marked(found);
                // The text may hold it anywhere: in a body someone forged, or that quotes one.
                found
                    .candidates
                    .retain(|one| one.origin.as_ref() == Some(origin));
                Ok(found)
            }
            (
                ObjectKind::Label | ObjectKind::Milestone,
                FindFilter::CreatedBySelfSince { since },
            ) => self.fields_since(&arguments, *since).await,
            _ => Err(Outcome::refused(format!("a find of {kind} so"))),
        }
    }

    /// The search of a namespace, within the one replica it asks for, if it does.
    async fn search(
        &self,
        arguments: &Find,
        term: &str,
        value: &str,
    ) -> Result<Vec<api::Found>, Outcome> {
        let mut url = self.api(["namespaces", &arguments.namespace.login, "search"]);
        url = with_query(url, "kind", arguments.kind.as_str());
        url = with_query(url, term, value);
        let mut found: Vec<api::Found> = self.get(url).await?;
        if let Some(replica) = &arguments.replica {
            found.retain(|one| one.repository.to_string() == replica.key);
        }
        Ok(found)
    }

    /// The labels or the milestones of a replica, or of each, which nothing says the author of:
    /// their fields tell the engine which are Strait's. A label has no date either.
    async fn fields_since(
        &self,
        arguments: &Find,
        since: Timestamp,
    ) -> Result<CandidatesFound, Outcome> {
        let replicas = match &arguments.replica {
            Some(replica) => vec![replica.clone()],
            None => {
                let held = self.repositories_of(&arguments.namespace.login).await?;
                held.iter().map(replica_key).collect()
            }
        };
        let mut candidates = Vec::new();
        for replica in replicas {
            let RepositoryPath { owner, name } = &replica.path;
            let mut add = |id: u64, object| {
                candidates.push(Candidate {
                    replica: replica.clone(),
                    copy: Some(copy_key(id, None)),
                    origin: None,
                    object: Some(object),
                });
            };
            if arguments.kind == ObjectKind::Label {
                let url = self.api(["repositories", owner, name, "labels"]);
                for label in self.get::<Vec<api::Label>>(url).await? {
                    add(label.id, ReplicaObject::Label(stored_label(label)));
                }
            } else {
                let url = self.api(["repositories", owner, name, "milestones"]);
                let held: Vec<api::Milestone> = self.get(url).await?;
                for one in held.into_iter().filter(|one| one.created_at >= since) {
                    add(one.id, ReplicaObject::Milestone(stored_milestone(one)));
                }
            }
        }
        Ok(CandidatesFound {
            candidates,
            reported: Vec::new(),
        })
    }

    async fn repositories_of(&self, login: &str) -> Result<Vec<api::Repository>, Outcome> {
        let url = self.api(["namespaces", login, "repositories"]);
        Ok(self.get::<api::Repositories>(url).await?.repositories)
    }

    /// Which repositories are replicas: those one of Strait's accounts created that hold a
    /// marker. One with either alone is reported, and one with neither is nobody's business.
    async fn replicas(
        &self,
        repositories: impl IntoIterator<Item = api::Repository>,
        arguments: &Find,
    ) -> Result<CandidatesFound, Outcome> {
        let mut found = CandidatesFound::default();
        for repository in repositories {
            let replica = replica_key(&repository);
            let asked = arguments.replica.as_ref();
            if asked.is_some_and(|asked| asked.key != replica.key) {
                continue;
            }
            let url = self.api([
                "repositories",
                &repository.owner,
                &repository.name,
                "commit",
            ]);
            let url = with_query(url, "ref", marker::REPLICA_REF);
            let origin = match self.get::<api::Commit>(url).await {
                Ok(commit) => marker::decode(&commit.message)
                    .filter(|origin| origin.kind == ObjectKind::Repository),
                Err(Outcome::NotFound) => None,
                Err(outcome) => return Err(outcome),
            };
            let creator = repository.creator;
            let ours = creator.is_some_and(|creator| is_ours(&arguments.accounts, creator));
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
}

fn is_ours(accounts: &[Account], id: u64) -> bool {
    accounts.iter().any(|account| account.id == id)
}

fn replica_key(repository: &api::Repository) -> ReplicaKey {
    ReplicaKey {
        key: repository.id.to_string(),
        path: RepositoryPath {
            owner: repository.owner.clone(),
            name: repository.name.clone(),
        },
    }
}

fn copy_key(id: u64, number: Option<u64>) -> CopyKey {
    CopyKey {
        key: id.to_string(),
        number,
    }
}

/// Those whose body holds a marker where Strait's header block does, each with its origin.
fn marked(found: Vec<api::Found>) -> CandidatesFound {
    let candidates = found.into_iter().filter_map(|one| {
        let origin = marker::in_body(one.body.as_deref()?)?;
        Some(Candidate {
            replica: ReplicaKey {
                key: one.repository.to_string(),
                path: RepositoryPath {
                    owner: one.owner,
                    name: one.name,
                },
            },
            copy: Some(copy_key(one.id, one.number)),
            origin: Some(origin),
            object: None,
        })
    });
    CandidatesFound {
        candidates: candidates.collect(),
        reported: Vec::new(),
    }
}
