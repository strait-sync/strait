// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a pass will cost, before the engine runs it (ENG-6). Pagination makes the real cost
//! unknowable up front, so this counts the calls a pass makes when nothing beyond what the
//! engine knows has changed; the engine corrects it with what passes actually cost (ADR 0008).

use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{BucketCost, Estimate, Pass};

use crate::client::{GRAPHQL, REST};

/// Repositories per sweep call, and per collection-listing call (GH-10, GH-15).
const PER_CALL: u64 = 25;
/// Items per REST page.
const PER_PAGE: u64 = 100;

/// The sweep: a GraphQL call per 25 repositories, and the collection listing's per 25, at 1
/// point each; pages past the first 100 labels, when the listing is due, are corrected from
/// actuals. Labels and milestones are listed whole, a REST page per 100. Issues read in full
/// take the request that dates their cursor, a page per 100 and a call per issue for its
/// comments; read since a cursor, a page and a changed issue's comments, about 2 requests a
/// changed object (ADR 0008).
pub(crate) fn estimate(pass: &Pass) -> Estimate {
    let costs = match pass {
        Pass::Sweep { repositories, .. } => {
            let calls = repositories.div_ceil(PER_CALL).max(1);
            vec![(GRAPHQL.0, 2 * calls)]
        }
        Pass::List {
            object_kind,
            known,
            full,
            ..
        } => {
            let pages = known.div_ceil(PER_PAGE).max(1);
            let requests = match object_kind {
                ObjectKind::Issue if full.unwrap_or(false) => 1 + pages + known,
                ObjectKind::Issue => 2,
                // Labels and milestones are listed whole, every time.
                _ => pages,
            };
            vec![(REST.0, requests)]
        }
    };
    Estimate {
        costs: costs
            .into_iter()
            .map(|(bucket, cost)| BucketCost {
                bucket: bucket.to_string(),
                cost,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use strait_sdk::model::Origin;
    use strait_sdk::protocol::{Namespace, NamespaceKind};

    use super::*;

    fn costs(pass: Pass) -> Vec<(String, u64)> {
        estimate(&pass)
            .costs
            .into_iter()
            .map(|cost| (cost.bucket, cost.cost))
            .collect()
    }

    fn list(object_kind: ObjectKind, known: u64, full: bool) -> Pass {
        Pass::List {
            object_kind,
            known,
            full: Some(full),
            repository: Origin {
                instance: "github".into(),
                kind: ObjectKind::Repository,
                key: "4242".into(),
            },
        }
    }

    #[test]
    fn a_sweep_costs_two_graphql_calls_per_25_repositories() {
        let sweep = |repositories| Pass::Sweep {
            namespace: Namespace {
                kind: NamespaceKind::Organization,
                login: "acme".into(),
            },
            repositories,
            collections_due: None,
        };
        assert_eq!(costs(sweep(0)), [("graphql".to_string(), 2)]);
        assert_eq!(costs(sweep(25)), [("graphql".to_string(), 2)]);
        assert_eq!(costs(sweep(500)), [("graphql".to_string(), 40)]);
    }

    #[test]
    fn a_read_costs_rest_requests_by_page_and_by_issue() {
        let rest = |requests| vec![("rest".to_string(), requests)];
        // Since a cursor: a page, and a changed issue's comments.
        assert_eq!(costs(list(ObjectKind::Issue, 1_000, false)), rest(2));
        // In full: the cursor's request, a page per 100 issues, a call per issue.
        assert_eq!(costs(list(ObjectKind::Issue, 250, true)), rest(1 + 3 + 250));
        assert_eq!(costs(list(ObjectKind::Issue, 0, true)), rest(2));
        // Labels and milestones are listed whole, a page per 100.
        assert_eq!(costs(list(ObjectKind::Label, 250, false)), rest(3));
        assert_eq!(costs(list(ObjectKind::Label, 250, true)), rest(3));
        assert_eq!(costs(list(ObjectKind::Milestone, 0, true)), rest(1));
    }
}
