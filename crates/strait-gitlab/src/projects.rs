// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GitLab's projects as its API holds them: the structs its answers are read into, and the
//! project endpoints the `gitlab` crate can't say (GL-1). Its `CreateProject` takes no
//! object format and no package registry level, and its `EditProject` neither that level
//! nor an empty list of topics. Every other project request is the crate's.

use gitlab::api::endpoint_prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use strait_sdk::model::{ObjectFormat, Visibility};
use strait_sdk::protocol::{CopyKey, Outcome, ReplicaKey, RepositoryPath, Unreadable};

/// A project, as every project endpoint answers it. Its visibility and its archived flag
/// must be stated: neither is ever guessed.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Project {
    pub(crate) id: u64,
    pub(crate) path: String,
    pub(crate) namespace: ProjectNamespace,
    pub(crate) visibility: ProjectVisibility,
    pub(crate) archived: bool,
    pub(crate) default_branch: Option<String>,
    pub(crate) description: Option<String>,
    #[serde(default)]
    pub(crate) topics: Vec<String>,
    /// Left out by a GitLab that has no SHA-256 repositories.
    pub(crate) repository_object_format: Option<String>,
    /// When the project was marked for deletion: GitLab keeps it a while, under another
    /// path.
    pub(crate) marked_for_deletion_on: Option<String>,
}

/// The group a project is in.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct ProjectNamespace {
    pub(crate) full_path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ProjectVisibility {
    Private,
    Internal,
    Public,
}

impl From<ProjectVisibility> for Visibility {
    fn from(visibility: ProjectVisibility) -> Self {
        match visibility {
            ProjectVisibility::Private => Visibility::Private,
            ProjectVisibility::Internal => Visibility::Internal,
            ProjectVisibility::Public => Visibility::Public,
        }
    }
}

impl Project {
    /// The replica's key: the project's id, and the path it is at now.
    pub(crate) fn key(&self) -> ReplicaKey {
        ReplicaKey {
            key: self.id.to_string(),
            path: RepositoryPath {
                owner: self.namespace.full_path.clone(),
                name: self.path.clone(),
            },
        }
    }

    /// The project's object format; one Strait doesn't know can't be read.
    pub(crate) fn object_format(&self) -> Result<Option<ObjectFormat>, Outcome> {
        match self.repository_object_format.as_deref() {
            None => Ok(None),
            Some("sha1") => Ok(Some(ObjectFormat::Sha1)),
            Some("sha256") => Ok(Some(ObjectFormat::Sha256)),
            Some(_) => Err(Outcome::from(Unreadable::MissingField {
                field: "repository_object_format".into(),
            })),
        }
    }

    /// Whether the project is gone but for GitLab's grace before it deletes it: never a
    /// replica (GL-19).
    pub(crate) fn pending_deletion(&self) -> bool {
        self.marked_for_deletion_on.is_some()
    }
}

/// The id a replica is keyed by.
pub(crate) fn id_of(replica: &ReplicaKey) -> Result<u64, Outcome> {
    replica.key.parse().map_err(|_| Outcome::ProtocolError {
        detail: "a replica's key isn't a GitLab project id".into(),
    })
}

/// The copy a write or a read of a `kind` names, with its id, by which GitLab finds it.
pub(crate) fn identified(copy: Option<CopyKey>, kind: &str) -> Result<(CopyKey, u64), Outcome> {
    let id = copy.as_ref().and_then(|copy| copy.key.parse().ok());
    copy.zip(id).ok_or_else(|| Outcome::ProtocolError {
        detail: format!("a {kind}'s copy names no id"),
    })
}

/// The features Strait turns off on a replica (GL-14, ENG-67): CI, Pages, packages, the
/// container registry, the wiki and merge requests. A create leaves the package registry on
/// unless `packages_enabled` says so too.
fn features_off() -> Value {
    json!({
        "builds_access_level": "disabled",
        "pages_access_level": "disabled",
        "package_registry_access_level": "disabled",
        "packages_enabled": false,
        "container_registry_access_level": "disabled",
        "wiki_access_level": "disabled",
        "merge_requests_access_level": "disabled",
    })
}

/// `POST /projects`: an empty project in a group, never one made from a template or an
/// import (GL-14).
#[derive(Debug)]
pub(crate) struct CreateProject<'a> {
    pub(crate) namespace_id: u64,
    pub(crate) path: &'a str,
    pub(crate) visibility: Visibility,
    pub(crate) object_format: ObjectFormat,
    pub(crate) default_branch: Option<&'a str>,
    /// Every feature off from the start, so that there is no moment a replica has one.
    pub(crate) features_off: bool,
}

impl Endpoint for CreateProject<'_> {
    fn method(&self) -> Method {
        Method::POST
    }

    fn endpoint(&self) -> Cow<'static, str> {
        "projects".into()
    }

    fn body(&self) -> Result<Option<(&'static str, Vec<u8>)>, BodyError> {
        let mut body = if self.features_off {
            features_off()
        } else {
            json!({})
        };
        body["name"] = json!(self.path);
        body["path"] = json!(self.path);
        body["namespace_id"] = json!(self.namespace_id);
        body["visibility"] = json!(self.visibility.to_string());
        body["repository_object_format"] = json!(match self.object_format {
            ObjectFormat::Sha1 => "sha1",
            ObjectFormat::Sha256 => "sha256",
        });
        if let Some(branch) = self.default_branch {
            body["default_branch"] = json!(branch);
        }
        JsonParams::into_body(&body)
    }
}

/// `PUT /projects/:id`: the features of a replica turned off (GL-14, GL-15, GIT-24), those
/// asked for and nothing else.
#[derive(Debug)]
pub(crate) struct TurnOff {
    pub(crate) project: u64,
    pub(crate) features: bool,
    pub(crate) forking: bool,
    pub(crate) lfs: bool,
}

impl Endpoint for TurnOff {
    fn method(&self) -> Method {
        Method::PUT
    }

    fn endpoint(&self) -> Cow<'static, str> {
        format!("projects/{}", self.project).into()
    }

    fn body(&self) -> Result<Option<(&'static str, Vec<u8>)>, BodyError> {
        let mut body = if self.features {
            features_off()
        } else {
            json!({})
        };
        if self.forking {
            body["forking_access_level"] = json!("disabled");
        }
        if self.lfs {
            body["lfs_enabled"] = json!(false);
        }
        JsonParams::into_body(&body)
    }
}

/// `PUT /projects/:id`: a replica's description and topics, those given. No topics clears
/// them.
#[derive(Debug)]
pub(crate) struct Describe<'a> {
    pub(crate) project: u64,
    pub(crate) description: Option<&'a str>,
    pub(crate) topics: Option<&'a [String]>,
}

impl Endpoint for Describe<'_> {
    fn method(&self) -> Method {
        Method::PUT
    }

    fn endpoint(&self) -> Cow<'static, str> {
        format!("projects/{}", self.project).into()
    }

    fn body(&self) -> Result<Option<(&'static str, Vec<u8>)>, BodyError> {
        let mut body = json!({});
        if let Some(description) = self.description {
            body["description"] = json!(description);
        }
        if let Some(topics) = self.topics {
            body["topics"] = json!(topics);
        }
        JsonParams::into_body(&body)
    }
}
