// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The probe of a destination group: the account the token is, from `GET /user`, which
//! answers for a group access token too; the group at the configured path, a subgroup's full
//! path included; and the account's role there, inherited ones counted.
//!
//! It names that role (GL-6) and reports what it makes lower than full (GL-8, GL-16, GL-20),
//! what the instance says of itself, its limits and what its version makes lower
//! ([`crate::instance`]), and the milestone fields GitLab has no place for (GL-37). The
//! connector reports; the engine refuses a role below the one it needs (GL-7, SCOPE-3).
//!
//! The container probe reads one project's features (GL-13).

use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::sync::{Mutex, PoisonError};

use gitlab::api::groups::Group as GetGroup;
use gitlab::api::groups::members::AllGroupMembers;
use gitlab::api::projects::Project as GetProject;
use gitlab::api::users::CurrentUser;
use serde::Deserialize;
use serde_json::Value;
use strait_sdk::model::{ObjectFormat, ObjectKind, Visibility};
use strait_sdk::protocol::{
    Account, AccountRole, CapabilityLevel, CapabilityReason, FeatureAccess, FeatureAccessLevel,
    KindFields, LowerCapability, Namespace, NamespaceKind, Outcome, Probe, ProbeContainer,
    ProbedContainer, ProbedNamespace, TextLimit, TextUnit,
};

use crate::client::{Client, decode};
use crate::instance::Instance;
use crate::projects::{Project, id_of};
use crate::repositories::built;

/// The capability of widening and narrowing a replica, which takes Owner (GL-16).
pub(crate) const VISIBILITY: &str = "repository.visibility";
/// The capability of archiving a replica, which takes Owner (GL-16).
pub(crate) const ARCHIVING: &str = "repository.archived";
/// The capability of deleting a replica, which takes Owner (GL-20).
pub(crate) const DELETE: &str = "repository.delete";
/// The capability of an issue's source number, its `iid` here, which takes Owner (GL-8).
pub(crate) const ISSUE_NUMBER: &str = "issue.number";
/// The capability of an issue's own date, which takes Owner (GL-8).
pub(crate) const ISSUE_DATE: &str = "issue.created_at";
/// The capability of a comment's own date, which takes Owner (GL-8).
pub(crate) const COMMENT_DATE: &str = "comment.created_at";

/// What takes Owner on the group, and how far below full it is without. GitLab refuses the
/// first three, and drops a number or a date it doesn't let an account set without a word,
/// so the role decides before anything is written (GL-8, ADR 0010).
pub(crate) const TAKING_OWNER: [(&str, CapabilityLevel); 6] = [
    (VISIBILITY, CapabilityLevel::NotHeld),
    (ARCHIVING, CapabilityLevel::NotHeld),
    (DELETE, CapabilityLevel::Degraded),
    (ISSUE_NUMBER, CapabilityLevel::NotHeld),
    (ISSUE_DATE, CapabilityLevel::NotHeld),
    (COMMENT_DATE, CapabilityLevel::NotHeld),
];

/// The fields of a milestone GitLab holds nothing of: it numbers and dates each itself, and
/// states no closing date (GL-37).
const MILESTONE_LOSSES: [&str; 3] = ["number", "created_at", "closed_at"];

/// The longest title GitLab takes, an issue's or a release's: it refuses a longer one (GL-23,
/// GL-29).
pub(crate) const TITLE_LIMIT: TextLimit = TextLimit {
    max: NonZeroU64::new(255).unwrap(),
    unit: TextUnit::CodePoints,
};

/// GitLab's access levels for the roles that matter here.
const MAINTAINER: u64 = 40;
const OWNER: u64 = 50;

/// GitLab's roles, by their access levels, the highest first. A custom role has the level of
/// the one it is based on, and is named as that one: its own name was given by a person.
pub(crate) const ROLES: [(u64, &str); 8] = [
    (OWNER, "Owner"),
    (MAINTAINER, "Maintainer"),
    (30, "Developer"),
    (25, "Security Manager"),
    (20, "Reporter"),
    (15, "Planner"),
    (10, "Guest"),
    (5, "Minimal Access"),
];

/// A project's features that have an access level of their own, by GitLab's names, each in
/// its `<feature>_access_level` field (GL-13).
pub(crate) const FEATURES: [&str; 19] = [
    "issues",
    "repository",
    "merge_requests",
    "forking",
    "wiki",
    "builds",
    "snippets",
    "pages",
    "analytics",
    "container_registry",
    "package_registry",
    "security_and_compliance",
    "releases",
    "environments",
    "feature_flags",
    "infrastructure",
    "monitor",
    "model_experiments",
    "model_registry",
];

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

    /// Whether the group at `path` answers now.
    pub(crate) async fn seen(&self, client: &Client, path: &str) -> Result<bool, Outcome> {
        Ok(self.find(client, path).await?.is_some())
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
    let mut lower = Vec::new();
    if level.is_some_and(|level| level < OWNER) {
        lower
            .extend(TAKING_OWNER.map(|(name, level)| lowered(name, level, CapabilityReason::Role)));
    }
    let instance = Instance::read(client, group.as_ref().map(|group| group.id)).await?;
    lower.extend(instance.lower());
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
        role: level.map(role),
        expires_at: instance.expires_at,
        tier: instance.tier.map(|tier| tier.name().to_string()),
        bucket_limits: instance.bucket_limits(client.api_limit()),
        // GitLab's GraphQL selects the fields it answers (GL-11); a replica can be read
        // whole, so a drift check is possible, and the engine never runs one (ENG-34).
        keys_only: Some(true),
        drift_check: Some(true),
        lower,
        // From the tightest (GL-9). A group's own visibility caps its projects': a wider one
        // is dropped as it is written.
        visibilities: vec![
            Visibility::Private,
            Visibility::Internal,
            Visibility::Public,
        ],
        repository_size_limit: instance.repository_size_limit(),
        push_size_limit: instance.push_size_limit(),
        // SHA-256 repositories are behind a flag, off by default, that no endpoint reports.
        object_formats: vec![ObjectFormat::Sha1],
        attachments: instance.attachments(),
        asset_size_limit: instance.asset_size_limit(),
        title_limit: Some(TITLE_LIMIT),
        // A destination only, it reads no object as a source.
        readable: Vec::new(),
        degraded: vec![
            KindFields {
                kind: ObjectKind::Milestone,
                fields: MILESTONE_LOSSES.map(str::to_string).to_vec(),
            },
            // An upload has the date Strait uploads it on (ADR 0014).
            KindFields {
                kind: ObjectKind::Asset,
                fields: vec!["created_at".to_string()],
            },
        ],
        // GitLab has no prerelease (ADR 0014).
        rendered: vec![KindFields {
            kind: ObjectKind::Release,
            fields: vec!["prerelease".to_string()],
        }],
        version: instance.version,
    })
}

/// The role of an access level in the group, and the least one a destination takes there
/// (GL-7).
fn role(level: u64) -> AccountRole {
    let held = ROLES.iter().find(|(least, _)| level >= *least);
    AccountRole {
        held: held.map(|(_, name)| name.to_string()),
        needed: "Maintainer".to_string(),
    }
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

/// The container probe of one replica: the access level of each of its features (GL-13),
/// its issues' among them. A role in the group holds in each of its projects, so the
/// namespace probe's says who may push.
pub(crate) async fn container(
    client: &Client,
    arguments: ProbeContainer,
) -> Result<ProbedContainer, Outcome> {
    let get = GetProject::builder()
        .project(id_of(&arguments.replica)?)
        .build();
    let answer = client.call(&built(get)?).await?;
    if decode::<Project>(&answer)?.pending_deletion() {
        return Err(Outcome::NotFound);
    }
    let features = features(&decode(&answer)?);
    let issues = features.iter().find(|held| held.feature == "issues");
    Ok(ProbedContainer {
        push: None,
        role: None,
        admin: None,
        issues: issues.map(|held| held.access != FeatureAccessLevel::Disabled),
        features,
        issue_dependencies: None,
        lower: Vec::new(),
    })
}

/// The features a project states the access level of, in the order of the list. One GitLab
/// leaves out, or a level the protocol doesn't have, is left out.
fn features(project: &BTreeMap<String, Value>) -> Vec<FeatureAccess> {
    FEATURES
        .iter()
        .filter_map(|feature| {
            let access = match project.get(&access_level_of(feature))?.as_str()? {
                "disabled" => FeatureAccessLevel::Disabled,
                "private" => FeatureAccessLevel::Private,
                "enabled" => FeatureAccessLevel::Enabled,
                "public" => FeatureAccessLevel::Public,
                _ => return None,
            };
            Some(FeatureAccess {
                feature: feature.to_string(),
                access,
            })
        })
        .collect()
}

/// The field a project states a feature's access level in.
pub(crate) fn access_level_of(feature: &str) -> String {
    format!("{feature}_access_level")
}

pub(crate) fn lowered(
    capability: &str,
    level: CapabilityLevel,
    reason: CapabilityReason,
) -> LowerCapability {
    LowerCapability {
        capability: capability.to_string(),
        level,
        reason,
    }
}
