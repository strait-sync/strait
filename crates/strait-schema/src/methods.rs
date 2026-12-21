// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Hand-written methods on generated types.

use crate::model::{ObjectFormat, ObjectKind};
use crate::protocol::{CredentialKind, Manifest, NamespaceKind, Outcome, Unreadable};

impl ObjectKind {
    /// The kind's name, as it is written in the sync state and in origin markers.
    pub fn as_str(self) -> &'static str {
        match self {
            ObjectKind::Repository => "repository",
            ObjectKind::Issue => "issue",
            ObjectKind::Milestone => "milestone",
            ObjectKind::Comment => "comment",
            ObjectKind::Label => "label",
        }
    }

    /// The kind a name written by [`ObjectKind::as_str`] stands for.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "repository" => Some(ObjectKind::Repository),
            "issue" => Some(ObjectKind::Issue),
            "milestone" => Some(ObjectKind::Milestone),
            "comment" => Some(ObjectKind::Comment),
            "label" => Some(ObjectKind::Label),
            _ => None,
        }
    }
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

impl NamespaceKind {
    /// The kind's name, as it is written in the sync state.
    pub fn as_str(self) -> &'static str {
        match self {
            NamespaceKind::Organization => "organization",
            NamespaceKind::User => "user",
        }
    }

    /// The configuration key that names a namespace of this kind (CLI-8, CLI-9).
    pub fn config_key(self) -> &'static str {
        match self {
            NamespaceKind::Organization => "org",
            NamespaceKind::User => "user",
        }
    }
}

impl Manifest {
    /// The credential kind with this name, if the connector accepts it.
    pub fn credential_kind(&self, name: &str) -> Option<&CredentialKind> {
        self.credential_kinds.iter().find(|kind| kind.name == name)
    }
}

impl Outcome {
    /// A refusal for what the account lacks, naming no token scope.
    pub fn refused(lacking: impl Into<String>) -> Self {
        Outcome::Refused {
            lacking: lacking.into(),
            token_scopes: Vec::new(),
        }
    }
}

impl From<Unreadable> for Outcome {
    fn from(unreadable: Unreadable) -> Self {
        Outcome::UnreadableResponse { unreadable }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kind_s_name_is_its_schema_value() {
        for kind in [
            ObjectKind::Repository,
            ObjectKind::Issue,
            ObjectKind::Milestone,
            ObjectKind::Comment,
            ObjectKind::Label,
        ] {
            assert_eq!(kind.as_str(), kind.to_string());
            assert_eq!(ObjectKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(ObjectKind::parse("release"), None);
    }

    #[test]
    fn a_namespace_kind_s_name_is_its_schema_value() {
        for kind in [NamespaceKind::Organization, NamespaceKind::User] {
            assert_eq!(kind.as_str(), kind.to_string());
        }
    }

    #[test]
    fn a_format_s_name_is_its_schema_value() {
        for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
            assert_eq!(format.as_str(), format.to_string());
        }
    }
}
