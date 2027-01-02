// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a pass will cost, before the engine runs it (ENG-6). Pagination makes the real cost
//! unknowable up front, so this counts the calls a pass makes when nothing beyond what the
//! engine knows has changed; the engine corrects it with what passes actually cost (ADR 0008).

use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{BucketCost, Estimate, Pass};

use crate::actors::{ActorsCursor, BATCH};
use crate::client::{GRAPHQL, REST};

/// Repositories per sweep call, and per collection-listing call (GH-10, GH-15).
const PER_CALL: u64 = 25;
/// Items per REST page.
const PER_PAGE: u64 = 100;

/// The sweep: a GraphQL call per 25 repositories, and the collection listing's per 25, at 1
/// point each; pages past the first 100 labels, when the listing is due, are corrected from
/// actuals. Labels, milestones and releases are listed whole, a REST page per 100, and one
/// more request says which release is the latest. Issues read in full
/// take the request that dates their cursor, a page per 100 and a call per issue for its
/// comments; read since a cursor, a page and a changed issue's comments, about 2 requests a
/// changed object. Either way their relations are read with them, 2 GraphQL points per 100
/// issues, as are those of the issues a relation probe named (ADR 0008). Issue keys are listed
/// 100 a GraphQL point, and Actors are checked 100 a point, with a request for each that is a
/// bot or gone, or a request each one by one.
pub(crate) fn estimate(pass: &Pass) -> Estimate {
    let costs = match pass {
        // The relation probes are conditional requests, and a `304` is free: one that finds an
        // event costs a request, corrected from actuals.
        Pass::Sweep { repositories, .. } => {
            let calls = repositories.div_ceil(PER_CALL).max(1);
            vec![(GRAPHQL.0, 2 * calls)]
        }
        // Each issue missing is read at its old URL, then its repository (GH-22).
        Pass::Keys {
            known,
            missing,
            reconciling,
            ..
        } => vec![
            (
                GRAPHQL.0,
                match reconciling {
                    // Relations double a page's cost (GH-24).
                    Some(true) => relation_points(*known),
                    _ => known.div_ceil(PER_PAGE).max(1),
                },
            ),
            (REST.0, 2 * missing),
        ],
        // One that is gone takes a request more, for its repository (GH-22), corrected from
        // actuals.
        Pass::Read {
            object_kind,
            comments,
            ..
        } => match object_kind {
            ObjectKind::Issue => vec![
                (REST.0, 1 + u64::from(comments.unwrap_or(false))),
                (GRAPHQL.0, relation_points(1)),
            ],
            _ => vec![(REST.0, 1)],
        },
        // A request each, one by one (GH-26). Together, a bot takes one besides the query, free
        // while it didn't change, and an account that is gone takes one too (GH-25). Nothing
        // here says which are: any may be, until actuals correct it.
        Pass::Actors { known, cursor } => {
            let one_by_one =
                ActorsCursor::decode(cursor.as_ref()).is_ok_and(|cursor| cursor.one_by_one);
            let requests = (REST.0, (*known).min(BATCH.into()));
            if one_by_one {
                vec![requests]
            } else {
                vec![(GRAPHQL.0, 1), requests]
            }
        }
        Pass::List {
            object_kind: ObjectKind::Relation,
            known,
            ..
        } => vec![(GRAPHQL.0, relation_points(*known))],
        Pass::List {
            object_kind,
            known,
            full,
            ..
        } => {
            let pages = known.div_ceil(PER_PAGE).max(1);
            match object_kind {
                ObjectKind::Issue if full.unwrap_or(false) => vec![
                    (REST.0, 1 + pages + known),
                    (GRAPHQL.0, relation_points(*known)),
                ],
                ObjectKind::Issue => vec![(REST.0, 2), (GRAPHQL.0, relation_points(1))],
                ObjectKind::Release => vec![(REST.0, 1 + pages)],
                // Labels and milestones are listed whole, every time.
                _ => vec![(REST.0, pages)],
            }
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

/// What reading the relations of `issues` issues costs, by their ids or as they are listed:
/// 2 points a call of 100 (ADR 0008).
fn relation_points(issues: u64) -> u64 {
    2 * issues.div_ceil(PER_PAGE).max(1)
}

#[cfg(test)]
mod tests {
    use strait_sdk::model::Origin;
    use strait_sdk::protocol::{Cursor, Namespace, NamespaceKind};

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
            relations_due: None,
        };
        assert_eq!(costs(sweep(0)), [("graphql".to_string(), 2)]);
        assert_eq!(costs(sweep(25)), [("graphql".to_string(), 2)]);
        assert_eq!(costs(sweep(500)), [("graphql".to_string(), 40)]);
    }

    #[test]
    fn a_listing_of_keys_costs_a_point_or_two_a_page_and_two_requests_an_issue_missing() {
        let Pass::List { repository, .. } = list(ObjectKind::Issue, 0, false) else {
            unreachable!()
        };
        let keys = |reconciling, known, missing| Pass::Keys {
            object_kind: ObjectKind::Issue,
            repository: repository.clone(),
            known,
            missing,
            reconciling,
        };
        let points = |points, requests| {
            [
                ("graphql".to_string(), points),
                ("rest".to_string(), requests),
            ]
        };
        assert_eq!(costs(keys(None, 250, 3)), points(3, 6));
        // Relations double a page's cost (GH-24).
        assert_eq!(costs(keys(Some(true), 250, 3)), points(6, 6));
        assert_eq!(costs(keys(Some(true), 0, 0)), points(2, 0));
    }

    #[test]
    fn an_object_read_on_its_own_costs_a_request_and_an_issue_its_relations_too() {
        let read = |object_kind, comments| Pass::Read {
            comments,
            object_kind,
            repository: Origin {
                instance: "github".into(),
                kind: ObjectKind::Repository,
                key: "4242".into(),
            },
        };
        let issue = |requests| {
            [("rest", requests), ("graphql", 2)].map(|(bucket, cost)| (bucket.to_string(), cost))
        };
        assert_eq!(costs(read(ObjectKind::Issue, None)), issue(1));
        // And a page of its comments, where it is read with them.
        assert_eq!(costs(read(ObjectKind::Issue, Some(true))), issue(2));
        let comment = [("rest".to_string(), 1)];
        assert_eq!(costs(read(ObjectKind::Comment, None)), comment);
    }

    #[test]
    fn a_hundred_actors_checked_cost_a_point_or_a_request_each_one_by_one() {
        let check = |known, cursor: Option<&str>| Pass::Actors {
            known,
            cursor: cursor.map(|cursor| Cursor(cursor.into())),
        };
        // Any of them may be a bot, or gone, and take a request more.
        let together = |requests| {
            let (points, requests) = (("graphql", 1), ("rest", requests));
            [points, requests].map(|(bucket, cost)| (bucket.to_string(), cost))
        };
        assert_eq!(costs(check(4, None)), together(4));
        assert_eq!(costs(check(250, None)), together(100));
        assert_eq!(costs(check(250, Some(r#"{"version":1}"#))), together(100));
        let one_by_one = r#"{"version":1,"one_by_one":true}"#;
        let requests = |requests| vec![("rest".to_string(), requests)];
        assert_eq!(costs(check(250, Some(one_by_one))), requests(100));
        assert_eq!(costs(check(40, Some(one_by_one))), requests(40));
    }

    #[test]
    fn a_read_costs_rest_requests_by_page_and_by_issue() {
        let rest = |requests| vec![("rest".to_string(), requests)];
        let issues = |requests, points| {
            vec![
                ("rest".to_string(), requests),
                ("graphql".to_string(), points),
            ]
        };
        // Since a cursor: a page, a changed issue's comments, and its relations.
        assert_eq!(costs(list(ObjectKind::Issue, 1_000, false)), issues(2, 2));
        // In full: the cursor's request, a page per 100 issues, a call per issue, and the
        // relations of 100 issues at a time.
        assert_eq!(
            costs(list(ObjectKind::Issue, 250, true)),
            issues(1 + 3 + 250, 6)
        );
        assert_eq!(costs(list(ObjectKind::Issue, 0, true)), issues(2, 2));
        // The relations of the issues a probe named.
        assert_eq!(
            costs(list(ObjectKind::Relation, 101, false)),
            [("graphql".to_string(), 4)]
        );
        // Labels and milestones are listed whole, a page per 100.
        assert_eq!(costs(list(ObjectKind::Label, 250, false)), rest(3));
        // And releases, with the request that names the latest.
        assert_eq!(costs(list(ObjectKind::Release, 250, true)), rest(3 + 1));
        assert_eq!(costs(list(ObjectKind::Label, 250, true)), rest(3));
        assert_eq!(costs(list(ObjectKind::Milestone, 0, true)), rest(1));
    }
}
