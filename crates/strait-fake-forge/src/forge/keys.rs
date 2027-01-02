// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The keys a repository holds, and a listing of repositories that lags behind its issues, as
//! a test sets it: what only a listing of keys then shows.

use axum::Json;
use axum::extract::{Path as Segments, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use strait_sdk::model::ObjectKind;

use super::issues::issues_of;
use super::{Disagreement, Forge, ForgeState};
use crate::api;

/// What the listing of repositories says of one's issues.
#[derive(Debug, Clone, Copy)]
pub(super) struct IssueSignals {
    pub(super) count: u64,
    pub(super) updated_at: Option<Timestamp>,
    pub(super) relation_change: u64,
}

impl Forge {
    /// Leaves what the listing of repositories says of the issues of `owner/name` as it is
    /// now, their count, their newest update and their newest relation change, or lets it
    /// follow them again: a sweep that misses what became of them.
    pub fn hide_issue_changes(&self, owner: &str, name: &str, hidden: bool) {
        let mut state = self.state();
        let repository = state.repository_id(owner, name);
        state.hidden_issue_changes.remove(&repository);
        if hidden {
            let signals = state.issue_signals(repository);
            state.hidden_issue_changes.insert(repository, signals);
        }
    }

    /// Sets whether the forge's probe says it lists an object kind's keys without their
    /// content, as GitHub's GraphQL does, or not, as Forgejo and by default.
    pub fn set_keys_only(&self, keys_only: bool) {
        self.state().limits.keys_only = keys_only;
    }
}

impl ForgeState {
    /// What the listing of repositories says of the issues of one.
    pub(super) fn issue_signals(&self, repository: u64) -> IssueSignals {
        if let Some(hidden) = self.hidden_issue_changes.get(&repository) {
            return *hidden;
        }
        let issues = || self.issues.get(&repository).into_iter().flatten();
        IssueSignals {
            count: issues().count() as u64,
            updated_at: issues().map(|(_, issue)| issue.updated_at).max(),
            relation_change: self.newest_relation_change(repository),
        }
    }

    /// The keys a repository holds of a kind, or none for a kind the forge lists no keys of.
    fn keys(&self, repository: u64, kind: ObjectKind) -> Option<Vec<api::Key>> {
        fn keys<'a, T: 'a>(
            held: Option<impl IntoIterator<Item = (&'a u64, &'a T)>>,
            stamp: impl Fn(&T) -> Timestamp,
        ) -> Vec<api::Key> {
            held.into_iter()
                .flatten()
                .map(|(id, object)| api::Key {
                    id: *id,
                    number: None,
                    updated_at: stamp(object),
                    relations: None,
                })
                .collect()
        }
        Some(match kind {
            ObjectKind::Issue => {
                let past = u64::from(self.disagrees(Disagreement::KeysMisnumbered));
                let issues = self.issues.get(&repository).into_iter();
                issues
                    .flat_map(|issues| issues.values())
                    .map(|issue| api::Key {
                        id: issue.id,
                        number: Some(issue.number + past),
                        updated_at: issue.updated_at,
                        relations: (!self.unreadable_issues.contains(&(repository, issue.number)))
                            .then(|| self.relations_of(issue.id)),
                    })
                    .collect()
            }
            ObjectKind::Comment => {
                keys(self.comments.get(&repository), |comment: &api::Comment| {
                    comment.updated_at
                })
            }
            ObjectKind::Label => keys(self.labels.get(&repository), |label: &api::Label| {
                label.updated_at
            }),
            ObjectKind::Milestone => keys(
                self.milestones.get(&repository),
                |milestone: &api::Milestone| milestone.updated_at,
            ),
            ObjectKind::Release => {
                keys(self.releases.get(&repository), |release: &api::Release| {
                    release.updated_at
                })
            }
            _ => return None,
        })
    }
}

#[derive(serde::Deserialize)]
pub(super) struct Of {
    kind: ObjectKind,
}

/// The keys of a repository's objects of one kind, with nothing else of them than their
/// stamps, and an issue's number and relations.
pub(super) async fn list_keys(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    Query(Of { kind }): Query<Of>,
    headers: HeaderMap,
) -> Response {
    let repository = match issues_of(&forge, &headers, &owner, &name) {
        Ok((_, repository)) => repository,
        Err(response) => return response,
    };
    match forge.state().keys(repository, kind) {
        Some(keys) => Json(keys).into_response(),
        None => StatusCode::UNPROCESSABLE_ENTITY.into_response(),
    }
}
