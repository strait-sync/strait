// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Repositories: swept from the fake forge as a source, with what changed in them since the
//! cursor, and created, updated and read as replicas on it as a destination.

use http::Method;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{Features, ObjectKind, Origin, Repository, Visibility};
use strait_sdk::protocol::{
    Changed, Cursor, Detection, Known, Namespace, Outcome, ReplicaKey, ReplicaRepository,
    ReplicaSettings, RepositoryPath, Swept, Written,
};

use crate::{FakeForge, api, cursor};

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
        let created: api::Repository = self.call(Method::POST, url, Some(&create)).await?;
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
            fingerprint: None,
        })
    }

    /// Sets the replica's visibility, or whether it is archived, as the mask names them,
    /// and reads back what the forge kept: a forge forcing private repositories keeps a
    /// widened one private, and its visibility is reported dropped.
    pub(crate) async fn update_repository(
        &self,
        replica: ReplicaKey,
        repository: ReplicaRepository,
        mask: FieldMask<'_>,
    ) -> Result<Written, Outcome> {
        let url = self.api(["repositories", &replica.path.owner, &replica.path.name]);
        let edit = api::EditRepository {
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
        let dropped = if mask.has("visibility") && edited.visibility != repository.visibility {
            vec!["visibility".to_string()]
        } else {
            Vec::new()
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

    /// Every feature off, and the source's URL as the website. Setting the same values
    /// again changes nothing, so a replayed write converges. Returns the fields the forge
    /// didn't keep as sent: a website over [`api::WEBSITE_LIMIT`] is dropped, a loss that
    /// depends on the URL's length and so on the object (ENG-39).
    pub(crate) async fn write_settings(
        &self,
        replica: &RepositoryPath,
        settings: ReplicaSettings,
    ) -> Result<Vec<String>, Outcome> {
        let url = self.api(["repositories", &replica.owner, &replica.name]);
        let edit = api::EditRepository {
            features_off: settings.features_off.then_some(true),
            website: settings.signpost.clone(),
            ..api::EditRepository::default()
        };
        let edited: api::Repository = self.call(Method::PATCH, url, Some(&edit)).await?;
        let mut degraded = Vec::new();
        if settings.signpost.is_some() && edited.website != settings.signpost {
            degraded.push("signpost".to_string());
        }
        Ok(degraded)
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
    /// has its labels or milestones reported changed.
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
        let repositories = listed
            .repositories
            .into_iter()
            .map(|repository| {
                let pushed_at = repository.pushed_at;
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
                    });
                }
                let labels = (repository.label_count, repository.labels_updated_at);
                let milestones = (repository.milestone_count, repository.milestones_updated_at);
                if previous.labels_moved(repository.id, labels) {
                    changed.push(Changed {
                        repository: key.clone(),
                        kind: ObjectKind::Label,
                    });
                }
                if previous.milestones_moved(repository.id, milestones) {
                    changed.push(Changed {
                        repository: key,
                        kind: ObjectKind::Milestone,
                    });
                }
                next.record_collections(repository.id, labels, milestones);
                next.record(
                    repository.id,
                    pushed_at,
                    repository.issues_updated_at,
                    repository.issue_count,
                );
                Swept {
                    repository: self.canonical(repository),
                    pushed_at,
                    refs_moved,
                }
            })
            .collect();
        Ok(Detection {
            namespace_id: listed.namespace.id,
            repositories,
            changed,
            events: Vec::new(),
            cursor: next.encode(),
        })
    }

    /// The replica itself, as the forge stores it: another repository at its path is
    /// `not_found`.
    pub(crate) async fn read_replica(
        &self,
        replica: &ReplicaKey,
    ) -> Result<ReplicaRepository, Outcome> {
        let url = self.api(["repositories", &replica.path.owner, &replica.path.name]);
        let stored: api::Repository = self.get(url).await?;
        // Another repository at the replica's path is not the replica.
        if stored.id.to_string() != replica.key {
            return Err(Outcome::NotFound);
        }
        Ok(ReplicaRepository {
            namespace: None,
            name: stored.name,
            visibility: stored.visibility,
            archived: Some(stored.archived),
            object_format: Some(stored.object_format),
            default_branch: stored.default_branch,
            description: None,
            topics: Vec::new(),
        })
    }
}
