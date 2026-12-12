// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Hand-written methods on generated types.

use crate::model::{ObjectFormat, ObjectKind};
use crate::protocol::{CredentialKind, Manifest, Outcome, Unreadable};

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

impl ObjectFormat {
    /// The name `git` and the forges use for it.
    pub fn as_str(self) -> &'static str {
        match self {
            ObjectFormat::Sha1 => "sha1",
            ObjectFormat::Sha256 => "sha256",
        }
    }
}

impl Manifest {
    /// The credential kind with this name, if the connector accepts it.
    pub fn credential_kind(&self, name: &str) -> Option<&CredentialKind> {
        self.credential_kinds.iter().find(|kind| kind.name == name)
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
        let kind = ObjectKind::Repository;
        assert_eq!(kind.as_str(), kind.to_string());
        assert_eq!(ObjectKind::parse(kind.as_str()), Some(kind));
        assert_eq!(ObjectKind::parse("issue"), None);
    }

    #[test]
    fn a_format_s_name_is_its_schema_value() {
        for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
            assert_eq!(format.as_str(), format.to_string());
        }
    }
}
