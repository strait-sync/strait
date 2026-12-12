// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The canonical model: the forge-independent objects every connector translates to and
//! from (ADR 0004). Only repositories so far.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// The kinds of objects Strait syncs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectKind {
    Repository,
}

impl ObjectKind {
    /// The kind's name, as it is written in the sync state and in origin markers.
    pub fn as_str(self) -> &'static str {
        match self {
            ObjectKind::Repository => "repository",
        }
    }

    /// The kind a name written by [`ObjectKind::as_str`] stands for.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "repository" => Some(ObjectKind::Repository),
            _ => None,
        }
    }
}

/// The home of one object: the forge instance it belongs to and its native key there,
/// the most stable id the forge has, never a number or a path (ADR 0004, GH-28).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Origin {
    /// The Strait-assigned instance id: the instance's key in the configuration.
    pub instance: String,
    pub kind: ObjectKind,
    pub key: String,
}

/// A repository's visibility on its own forge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    Public,
    Internal,
    Private,
}

/// A Git object format. Commit ids are identical on every side, so a replica always takes
/// its source's (GIT-25).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectFormat {
    Sha1,
    Sha256,
}

impl ObjectFormat {
    /// The name `git` and the forges use for it.
    pub fn as_str(self) -> &'static str {
        match self {
            ObjectFormat::Sha1 => "sha1",
            ObjectFormat::Sha256 => "sha256",
        }
    }
}

/// The source's repository features.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Features {
    pub issues: bool,
    pub wiki: bool,
    pub projects: bool,
    pub discussions: bool,
}

/// A source repository as a canonical snapshot (GH-35).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repository {
    pub origin: Origin,
    /// The login of the organization that owns it.
    pub owner: String,
    pub name: String,
    pub visibility: Visibility,
    pub default_branch: Option<String>,
    pub archived: bool,
    pub template: bool,
    pub fork_of: Option<Origin>,
    pub topics: Vec<String>,
    pub description: Option<String>,
    pub homepage: Option<String>,
    pub features: Features,
    pub object_format: ObjectFormat,
    pub created_at: Timestamp,
}
