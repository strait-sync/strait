// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Relations, read from the fake forge as a source: served with each issue, and on their own
//! for the issues a detection found changed. As a destination they are text in the issue's
//! body, which the engine renders: the connector writes none.

use strait_sdk::model::{ObjectKind, Origin, Relation, RelationKind};
use strait_sdk::protocol::{
    Changed, IncompleteObject, IssueRelations, List, Listed, Outcome, RelationEnd, RepositoryPath,
};

use crate::{FakeForge, api, cursor};

impl FakeForge {
    /// The issues of a repository whose relations changed since `after`, which no issue's
    /// update shows: asked only at the relation-probe cadence, which the engine keeps, and of
    /// a repository the sweep showed a newer change of. It returns the change to ask after
    /// next. One that can't be asked holds the sweep back from nothing, and is asked again.
    pub(crate) async fn relations_changed(
        &self,
        repository: &api::Repository,
        after: u64,
    ) -> (Option<Changed>, u64) {
        let mut url = self.api([
            "repositories",
            &repository.owner,
            &repository.name,
            "relation-changes",
        ]);
        url.query_pairs_mut()
            .append_pair("after", &after.to_string());
        let changes: Vec<api::RelationChange> = match self.get(url).await {
            Ok(changes) => changes,
            Err(_) => return (None, after),
        };
        let newest = changes.iter().map(|change| change.id).max();
        let mut issues: Vec<u64> = changes.into_iter().map(|change| change.issue).collect();
        issues.sort_unstable();
        issues.dedup();
        let changed = (!issues.is_empty()).then(|| Changed {
            repository: repository.id.to_string(),
            kind: ObjectKind::Relation,
            issues: issues.iter().map(u64::to_string).collect(),
        });
        (changed, newest.unwrap_or(after))
    }

    /// The relations of the issues a detection named, in one request; an issue deleted since
    /// is left out, and one the forge can't serve is incomplete.
    pub(crate) async fn list_relations(&self, arguments: List) -> Result<Listed, Outcome> {
        let path = &arguments.path;
        let mut url = self.api(["repositories", &path.owner, &path.name, "relations"]);
        url.query_pairs_mut()
            .append_pair("issues", &arguments.issues.join(","));
        let read: Vec<api::IssueRelations> = self.get(url).await?;
        let mut listed = Listed {
            snapshots: Vec::new(),
            relations: Vec::with_capacity(read.len()),
            incomplete: Vec::new(),
            cursor: cursor::Window::default().encode(),
        };
        for api::IssueRelations { issue, relations } in read {
            match self.served_relations(issue, relations) {
                Ok(relations) => listed.relations.push(relations),
                Err(incomplete) => listed.incomplete.push(incomplete),
            }
        }
        Ok(listed)
    }

    /// One issue's relations as the forge served them, or what it couldn't serve.
    pub(crate) fn served_relations(
        &self,
        issue: u64,
        relations: Option<Vec<api::IssueRelation>>,
    ) -> Result<IssueRelations, IncompleteObject> {
        match relations {
            Some(relations) => Ok(self.issue_relations(issue, relations)),
            None => Err(IncompleteObject {
                origin: self.origin(ObjectKind::Issue, issue),
                reason: "the forge couldn't serve its relations".into(),
                fields: vec!["relations".into()],
            }),
        }
    }

    /// An issue's relations as the forge served them from its side, in the model's
    /// directions.
    pub(crate) fn issue_relations(
        &self,
        issue: u64,
        relations: Vec<api::IssueRelation>,
    ) -> IssueRelations {
        let issue = self.origin(ObjectKind::Issue, issue);
        let mut read = IssueRelations {
            issue: issue.clone(),
            relations: Vec::with_capacity(relations.len()),
            ends: Vec::with_capacity(relations.len()),
        };
        for relation in relations {
            let other = self.origin(ObjectKind::Issue, relation.issue);
            read.relations.push(match relation.kind {
                // Served on the issue it blocks.
                RelationKind::Blocks => {
                    Relation::between(relation.kind, other.clone(), issue.clone())
                }
                kind => Relation::between(kind, issue.clone(), other.clone()),
            });
            read.ends.push(RelationEnd {
                origin: other,
                repository: self.origin(ObjectKind::Repository, relation.repository),
                path: RepositoryPath {
                    owner: relation.owner,
                    name: relation.name,
                },
                number: relation.number,
            });
        }
        read
    }

    pub(crate) fn origin(&self, kind: ObjectKind, id: u64) -> Origin {
        Origin {
            instance: self.instance.clone(),
            kind,
            key: id.to_string(),
        }
    }
}
