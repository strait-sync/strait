// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The probe of a destination group: the account the token is, from `GET /user`, which
//! answers for a group access token too; the group at the configured path, a subgroup's full
//! path included; and the account's role there, inherited ones counted.
//!
//! It reports what that role makes lower than full (GL-16, GL-20), and the kinds this
//! connector doesn't write yet, not held, so that the engine writes no copy of them and
//! waits for none. The rest of the probe, the token's expiry, the instance's version and
//! limits and each project's own features, comes with #30.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use gitlab::api::groups::Group as GetGroup;
use gitlab::api::groups::members::AllGroupMembers;
use gitlab::api::users::CurrentUser;
use serde::Deserialize;
use strait_sdk::model::{ObjectFormat, ObjectKind, Visibility};
use strait_sdk::protocol::{
    Account, CapabilityLevel, CapabilityReason, LowerCapability, Namespace, NamespaceKind, Outcome,
    Probe, ProbeContainer, ProbedContainer, ProbedNamespace,
};

use crate::client::Client;
use crate::projects::id_of;
use crate::repositories::{built, get};

/// The capability of widening and narrowing a replica, which takes Owner (GL-16).
pub(crate) const VISIBILITY: &str = "repository.visibility";
/// The capability of archiving a replica, which takes Owner (GL-16).
pub(crate) const ARCHIVING: &str = "repository.archived";
/// The capability of deleting a replica, which takes Owner (GL-20).
pub(crate) const DELETE: &str = "repository.delete";

/// The kinds of a source's objects this connector doesn't write yet.
pub(crate) const UNWRITTEN: [ObjectKind; 4] = [
    ObjectKind::Issue,
    ObjectKind::Comment,
    ObjectKind::Label,
    ObjectKind::Milestone,
];

/// GitLab's access levels for the roles that matter here.
const MAINTAINER: u64 = 40;
const OWNER: u64 = 50;

/// The account a token is.
#[derive(Debug, Deserialize)]
struct User {
    id: u64,
    username: String,
}

/// A group.
#[derive(Debug, Deserialize)]
struct Group {
    id: u64,
    full_path: String,
    lfs_enabled: Option<bool>,
}

/// A member of a group.
#[derive(Debug, Deserialize)]
struct Member {
    id: u64,
    access_level: u64,
}

/// The ids of the groups this process asked GitLab for, by their paths: a project is created
/// in a group by its id. Each probe reads its group's again.
#[derive(Debug, Default)]
pub(crate) struct Groups(Mutex<BTreeMap<String, u64>>);

impl Groups {
    /// The id of the group at `path`, asked for once.
    pub(crate) async fn id(&self, client: &Client, path: &str) -> Result<u64, Outcome> {
        let known = self.held().get(path).copied();
        if let Some(id) = known {
            return Ok(id);
        }
        let group = self.find(client, path).await?;
        group.map(|group| group.id).ok_or(Outcome::NotFound)
    }

    /// The group at `path`, or none. GitLab takes a path of digits alone for an id: a group
    /// it answers at another path isn't the one asked for.
    async fn find(&self, client: &Client, path: &str) -> Result<Option<Group>, Outcome> {
        let get = GetGroup::builder().group(path).build();
        let found = match client.get::<Group, _>(&built(get)?).await {
            Ok(group) if group.full_path.eq_ignore_ascii_case(path) => Some(group),
            Ok(_) => None,
            Err(refusal) if refusal.outcome == Outcome::NotFound => None,
            Err(refusal) => return Err(refusal.into()),
        };
        match &found {
            Some(group) => self.held().insert(path.to_string(), group.id),
            None => self.held().remove(path),
        };
        Ok(found)
    }

    fn held(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, u64>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) async fn probe(
    client: &Client,
    groups: &Groups,
    namespace: &Namespace,
) -> Result<Probe, Outcome> {
    if namespace.kind != NamespaceKind::Organization {
        return Err(Outcome::refused(
            "a group: GitLab replicas are projects of one",
        ));
    }
    let user: User = client.get(&built(CurrentUser::builder().build())?).await?;
    let group = groups.find(client, &namespace.login).await?;
    let level = match &group {
        Some(group) => Some(access_level(client, group.id, user.id).await?),
        None => None,
    };
    let mut lower: Vec<LowerCapability> = UNWRITTEN
        .iter()
        .map(|kind| {
            lowered(
                kind.as_str(),
                CapabilityLevel::NotHeld,
                CapabilityReason::Connector,
            )
        })
        .collect();
    if level.is_some_and(|level| level < OWNER) {
        lower.extend([
            lowered(VISIBILITY, CapabilityLevel::NotHeld, CapabilityReason::Role),
            lowered(ARCHIVING, CapabilityLevel::NotHeld, CapabilityReason::Role),
            lowered(DELETE, CapabilityLevel::Degraded, CapabilityReason::Role),
        ]);
    }
    Ok(Probe {
        account: Account {
            id: user.id,
            login: user.username,
        },
        namespace_owner: level.map(|level| level >= OWNER),
        can_create: level.map(|level| level >= MAINTAINER),
        // A replica pushed to with LFS off on its group would refuse every pointer.
        lfs: group.as_ref().and_then(|group| group.lfs_enabled),
        namespace: group.map(|group| ProbedNamespace {
            kind: NamespaceKind::Organization,
            login: group.full_path,
            id: group.id,
            node_id: None,
        }),
        role: None,
        expires_at: None,
        tier: None,
        bucket_limits: Vec::new(),
        asset_size_limit: None,
        version: None,
        keys_only: None,
        drift_check: None,
        lower,
        // From the tightest (GL-9). A group's own visibility caps its projects': a wider one
        // is dropped as it is written.
        visibilities: vec![
            Visibility::Private,
            Visibility::Internal,
            Visibility::Public,
        ],
        repository_size_limit: None,
        push_size_limit: None,
        // SHA-256 repositories are behind a flag, off by default, that no endpoint reports.
        object_formats: vec![ObjectFormat::Sha1],
        attachments: None,
        title_limit: None,
        // A destination only, it reads no object as a source.
        readable: Vec::new(),
        degraded: Vec::new(),
    })
}

/// The account's access level in a group, the highest of those it has there itself, inherits
/// from a group above or gets from an invited group; none is 0.
async fn access_level(client: &Client, group: u64, user: u64) -> Result<u64, Outcome> {
    let members = AllGroupMembers::builder()
        .group(group)
        .user_id(user)
        .build();
    let members: Vec<Member> = client.get(&built(members)?).await?;
    Ok(members
        .iter()
        .filter(|member| member.id == user)
        .map(|member| member.access_level)
        .max()
        .unwrap_or(0))
}

/// The container probe of one replica: whether its issues are on. A role in the group holds
/// in each of its projects, so the namespace probe's says who may push.
pub(crate) async fn container(
    client: &Client,
    arguments: ProbeContainer,
) -> Result<ProbedContainer, Outcome> {
    let project = get(client, id_of(&arguments.replica)?).await?;
    if project.pending_deletion() {
        return Err(Outcome::NotFound);
    }
    Ok(ProbedContainer {
        push: None,
        role: None,
        features: Vec::new(),
        admin: None,
        issues: project.issues_access_level.map(|level| level != "disabled"),
        issue_dependencies: None,
        lower: Vec::new(),
    })
}

fn lowered(capability: &str, level: CapabilityLevel, reason: CapabilityReason) -> LowerCapability {
    LowerCapability {
        capability: capability.to_string(),
        level,
        reason,
    }
}
