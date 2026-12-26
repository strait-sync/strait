// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Relations between issues: read with each issue, and on their own for the issues the relation
//! probe found one changed on (GH-16, GH-19). Each is a row of its own in the sync state, and
//! reaches a destination as text on the relations line of the issues at its ends (ENG-49,
//! ST-9).

use std::collections::BTreeSet;

use strait_sdk::model::{ObjectKind, Origin, RelationKind};
use strait_sdk::protocol::{IncompleteObject, IssueRelations, List, Outcome, Swept};

use super::{Connected, Run, outcome_error, path_of};
use crate::store::{ObjectStore, RelationStore};
use crate::{ConnectorOperation, Error};

impl Run<'_> {
    /// Reads the relations of the `issues` of one repository, by the references detection gave
    /// them. Returns whether each was read whole: they are read again otherwise, and the
    /// detection cursor waits for them (ENG-19).
    pub(super) async fn read_relations(
        &mut self,
        (sync, source): (&str, &Connected),
        swept: &Swept,
        issues: &BTreeSet<String>,
    ) -> bool {
        match self.list_relations((sync, source), swept, issues).await {
            Ok(complete) => complete,
            Err(error) => {
                tracing::warn!(
                    repository = %swept.repository.origin.key,
                    "the relations of the repository's issues weren't read: {error}"
                );
                self.failure();
                false
            }
        }
    }

    async fn list_relations(
        &mut self,
        (sync, source): (&str, &Connected),
        swept: &Swept,
        issues: &BTreeSet<String>,
    ) -> Result<bool, Error> {
        let listed = source
            .connector
            .list(List {
                kind: ObjectKind::Relation,
                repository: swept.repository.origin.clone(),
                path: path_of(&swept.repository),
                cursor: None,
                issues: issues.iter().cloned().collect(),
            })
            .await;
        let listed = self
            .settle(source, listed)?
            .map_err(|outcome| outcome_error(ConnectorOperation::List, outcome))?;
        let read = (&listed.relations[..], &listed.incomplete[..]);
        self.record_listed_relations(ConnectorOperation::List, sync, read)?;
        Ok(listed.incomplete.is_empty())
    }

    /// Records the relations of each issue as a listing gave them. One whose relations it
    /// couldn't read whole keeps those it had (ADR 0004).
    pub(super) fn record_listed_relations(
        &mut self,
        operation: ConnectorOperation,
        sync: &str,
        (relations, incomplete): (&[IssueRelations], &[IncompleteObject]),
    ) -> Result<(), Error> {
        for relations in relations {
            self.record_relations(operation, sync, relations)?;
        }
        for incomplete in incomplete {
            tracing::warn!(
                issue = %incomplete.origin.key,
                "the issue's relations weren't read whole, and stay as they were: {}",
                incomplete.reason
            );
        }
        Ok(())
    }

    /// Records the relations `sync` read from one issue's side, for an issue the state holds: any other
    /// is read with its relations when it is first read. What a relation's other end isn't said
    /// to be can't be rendered, so such an answer of `operation` is refused whole.
    pub(super) fn record_relations(
        &mut self,
        operation: ConnectorOperation,
        sync: &str,
        read: &IssueRelations,
    ) -> Result<(), Error> {
        if let Some(detail) = misread(read) {
            let detail = detail.to_string();
            return Err(outcome_error(operation, Outcome::ProtocolError { detail }));
        }
        if self.store.fingerprint(&read.issue)?.is_none() {
            return Ok(());
        }
        Ok(self.store.record_relations(sync, read)?)
    }
}

/// What is wrong with the relations a connector read from an issue's side, if anything.
fn misread(read: &IssueRelations) -> Option<&'static str> {
    let issue = &read.issue;
    for relation in &read.relations {
        let (own, other): (&Origin, &Origin) = match relation.kind {
            RelationKind::Parent | RelationKind::DuplicateOf => (&relation.from, &relation.to),
            RelationKind::Blocks => (&relation.to, &relation.from),
            RelationKind::RelatesTo if relation.to == *issue => (&relation.to, &relation.from),
            RelationKind::RelatesTo => (&relation.from, &relation.to),
        };
        if own != issue || other == issue {
            return Some("a relation read from an issue that isn't on its side of it");
        }
        if other.instance != issue.instance || other.kind != ObjectKind::Issue {
            return Some("a relation with something else than an issue of the instance");
        }
        if !read.ends.iter().any(|end| end.origin == *other) {
            return Some("a relation whose other end is nowhere");
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use strait_sdk::model::Relation;
    use strait_sdk::protocol::{RelationEnd, RepositoryPath};

    use super::*;

    fn origin(instance: &str, kind: ObjectKind, key: &str) -> Origin {
        Origin {
            instance: instance.into(),
            kind,
            key: key.into(),
        }
    }

    /// What issue 1 is read with: one relation, and where its `other` end is, if said.
    fn read(relation: Relation, other: Option<Origin>) -> IssueRelations {
        IssueRelations {
            issue: origin("github", ObjectKind::Issue, "1"),
            relations: vec![relation],
            ends: other
                .into_iter()
                .map(|origin| RelationEnd {
                    origin,
                    repository: self::origin("github", ObjectKind::Repository, "4242"),
                    path: RepositoryPath {
                        owner: "acme".into(),
                        name: "widgets".into(),
                    },
                    number: 2,
                })
                .collect(),
        }
    }

    #[test]
    fn a_relation_is_taken_from_its_own_side_with_its_other_end_placed() {
        let issue = |key| origin("github", ObjectKind::Issue, key);
        for (kind, from, to) in [
            (RelationKind::Parent, "1", "2"),
            (RelationKind::DuplicateOf, "1", "2"),
            (RelationKind::Blocks, "2", "1"),
            (RelationKind::RelatesTo, "1", "2"),
            (RelationKind::RelatesTo, "0", "1"),
        ] {
            let relation = |from, to| Relation {
                kind,
                from: issue(from),
                to: issue(to),
            };
            let other = if from == "1" { to } else { from };
            let placed = Some(issue(other));
            assert_eq!(misread(&read(relation(from, to), placed.clone())), None);
            assert!(misread(&read(relation(from, to), None)).is_some());
            assert!(misread(&read(relation("1", "1"), Some(issue("1")))).is_some());
            assert!(misread(&read(relation("2", "3"), placed.clone())).is_some());
            if kind != RelationKind::RelatesTo {
                assert!(misread(&read(relation(to, from), placed)).is_some());
            }
        }
        let elsewhere = origin("gitlab", ObjectKind::Issue, "2");
        let across = Relation {
            kind: RelationKind::Parent,
            from: issue("1"),
            to: elsewhere.clone(),
        };
        assert!(misread(&read(across, Some(elsewhere))).is_some());
    }
}
