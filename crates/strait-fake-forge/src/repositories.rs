// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Repositories: swept from the fake forge as a source, with what changed in them since the
//! cursor, and created, updated and read as replicas on it as a destination.

use http::{Method, StatusCode};
use std::collections::BTreeSet;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{Features, ObjectKind, Origin, Repository, Visibility};

use strait_sdk::protocol::{
    Changed, Cursor, Detection, Known, Namespace, Outcome, ReplicaKey, ReplicaRepository,
    ReplicaSettings, RepositoryEvent, RepositoryEventKind, RepositoryPath, Swept, Unreadable,
    Written,
};

use crate::{FakeForge, api, cursor, decode, outcome_of};

impl FakeForge {
    /// Creates the replica, empty, in the source's object format, at the visibility the
    /// item names. A replayed create finds its path taken. A forge that forces private
    /// repositories creates a public one private: its visibility is reported dropped.
    pub(crate) async fn create_repository(
        &self,
        repository: ReplicaRepository,
    ) -> Result<Written, Outcome> {
        let (Some(namespace), Some(object_format)) =
            (&repository.namespace, repository.object_format)
        else {
            return Err(Outcome::ProtocolError {
                detail: "a repository create names no namespace or object format".into(),
            });
        };
        let url = self.api(["namespaces", &namespace.login, "repositories"]);
        let create = api::CreateRepository {
            name: repository.name,
            private: repository.visibility != Visibility::Public,
            object_format,
            default_branch: repository.default_branch,
        };
        let response = match self.exchange(Method::POST, url, Some(&create)).await {
            // A forge that says nothing of the limit, as Forgejo: with one that answers, it is
            // what fails a create.
            Err(Outcome::FailedAlone) => return Err(Outcome::NamespaceFull),
            answered => answered?,
        };
        let status = response.status();
        if status == StatusCode::FORBIDDEN
            && serde_json::from_slice::<api::Refusal>(response.body())
                .is_ok_and(|refusal| refusal.reason == api::NAMESPACE_FULL)
        {
            return Err(Outcome::NamespaceFull);
        }
        if !status.is_success() {
            return Err(outcome_of(status, response.headers(), response.body()));
        }
        let created: api::Repository = decode(response.body())?;
        let dropped = if created.visibility == repository.visibility {
            Vec::new()
        } else {
            vec!["visibility".to_string()]
        };
        Ok(Written {
            dropped,
            unfinished: None,
            key: ReplicaKey {
                key: created.id.to_string(),
                path: RepositoryPath {
                    owner: created.owner,
                    name: created.name,
                },
            },
            degraded: Vec::new(),
            copy: None,
            url: None,
            fingerprint: None,
            failed_escapes: Vec::new(),
        })
    }

    /// Sets the replica's fields the mask names, and reads back what the forge kept: a
    /// forge forcing private repositories keeps a widened one private, and its visibility
    /// is reported dropped; a topic the forge refuses is left out, and `topics` reported
    /// degraded. The replica is found by its key first, wherever its path is now: a replayed
    /// rename finds it renamed already, and another repository that took its path is never
    /// written. The key written carries its path after the write.
    pub(crate) async fn update_repository(
        &self,
        replica: ReplicaKey,
        repository: ReplicaRepository,
        mask: FieldMask<'_>,
    ) -> Result<Written, Outcome> {
        let path = self.locate(&replica).await?;
        let url = self.api(["repositories", &path.owner, &path.name]);
        let topics: Vec<String> = repository
            .topics
            .iter()
            .filter(|topic| api::valid_topic(topic))
            .cloned()
            .collect();
        let edit = api::EditRepository {
            name: mask.has("name").then(|| repository.name.clone()),
            description: mask
                .has("description")
                .then(|| repository.description.clone().unwrap_or_default()),
            topics: mask.has("topics").then(|| topics.clone()),
            default_branch: if mask.has("default_branch") {
                repository.default_branch.clone()
            } else {
                None
            },
            private: mask
                .has("visibility")
                .then_some(repository.visibility != Visibility::Public),
            archived: if mask.has("archived") {
                repository.archived
            } else {
                None
            },
            ..api::EditRepository::default()
        };
        let edited: api::Repository = self.call(Method::PATCH, url, Some(&edit)).await?;
        let key = key_after(replica, &edited)?;
        let dropped = if mask.has("visibility") && edited.visibility != repository.visibility {
            vec!["visibility".to_string()]
        } else {
            Vec::new()
        };
        let degraded = if mask.has("topics") && topics != repository.topics {
            vec!["topics".to_string()]
        } else {
            Vec::new()
        };
        Ok(Written {
            dropped,
            unfinished: None,
            key,
            degraded,
            copy: None,
            url: None,
            fingerprint: None,
            failed_escapes: Vec::new(),
        })
    }

    /// The name the forge takes for a source repository named `name`: the name itself
    /// unless it ends in `.git`, which the forge refuses, in which case that `.` becomes a
    /// `-` (FJ-16).
    pub(crate) fn derive(&self, name: &str) -> Result<String, Outcome> {
        let derived = match name.strip_suffix(".git") {
            Some(stem) => format!("{stem}-git"),
            None => name.to_string(),
        };
        if !api::valid_name(&derived) {
            return Err(Outcome::Validation {
                field: Some("name".into()),
            });
        }
        Ok(derived)
    }

    /// Where the replica is now, found by its key, whatever holds the path it is recorded at.
    async fn locate(&self, replica: &ReplicaKey) -> Result<RepositoryPath, Outcome> {
        let url = self.api(["repository-ids", &replica.key]);
        let current: api::Repository = self.get(url).await?;
        Ok(RepositoryPath {
            owner: current.owner,
            name: current.name,
        })
    }

    /// Every feature off, the source's URL as the website, and LFS off when asked. Setting
    /// the same values again changes nothing, so a replayed write converges. The replica is
    /// found by its key first, so that its settings never land on another repository that
    /// took its path; an answer for one that took it meanwhile is `not_found`. The key
    /// written carries its path now. A website over [`api::WEBSITE_LIMIT`] is dropped by
    /// the forge, and `signpost` reported degraded: a loss that depends on the URL's
    /// length and so on the object (ENG-39).
    pub(crate) async fn write_settings(
        &self,
        replica: ReplicaKey,
        settings: ReplicaSettings,
    ) -> Result<Written, Outcome> {
        let path = self.locate(&replica).await?;
        let url = self.api(["repositories", &path.owner, &path.name]);
        let edit = api::EditRepository {
            features_off: settings.features_off.then_some(true),
            website: settings.signpost.clone(),
            lfs_off: settings.lfs_off.filter(|off| *off),
            ..api::EditRepository::default()
        };
        let edited: api::Repository = self.call(Method::PATCH, url, Some(&edit)).await?;
        let key = key_after(replica, &edited)?;
        let mut degraded = Vec::new();
        if settings.signpost.is_some() && edited.website != settings.signpost {
            degraded.push("signpost".to_string());
        }
        Ok(Written {
            dropped: Vec::new(),
            unfinished: None,
            key,
            degraded,
            copy: None,
            url: None,
            fingerprint: None,
            failed_escapes: Vec::new(),
        })
    }

    /// A forge repository as a canonical one, its origin on this instance.
    pub(crate) fn canonical(&self, repository: api::Repository) -> Repository {
        Repository {
            origin: Origin {
                instance: self.instance.clone(),
                key: repository.id.to_string(),
                kind: ObjectKind::Repository,
            },
            owner: repository.owner,
            name: repository.name,
            visibility: repository.visibility,
            archived: repository.archived,
            created_at: repository.created_at,
            default_branch: repository.default_branch,
            description: repository.description,
            homepage: None,
            object_format: repository.object_format,
            fork_of: repository.fork_of.map(|id| Origin {
                instance: self.instance.clone(),
                key: id.to_string(),
                kind: ObjectKind::Repository,
            }),
            template: repository.template,
            topics: repository.topics,
            features: Features {
                discussions: false,
                issues: !repository.features_off,
                projects: false,
                wiki: !repository.features_off,
            },
        }
    }

    /// Lists the repositories the namespace owns. A repository whose last push differs from
    /// the cursor's, or that the cursor doesn't know, has its refs reported moved; one whose
    /// newest issue update passed the cursor's, or came at or after the forge's time when
    /// the cursor was read, or whose issue count is neither the engine's nor the one a
    /// complete read explained, has its issues reported changed; one whose label or
    /// milestone count or newest update moved, or whose newest came at or after that time,
    /// has its labels or milestones reported changed, one past the first 100 labels only at the
    /// collection-listing cadence. At the relation-probe cadence, the issues whose relations
    /// changed are reported too.
    pub(crate) async fn sweep(
        &self,
        namespace: &Namespace,
        cursor: Option<&Cursor>,
        known: &Known,
    ) -> Result<Detection, Outcome> {
        let previous = cursor::Marks::decode(cursor)?;
        let url = self.api(["namespaces", &namespace.login, "repositories"]);
        let (listed, answered): (api::Repositories, _) = self.get_dated(url).await?;
        // A login that now names a namespace of the other kind is not the one configured.
        if listed.namespace.kind != namespace.kind {
            return Err(Outcome::NotFound);
        }
        let mut next = cursor::Marks::from(answered);
        let mut changed = Vec::new();
        let mut events = Vec::new();
        let present: BTreeSet<u64> = listed
            .repositories
            .iter()
            .map(|repository| repository.id)
            .collect();
        // Without a cursor there is nothing to report an event against.
        if cursor.is_some() {
            events.extend(
                previous
                    .vanished(&present)
                    .into_iter()
                    .map(|id| RepositoryEvent {
                        repository: id.to_string(),
                        kind: RepositoryEventKind::Vanished,
                    }),
            );
        }
        // The labels past a repository's first 100 are compared at the collection-listing
        // cadence alone, as GitHub's are.
        let listing = known.collections_due.unwrap_or(false);
        if listing {
            let newest = listed.repositories.iter();
            let newest = newest.filter_map(|of| Some((of.id, of.labels_updated_beyond?)));
            next.list_beyond(newest.collect());
        } else {
            next.keep_beyond(&previous);
        }
        for repository in &listed.repositories {
            // The issues of a repository these marks don't know are read whole after them, with
            // their relations.
            let mut newest = previous
                .relations(repository.id)
                .unwrap_or(repository.relation_change);
            if known.relations_due.unwrap_or(false) && newest < repository.relation_change {
                let found;
                (found, newest) = self.relations_changed(repository, newest).await;
                changed.extend(found);
            }
            next.record_relations(repository.id, newest);
        }
        let repositories = listed
            .repositories
            .into_iter()
            .map(|repository| {
                let standing = cursor::Standing::new(
                    &repository.name,
                    repository.archived,
                    repository.visibility,
                );
                if cursor.is_some() {
                    events.extend(previous.events(repository.id, &standing).into_iter().map(
                        |kind| RepositoryEvent {
                            repository: repository.id.to_string(),
                            kind,
                        },
                    ));
                }
                next.record_standing(repository.id, standing);
                let pushed_at = repository.pushed_at;
                let issue_count = repository.issue_count;
                let refs_moved = previous.moved(repository.id, pushed_at);
                let key = repository.id.to_string();
                let count: u64 = known
                    .counts
                    .iter()
                    .filter(|count| count.repository == key && count.kind == ObjectKind::Issue)
                    .map(|count| count.count)
                    .sum();
                let counted = repository.issue_count == count
                    || previous.explained(repository.id) == Some(repository.issue_count);
                if previous.issues_moved(repository.id, repository.issues_updated_at) || !counted {
                    changed.push(Changed {
                        repository: key.clone(),
                        kind: ObjectKind::Issue,
                        issues: Vec::new(),
                    });
                }
                let labels = (repository.label_count, repository.labels_updated_at);
                let milestones = (repository.milestone_count, repository.milestones_updated_at);
                let beyond = repository.labels_updated_beyond;
                if previous.labels_moved(repository.id, labels)
                    || listing && previous.labels_edited_beyond(repository.id, beyond)
                {
                    changed.push(Changed {
                        repository: key.clone(),
                        kind: ObjectKind::Label,
                        issues: Vec::new(),
                    });
                }
                if previous.milestones_moved(repository.id, milestones) {
                    changed.push(Changed {
                        repository: key.clone(),
                        kind: ObjectKind::Milestone,
                        issues: Vec::new(),
                    });
                }
                let releases = (repository.release_count, repository.releases_updated_at);
                if previous.releases_moved(repository.id, releases) {
                    changed.push(Changed {
                        repository: key,
                        kind: ObjectKind::Release,
                        issues: Vec::new(),
                    });
                }
                next.record_collections(repository.id, labels, milestones, releases);
                next.record(
                    repository.id,
                    pushed_at,
                    repository.issues_updated_at,
                    repository.issue_count,
                );
                let size = repository.size;
                Swept {
                    repository: self.canonical(repository),
                    pushed_at,
                    size,
                    refs_moved,
                    issue_count: Some(issue_count),
                }
            })
            .collect();
        Ok(Detection {
            namespace_id: listed.namespace.id,
            repositories,
            changed,
            events,
            cursor: next.encode(),
        })
    }

    /// A source repository the sweep no longer finds, by its id and the path it last had,
    /// wherever it is now: the old path's redirect followed, or the repository looked up by
    /// its id. One that can't be read either way is `not_found` while its namespace can be,
    /// deleted or out of the token's reach, and `no_access` when the namespace can't be read
    /// either (ENG-63).
    pub(crate) async fn read_repository(
        &self,
        key: &str,
        path: &RepositoryPath,
    ) -> Result<Repository, Outcome> {
        let url = self.api(["repositories", &path.owner, &path.name]);
        let response = self.exchange(Method::GET, url.clone(), None::<&()>).await?;
        let found: Option<api::Repository> = match response.status() {
            status if status.is_success() => Some(crate::decode(response.body())?),
            StatusCode::MOVED_PERMANENTLY => {
                let location = response
                    .headers()
                    .get(http::header::LOCATION)
                    .and_then(|location| location.to_str().ok())
                    .and_then(|location| url.join(location).ok())
                    .ok_or_else(|| {
                        Outcome::from(Unreadable::MissingField {
                            field: "Location".into(),
                        })
                    })?;
                present(self.get(location).await)?
            }
            status => present(Err(crate::outcome_of(
                status,
                response.headers(),
                response.body(),
            )))?,
        };
        let found = match found {
            Some(found) if found.id.to_string() == key => Some(found),
            // Another repository holds the path now: the one asked for is looked up by id.
            _ => present(self.get(self.api(["repository-ids", key])).await)?,
        };
        match found {
            Some(found) if found.id.to_string() == key => Ok(self.canonical(found)),
            _ => {
                let namespace = self.api(["namespaces", &path.owner]);
                match self.get::<api::Namespace>(namespace).await {
                    Ok(_) => Err(Outcome::NotFound),
                    Err(Outcome::NotFound | Outcome::NoAccess) => Err(Outcome::NoAccess),
                    Err(outcome) => Err(outcome),
                }
            }
        }
    }

    /// Deletes the replica, found by its key wherever its path is now: one already gone is
    /// `not_found`, and the forge refuses an account that doesn't own its namespace.
    pub(crate) async fn delete_repository(&self, replica: ReplicaKey) -> Result<Written, Outcome> {
        let path = self.locate(&replica).await?;
        let url = self.api(["repositories", &path.owner, &path.name]);
        self.send(Method::DELETE, url, None::<&()>).await?;
        Ok(Written {
            dropped: Vec::new(),
            unfinished: None,
            key: ReplicaKey {
                key: replica.key,
                path,
            },
            degraded: Vec::new(),
            copy: None,
            url: None,
            fingerprint: None,
            failed_escapes: Vec::new(),
        })
    }

    /// The replica itself, as the forge stores it: its fields the engine writes, and its path
    /// now. It is found by its key, so that another repository at the path it was recorded at
    /// is never taken for it.
    pub(crate) async fn read_replica(
        &self,
        replica: &ReplicaKey,
    ) -> Result<ReplicaRepository, Outcome> {
        let url = self.api(["repository-ids", &replica.key]);
        let stored: api::Repository = self.get(url).await?;
        Ok(ReplicaRepository {
            namespace: None,
            path: Some(RepositoryPath {
                owner: stored.owner,
                name: stored.name.clone(),
            }),
            name: stored.name,
            visibility: stored.visibility,
            archived: Some(stored.archived),
            object_format: Some(stored.object_format),
            default_branch: stored.default_branch,
            features_off: None,
            description: stored.description,
            topics: stored.topics,
        })
    }
}

/// The replica's key after a write of it, at the path the answer carries. An answer for
/// another repository, which took the replica's path meanwhile, is `not_found` (ENG-32).
fn key_after(replica: ReplicaKey, edited: &api::Repository) -> Result<ReplicaKey, Outcome> {
    if edited.id.to_string() != replica.key {
        return Err(Outcome::NotFound);
    }
    Ok(ReplicaKey {
        key: replica.key,
        path: RepositoryPath {
            owner: edited.owner.clone(),
            name: edited.name.clone(),
        },
    })
}

/// A read's repository, `None` when the forge answers it isn't there.
fn present(read: Result<api::Repository, Outcome>) -> Result<Option<api::Repository>, Outcome> {
    match read {
        Ok(found) => Ok(Some(found)),
        Err(Outcome::NotFound) => Ok(None),
        Err(outcome) => Err(outcome),
    }
}
