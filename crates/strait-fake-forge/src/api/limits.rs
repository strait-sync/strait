// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What the forge limits, and why it refuses a request where its status alone doesn't say.

use serde::{Deserialize, Serialize};
use strait_sdk::protocol::TextLimit;

/// The limits the forge enforces, or would.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// The largest repository it takes, in bytes, if it has a limit.
    pub repository_size: Option<u64>,
    /// The longest title of an issue or a release it takes, if it has a limit, as GitLab has one
    /// for both. A longer one is refused with `422`, and a release's with a [`Refusal`] naming
    /// [`TITLE_TOO_LONG`].
    #[serde(default)]
    pub title: Option<TextLimit>,
    /// Whether it keeps a longer title cut instead, its ellipsis included, and answers as for any
    /// other, as Forgejo does.
    #[serde(default)]
    pub titles_cut: bool,
    /// The longest milestone title, label name and label description its database takes, in
    /// characters, if it has a limit, as Forgejo's on PostgreSQL: a longer one is answered a bare
    /// `500`.
    #[serde(default)]
    pub column: Option<usize>,
    /// The largest push it takes, in bytes, if it has a limit: a bigger one is refused with
    /// Git's `pack exceeds maximum allowed size`, as GitLab refuses it.
    #[serde(default)]
    pub push_size: Option<u64>,
    /// Whether its probe leaves the push limit out, as GitHub's leaves its own: a push is
    /// then found too big only from its refusal.
    #[serde(default)]
    pub push_size_hidden: bool,
    /// Whether it creates SHA-1 repositories only, as GitLab without its SHA-256 feature
    /// flag: a SHA-256 create is refused with `422`.
    #[serde(default)]
    pub sha1_only: bool,
    /// The most repositories a namespace holds, if it has a limit, as Codeberg's 100: a
    /// create past it is refused with `403` and a [`Refusal`] naming [`NAMESPACE_FULL`].
    #[serde(default)]
    pub repositories: Option<u64>,
    /// Whether it says nothing of that limit, as Forgejo: a create past one is answered a bare
    /// `500`.
    #[serde(default)]
    pub fail_past_repositories: bool,
    /// Whether it runs no Git LFS server, as Forgejo with `LFS_START_SERVER` off: every LFS
    /// request is then `404`, and its probe says so (GIT-24, FJ-10).
    #[serde(default)]
    pub lfs_disabled: bool,
    /// The largest release asset it takes, in bytes, if it has a limit: a bigger one is
    /// refused with `413`.
    #[serde(default)]
    pub asset_size: Option<u64>,
    /// Whether its probe leaves the asset limit out: an asset is then found too big only from
    /// its refusal.
    #[serde(default)]
    pub asset_size_hidden: bool,
    /// Whether it takes no asset's bytes, only links, as Strait treats a GitLab whose uploads'
    /// URLs a rename breaks (SCOPE-11).
    #[serde(default)]
    pub asset_links_only: bool,
    /// The largest attachment it takes, in bytes, if it has a limit: a bigger one is refused
    /// with `413`.
    #[serde(default)]
    pub attachment_size: Option<u64>,
    /// Whether it takes no attachment at all, as Forgejo with `[attachment] ENABLED` off.
    #[serde(default)]
    pub attachments_disabled: bool,
    /// Whether the URL it answers for an attachment is one a rename breaks, as GitLab's below
    /// 17.1: the connector then says it can't write them (SCOPE-11).
    #[serde(default)]
    pub attachments_unwritable: bool,
    /// Whether it ignores a closed milestone put on an issue, which keeps the one it had, as
    /// GitLab does (GL-37): its probe says so.
    #[serde(default)]
    pub closed_milestones_ignored: bool,
    /// Whether its probe says it lists an object kind's keys without their content, as
    /// GitHub's GraphQL does.
    #[serde(default)]
    pub keys_only: bool,
    /// Whether the storage answers each download with `429`.
    #[serde(skip)]
    pub storage_throttled: bool,
    /// The forge's version, if it reports one. It is served with the limits, so that a
    /// probe costs no request more for it.
    #[serde(default)]
    pub version: Option<String>,
}

/// Why the forge refused a request, where its status alone doesn't say.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub reason: String,
    /// For [`MISSING_SCOPE`], the scopes of which the token lacks at least one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
}

/// The reason a write the token lacks a scope for is refused with, `403`.
pub const MISSING_SCOPE: &str = "missing_scope";

/// The forge's token scopes, its closed list: a refusal names only these.
pub const TOKEN_SCOPES: [&str; 4] = [
    "read:repository",
    "write:repository",
    "read:issue",
    "write:issue",
];

/// The reason a create past [`Limits::repositories`] is refused with.
pub const NAMESPACE_FULL: &str = "namespace_full";

/// The reason a release whose title is past [`Limits::title`] is refused with.
pub const TITLE_TOO_LONG: &str = "title_too_long";

/// The reason an asset of a type the forge refuses is refused with, as Forgejo's
/// `[repository.release] ALLOWED_TYPES`, which no endpoint tells.
pub const ASSET_TYPE: &str = "asset_type";

/// The reason an attachment of a type the forge refuses is refused with, as Forgejo's
/// `[attachment] ALLOWED_TYPES`.
pub const ATTACHMENT_TYPE: &str = "attachment_type";
