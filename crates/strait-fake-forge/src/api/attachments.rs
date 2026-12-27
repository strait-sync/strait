// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Attachments, as the forge answers them.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// A file the forge holds for the bodies that embed it, by its URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub id: u64,
    pub name: String,
    pub size: u64,
    pub created_at: Timestamp,
    /// The issue, by its number, or the comment whose list it is in; neither for one its
    /// repository holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<u64>,
    /// Its URL on what the forge takes for its own address, which isn't the one it answers at,
    /// as Forgejo's behind a proxy its `ROOT_URL` doesn't name.
    pub url: String,
}

/// What an attachment is created with, in the query of its upload: its bytes are the body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateAttachment {
    pub name: String,
}

/// Where an attachment's bytes are, as the object that embeds it answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedAttachment {
    pub name: String,
    pub url: String,
}
