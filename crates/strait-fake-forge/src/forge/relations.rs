// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Relations between issues: what a test adds and removes, and the API's relation routes.
//! As on GitHub, no change of one moves either issue's update date: each is recorded apart,
//! on the repository of both ends.

use axum::Json;
use axum::extract::{Path as Segments, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use strait_sdk::model::RelationKind;

use super::issues::issues_of;
use super::{Disagreement, Forge, ForgeState};
use crate::api;

/// An issue as a test names it: its repository's owner and name, and its number.
type Named<'a> = (&'a str, &'a str, u64);

impl Forge {
    /// Relates two issues, `from` and `to` as the model has them: a sub-issue to its parent,
    /// a blocker to what it blocks, a duplicate to its original.
    pub fn relate(&self, kind: RelationKind, from: Named<'_>, to: Named<'_>) {
        let mut state = self.state();
        let ends = (state.end(from), state.end(to));
        let relation = (kind, ends.0.1, ends.1.1);
        assert!(state.relations.insert(relation), "already related");
        state.relation_changed(ends);
    }

    /// Takes a relation back.
    pub fn unrelate(&self, kind: RelationKind, from: Named<'_>, to: Named<'_>) {
        let mut state = self.state();
        let ends = (state.end(from), state.end(to));
        let relation = (kind, ends.0.1, ends.1.1);
        assert!(state.relations.remove(&relation), "not related");
        state.relation_changed(ends);
    }
}

impl ForgeState {
    /// The ids of an issue's repository and of the issue.
    fn end(&self, (owner, name, number): Named<'_>) -> (u64, u64) {
        let repository = self.repository_id(owner, name);
        let issue = self
            .issues
            .get(&repository)
            .and_then(|issues| issues.get(&number))
            .unwrap_or_else(|| panic!("no issue {owner}/{name}#{number}"));
        (repository, issue.id)
    }

    fn relation_changed(&mut self, (from, to): ((u64, u64), (u64, u64))) {
        for (repository, issue) in [from, to] {
            let id = self.next_id();
            self.relation_changes
                .entry(repository)
                .or_default()
                .push(api::RelationChange { id, issue });
        }
    }

    /// Drops the relations of an issue that was deleted. As on GitHub, nothing records it.
    pub(super) fn drop_relations(&mut self, issue: u64) {
        self.relations
            .retain(|(_, from, to)| *from != issue && *to != issue);
    }

    /// Gives the relations of an issue that was transferred to its successor.
    pub(super) fn move_relations(&mut self, issue: u64, successor: u64) {
        let now = |id| if id == issue { successor } else { id };
        self.relations = std::mem::take(&mut self.relations)
            .into_iter()
            .map(|(kind, from, to)| (kind, now(from), now(to)))
            .collect();
    }

    /// The newest relation change recorded on a repository, 0 before the first.
    pub(super) fn newest_relation_change(&self, repository: u64) -> u64 {
        self.relation_changes
            .get(&repository)
            .and_then(|changes| changes.last())
            .map_or(0, |change| change.id)
    }

    /// An issue's relations from its side: its parent, the original it duplicates, what
    /// blocks it, and what it relates to.
    pub(super) fn relations_of(&self, issue: u64) -> Vec<api::IssueRelation> {
        self.relations
            .iter()
            .filter_map(|&(kind, from, to)| match kind {
                RelationKind::Blocks => (to == issue).then_some((kind, from)),
                RelationKind::RelatesTo if to == issue => Some((kind, from)),
                _ => (from == issue).then_some((kind, to)),
            })
            .filter_map(|(kind, other)| {
                let (repository, number) =
                    self.issues.iter().find_map(|(repository, issues)| {
                        let issue = issues.values().find(|issue| issue.id == other)?;
                        Some((*repository, issue.number))
                    })?;
                let repository = self
                    .repositories
                    .values()
                    .find(|held| held.id == repository)?;
                Some(api::IssueRelation {
                    kind,
                    issue: other,
                    number,
                    repository: repository.id,
                    owner: repository.owner.clone(),
                    name: repository.name.clone(),
                })
            })
            .collect()
    }
}

#[derive(serde::Deserialize)]
pub(super) struct After {
    after: u64,
}

/// The relation changes recorded on a repository after one.
pub(super) async fn list_changes(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    Query(After { after }): Query<After>,
    headers: HeaderMap,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    let state = forge.state();
    let changes: Vec<_> = state
        .relation_changes
        .get(&repository)
        .into_iter()
        .flatten()
        .filter(|change| change.id > after)
        .collect();
    Json(changes).into_response()
}

#[derive(serde::Deserialize)]
pub(super) struct Of {
    /// Issue ids, separated by commas.
    issues: String,
}

/// The relations of the issues named, wherever each is now; one deleted is left out.
pub(super) async fn list_relations(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    Query(Of { issues }): Query<Of>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = issues_of(&forge, &headers, &owner, &name) {
        return response;
    }
    let state = forge.state();
    // Whether the forge holds the issue, and can serve it.
    let served = |id: u64| {
        state.issues.iter().find_map(|(repository, issues)| {
            let issue = issues.values().find(|issue| issue.id == id)?;
            Some(
                !state
                    .unreadable_issues
                    .contains(&(*repository, issue.number)),
            )
        })
    };
    let read: Vec<_> = issues
        .split(',')
        .filter_map(|id| id.parse().ok())
        .filter_map(|issue| Some((issue, served(issue)?)))
        .map(|(issue, served)| api::IssueRelations {
            issue,
            relations: served.then(|| {
                let mut relations = state.relations_of(issue);
                if state.disagrees(Disagreement::RelationsUnlisted) {
                    relations.clear();
                }
                if state.disagrees(Disagreement::RelationsMisnumbered) {
                    relations.iter_mut().for_each(|one| one.number += 1);
                }
                relations
            }),
        })
        .collect();
    Json(read).into_response()
}
