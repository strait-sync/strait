// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `[syncs.<key>]`: a source namespace and the destinations it is copied to, and how Strait
//! protects the replicas it creates there (CLI-8, CLI-9).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use strait_sdk::model::Visibility;
use strait_sdk::protocol::{Namespace, NamespaceKind};

use super::schema::{Keep, Level, Size, one_namespace};
use super::selection::Rule;
use super::written::{KeepTips, size};

/// One source namespace and the destinations it is copied to (CLI-8).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Sync {
    /// The namespace it copies.
    pub source: Endpoint,
    /// The bytes of LFS objects Strait may download from the source namespace in one
    /// billing month, 5 GiB by default: GitHub bills them to the namespace, whose own
    /// developers draw on the same quota (CLI-8, GIT-22).
    #[serde(default = "Sync::default_lfs_allowance", deserialize_with = "size")]
    #[schemars(with = "Size", extend("default" = "5GiB"))]
    pub lfs_allowance: u64,
    /// The namespaces that receive a replica of each repository, by a name you choose and
    /// never change (CLI-9, CLI-12).
    #[serde(default)]
    pub destinations: BTreeMap<String, Destination>,
}

impl Sync {
    /// Half GitHub Free's monthly LFS bandwidth (ADR 0010).
    pub const DEFAULT_LFS_ALLOWANCE: u64 = 5 << 30;

    fn default_lfs_allowance() -> u64 {
        Sync::DEFAULT_LFS_ALLOWANCE
    }
}

/// A source: a namespace on a forge, reached with a credential (CLI-8).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("oneOf" = one_namespace()))]
pub struct Endpoint {
    /// The credential that reads it.
    pub credential: String,
    /// An organization's login; exactly one of `org` and `user` is set.
    pub org: Option<String>,
    /// A user's login, for their personal namespace.
    pub user: Option<String>,
}

/// A destination: a namespace on a forge, reached with a credential, and how Strait
/// protects the replicas it creates there (CLI-9).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("oneOf" = one_namespace()))]
pub struct Destination {
    /// The credential that writes it.
    pub credential: String,
    /// An organization's login, or a GitLab group's path; exactly one of `org` and `user`
    /// is set.
    pub org: Option<String>,
    /// A user's login, for their personal namespace.
    pub user: Option<String>,
    /// The loosest visibility the replicas take, `private` unless set; a Codeberg
    /// destination must set it, to `public` (ENG-60).
    // See `Destination::ceiling`.
    #[schemars(with = "Option<Level>", extend("default" = "private"))]
    pub ceiling: Option<Visibility>,
    /// The repositories it selects: by default every repository but forks, and on Codeberg
    /// public repositories only (ENG-58).
    // See `Destination::selection`.
    pub include: Option<Vec<Rule>>,
    /// The repositories it leaves out of those `include` selects: forks by default (ENG-58).
    pub exclude: Option<Vec<Rule>>,
    /// Whether a new repository the selection matches is provisioned without being asked
    /// (ENG-58).
    #[serde(default = "on")]
    pub auto_join: bool,
    /// How the replicas are protected.
    #[serde(default)]
    pub protections: Protections,
    /// Whether its replicas take LFS objects: off, none is copied, LFS is turned off on the
    /// replica and pointers are pushed as plain files, a degradation. Fixed for a replica
    /// when it is created (CLI-9, GIT-24).
    #[serde(default = "on")]
    pub lfs: bool,
    /// How long a tip a drift correction overwrote stays on a replica: 90 days by default,
    /// `0` to keep none (GIT-16).
    #[serde(default = "KeepTips::overwritten")]
    #[schemars(with = "Keep", extend("default" = "90d"))]
    pub keep_overwritten_tips: KeepTips,
    /// How long a tip a source force push or deletion replaced stays on a replica: none by
    /// default, `true` for 90 days, or a duration (GIT-17).
    #[serde(default)]
    #[schemars(with = "Keep", extend("default" = false))]
    pub keep_rewritten_tips: KeepTips,
    /// A replica's path on the destination, by its repository's full name on the source or
    /// `id:<n>`: it wins over the one Strait would choose (ENG-66).
    // See `Destination::path_for`.
    #[serde(default)]
    pub paths: BTreeMap<String, String>,
    /// Whether a replica whose source repository was deleted or transferred out is archived
    /// as it goes `orphaned` (ENG-63).
    #[serde(default)]
    pub archive_orphaned: bool,
}

impl Destination {
    /// The path an override names for a source repository (see [`path_for`]).
    pub fn path_for(&self, id: &str, full_name: &str) -> Option<&str> {
        path_for(&self.paths, id, full_name)
    }
}

/// The path `paths` names for a source repository, by its id or, compared without case as
/// the forges compare names, its full name; an id wins over a name.
pub(crate) fn path_for<'a>(
    paths: &'a BTreeMap<String, String>,
    id: &str,
    full_name: &str,
) -> Option<&'a str> {
    let by_id = paths.get(&format!("id:{id}"));
    let by_name = || {
        paths
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(full_name))
            .map(|(_, path)| path)
    };
    by_id.or_else(by_name).map(String::as_str)
}

/// A switch on unless set off.
fn on() -> bool {
    true
}

impl Endpoint {
    /// The namespace the source names.
    pub fn namespace(&self) -> Namespace {
        namespace(&self.org, &self.user).expect("validated: exactly one of org and user")
    }
}

impl Destination {
    /// The namespace the destination names.
    pub fn namespace(&self) -> Namespace {
        namespace(&self.org, &self.user).expect("validated: exactly one of org and user")
    }
}

/// The namespace `org` or `user` names, if exactly one of them is set.
pub(super) fn namespace(org: &Option<String>, user: &Option<String>) -> Option<Namespace> {
    match (org, user) {
        (Some(login), None) => Some(Namespace {
            kind: NamespaceKind::Organization,
            login: login.clone(),
        }),
        (None, Some(login)) => Some(Namespace {
            kind: NamespaceKind::User,
            login: login.clone(),
        }),
        _ => None,
    }
}

/// The protections of the replicas Strait creates, each on unless switched off for the
/// destination (ENG-67, ENG-68, CLI-9). `forking_off` and `branch_protection` are GitLab's:
/// they change nothing on a destination that has neither.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct Protections {
    /// The source's URL where the replica shows a link: Forgejo's website field, GitLab's
    /// custom issue tracker.
    pub signposting: bool,
    /// CI, packages, the wiki and pull or merge requests off.
    pub features_off: bool,
    /// Forking off, where the destination has a switch for it (GL-15).
    pub forking_off: bool,
    /// The default branch's protection kept, opened to Strait's own force pushes, where the
    /// destination protects one; switched off, it is left as the destination made it
    /// (GL-15).
    pub branch_protection: bool,
    /// Every synced issue locked, with the fixed signposting reason where the destination
    /// takes one; switched off, a copy is locked only as its source is (ENG-68, FJ-22).
    pub lock_issues: bool,
    /// Whether a replica is created private and widened last: on unless set, but on
    /// Codeberg (GIT-30).
    // See `Destination::create_private`.
    #[schemars(extend("default" = true))]
    pub create_private: Option<bool>,
}

impl Default for Protections {
    fn default() -> Self {
        Protections {
            signposting: true,
            features_off: true,
            forking_off: true,
            branch_protection: true,
            lock_issues: true,
            create_private: None,
        }
    }
}
