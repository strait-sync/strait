// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What the forge answers of the texts a namespace holds, and of a commit.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::User;

/// An issue, a comment or a release a search found, whichever repository of the namespace
/// holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub id: u64,
    /// An issue's number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
    /// Its repository, by its id, its owner and its name.
    pub repository: u64,
    pub owner: String,
    pub name: String,
    #[serde(default)]
    pub author: Option<User>,
    #[serde(default)]
    pub body: Option<String>,
    /// Never before it was created: `created_at` may be, once an owner sets it.
    pub updated_at: Timestamp,
}

/// A commit, by the ref that points at it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commit {
    pub message: String,
}
