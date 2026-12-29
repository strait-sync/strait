// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Hand-written methods on generated types.

use crate::model::{ObjectFormat, ObjectKind, Origin, Relation, RelationKind, Snapshot};
use crate::protocol::{
    Call, CredentialKind, Manifest, NamespaceKind, Outcome, ReadObject, Unreadable,
};

impl ObjectKind {
    /// The kind's name, as it is written in the sync state and in origin markers.
    pub fn as_str(self) -> &'static str {
        match self {
            ObjectKind::Repository => "repository",
            ObjectKind::Issue => "issue",
            ObjectKind::Milestone => "milestone",
            ObjectKind::Comment => "comment",
            ObjectKind::Label => "label",
            ObjectKind::Relation => "relation",
            ObjectKind::Release => "release",
            ObjectKind::Asset => "asset",
            ObjectKind::Attachment => "attachment",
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
            "relation" => Some(ObjectKind::Relation),
            "release" => Some(ObjectKind::Release),
            "asset" => Some(ObjectKind::Asset),
            "attachment" => Some(ObjectKind::Attachment),
            _ => None,
        }
    }
}

impl RelationKind {
    /// The kind's name, as it is written in the sync state.
    pub fn as_str(self) -> &'static str {
        match self {
            RelationKind::Parent => "parent",
            RelationKind::Blocks => "blocks",
            RelationKind::RelatesTo => "relates_to",
            RelationKind::DuplicateOf => "duplicate_of",
        }
    }

    /// The kind a name written by [`RelationKind::as_str`] stands for.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "parent" => Some(RelationKind::Parent),
            "blocks" => Some(RelationKind::Blocks),
            "relates_to" => Some(RelationKind::RelatesTo),
            "duplicate_of" => Some(RelationKind::DuplicateOf),
            _ => None,
        }
    }
}

impl Relation {
    /// The one relation of `kind` between two issues. `relates_to` has no direction of its
    /// own, so whichever end it was read from, it goes from the issue whose origin sorts
    /// first (ADR 0004).
    pub fn between(kind: RelationKind, from: Origin, to: Origin) -> Self {
        let sorted = |origin: &Origin| (origin.instance.clone(), origin.key.clone());
        let (from, to) = if kind == RelationKind::RelatesTo && sorted(&to) < sorted(&from) {
            (to, from)
        } else {
            (from, to)
        };
        Relation { kind, from, to }
    }
}

impl From<Snapshot> for ReadObject {
    /// An object read with no relation to report.
    fn from(snapshot: Snapshot) -> Self {
        ReadObject {
            snapshot,
            relations: None,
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

impl Call {
    /// The name of each operation, the JSON-RPC method that calls it. There is no other
    /// (PROTO-26).
    pub const METHODS: [&'static str; 20] = [
        "handshake",
        "probe",
        "probe_techniques",
        "detect",
        "estimate",
        "list",
        "keys",
        "actors",
        "cursor_now",
        "read",
        "carriers",
        "find",
        "write",
        "blob_source",
        "blob_upload",
        "derive_path",
        "git_remote",
        "parse",
        "compose",
        "url_of",
    ];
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
            ObjectKind::Relation,
            ObjectKind::Release,
            ObjectKind::Asset,
        ] {
            assert_eq!(kind.as_str(), kind.to_string());
            assert_eq!(ObjectKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(ObjectKind::parse("wiki_page"), None);
    }

    #[test]
    fn a_relation_kind_s_name_is_its_schema_value() {
        for kind in [
            RelationKind::Parent,
            RelationKind::Blocks,
            RelationKind::RelatesTo,
            RelationKind::DuplicateOf,
        ] {
            assert_eq!(kind.as_str(), kind.to_string());
            assert_eq!(RelationKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(RelationKind::parse("blocked_by"), None);
    }

    #[test]
    fn only_relates_to_is_the_same_relation_from_either_end() {
        let issue = |key: &str| Origin {
            instance: "github".into(),
            kind: ObjectKind::Issue,
            key: key.into(),
        };
        let between = |kind, from, to| Relation::between(kind, issue(from), issue(to));
        assert_eq!(
            between(RelationKind::RelatesTo, "2", "1"),
            between(RelationKind::RelatesTo, "1", "2")
        );
        assert_eq!(between(RelationKind::RelatesTo, "2", "1").from, issue("1"));
        for kind in [
            RelationKind::Parent,
            RelationKind::Blocks,
            RelationKind::DuplicateOf,
        ] {
            assert_eq!(between(kind, "2", "1").from, issue("2"));
        }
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
