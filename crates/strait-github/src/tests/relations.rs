// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Relations: read with every issue and for the issues a probe named, and the events probe
//! that finds a change nothing else shows (GH-16, GH-19).

use http::StatusCode;
use serde_json::{Value, json};
use strait_sdk::model::{Origin, Relation, RelationKind};
use strait_sdk::protocol::IssueRelations;

use super::*;

const REPOSITORY_EVENTS: &str =
    "https://api.github.com/repos/acme/widgets/issues/events?per_page=100";

fn issue(key: &str) -> Origin {
    Origin {
        instance: "gh".into(),
        kind: ObjectKind::Issue,
        key: key.into(),
    }
}

/// An issue as a relation names it, `number` in `acme/widgets` (4242).
fn end(id: u64, number: u64) -> Value {
    json!({
        "fullDatabaseId": id.to_string(),
        "number": number,
        "repository": { "databaseId": 4242, "name": "widgets", "owner": { "login": "acme" } },
    })
}

fn connection(nodes: Vec<Value>, next: Option<&str>) -> Value {
    json!({
        "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next },
        "nodes": nodes,
    })
}

/// An issue's node with no relation.
fn node(id: u64) -> Value {
    json!({
        "fullDatabaseId": id.to_string(),
        "parent": null,
        "duplicateOf": null,
        "blockedBy": connection(vec![], None),
        "relatesTo": connection(vec![], None),
    })
}

fn nodes(nodes: Vec<Value>) -> Response<Bytes> {
    ok(&json!({ "data": { "nodes": nodes } }).to_string())
}

/// The relation read's answer for issues that have none, by their ids.
pub(super) fn no_relations(issues: &[u64]) -> Response<Bytes> {
    nodes(issues.iter().copied().map(node).collect())
}

/// The issues of these references in widgets, listed for their relations alone.
fn list(issues: &[&str]) -> List {
    List {
        kind: ObjectKind::Relation,
        repository: Origin {
            instance: "gh".into(),
            kind: ObjectKind::Repository,
            key: "4242".into(),
        },
        path: RepositoryPath {
            owner: "acme".into(),
            name: "widgets".into(),
        },
        cursor: None,
        issues: issues.iter().map(|issue| issue.to_string()).collect(),
    }
}

fn relations_of(read: &IssueRelations) -> Vec<(RelationKind, &str, &str)> {
    read.relations
        .iter()
        .map(|Relation { kind, from, to }| (*kind, from.key.as_str(), to.key.as_str()))
        .collect()
}

fn variables(replay: &Replay, request: usize) -> Value {
    let requests = replay.requests.lock().unwrap();
    let body: Value = serde_json::from_slice(requests[request].0.body()).unwrap();
    body["variables"].clone()
}

/// GH-A6: each kind goes the one way the model gives it, from whichever end it was read.
#[tokio::test]
async fn each_relation_is_read_from_its_issue_s_side() {
    let mut read = node(20);
    read["parent"] = end(30, 3);
    read["duplicateOf"] = end(40, 4);
    read["blockedBy"] = connection(vec![end(50, 5)], None);
    read["relatesTo"] = connection(vec![end(10, 1), end(60, 6)], None);
    let replay = Replay::new([nodes(vec![read])]);

    let listed = connector(&replay, "https://github.com")
        .list(list(&["I_20"]))
        .await
        .unwrap();

    assert!(listed.snapshots.is_empty() && listed.incomplete.is_empty());
    let [read] = listed.relations.as_slice() else {
        panic!("{:?}", listed.relations);
    };
    assert_eq!(read.issue, issue("20"));
    assert_eq!(
        relations_of(read),
        [
            (RelationKind::Parent, "20", "30"),
            (RelationKind::DuplicateOf, "20", "40"),
            (RelationKind::Blocks, "50", "20"),
            (RelationKind::RelatesTo, "10", "20"),
            (RelationKind::RelatesTo, "20", "60"),
        ]
    );
    let blocker = read
        .ends
        .iter()
        .find(|end| end.origin == issue("50"))
        .unwrap();
    assert_eq!(blocker.number, 5);
    assert_eq!(blocker.repository.key, "4242");
    assert_eq!(blocker.path.name, "widgets");
    assert_eq!(read.ends.len(), 5);

    let requests = replay.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].2, Some(GRAPHQL));
    assert_eq!(variables(&replay, 0)["ids"], json!(["I_20"]));
}

/// GH-A6: a connection past its first 100 is read to its end before it is reported.
#[tokio::test]
async fn a_connection_past_a_hundred_is_paged_to_its_end() {
    let mut read = node(20);
    read["blockedBy"] = connection((0..100).map(|i| end(1000 + i, i)).collect(), Some("c1"));
    let rest = connection((100..150).map(|i| end(1000 + i, i)).collect(), None);
    let replay = Replay::new([
        nodes(vec![read]),
        ok(&json!({ "data": { "node": { "connection": rest } } }).to_string()),
    ]);

    let listed = connector(&replay, "https://github.com")
        .list(list(&["I_20"]))
        .await
        .unwrap();

    let relations = &listed.relations[0].relations;
    assert_eq!(relations.len(), 150);
    assert!(
        relations
            .iter()
            .all(|relation| relation.kind == RelationKind::Blocks && relation.to == issue("20"))
    );
    assert_eq!(
        variables(&replay, 1),
        json!({ "id": "I_20", "after": "c1" })
    );
}

/// GH-36: a connection cut off leaves the issue unread, never with fewer relations.
#[tokio::test]
async fn a_connection_cut_off_leaves_the_issue_incomplete() {
    let mut read = node(20);
    read["relatesTo"] = connection(vec![end(10, 1)], Some("c1"));
    let replay = Replay::new([
        nodes(vec![read, node(21)]),
        ok(
            r#"{"data":{"node":null},"errors":[{"type":"FORBIDDEN","path":["node"],"message":"no"}]}"#,
        ),
    ]);

    let listed = connector(&replay, "https://github.com")
        .list(list(&["I_20", "I_21"]))
        .await
        .unwrap();

    assert_eq!(listed.relations.len(), 1);
    assert_eq!(listed.relations[0].issue, issue("21"));
    assert_eq!(listed.incomplete.len(), 1);
    assert_eq!(listed.incomplete[0].origin, issue("20"));
    assert_eq!(listed.incomplete[0].fields, ["relations"]);
}

/// An error inside one issue's node keeps that issue from being read, and no other.
#[tokio::test]
async fn an_error_on_one_issue_leaves_the_others_read() {
    let body = json!({
        "data": { "nodes": [node(20), node(21)] },
        "errors": [{ "type": "FORBIDDEN", "path": ["nodes", 0, "parent"], "message": "no" }],
    });
    let replay = Replay::new([ok(&body.to_string())]);
    let listed = connector(&replay, "https://github.com")
        .list(list(&["I_20", "I_21"]))
        .await
        .unwrap();
    assert_eq!(listed.relations.len(), 1);
    assert_eq!(listed.relations[0].issue, issue("21"));
    assert_eq!(listed.incomplete[0].origin, issue("20"));
}

/// GH-36: an error that takes a whole node with it isn't an issue that is gone: the read isn't
/// done, and the probe's cursor waits for it.
#[tokio::test]
async fn an_error_in_place_of_an_issue_is_not_a_deletion() {
    let body = json!({
        "data": { "nodes": [null, node(21)] },
        "errors": [{ "path": ["nodes", 0, "blockedBy"], "message": "Something went wrong" }],
    });
    let replay = Replay::new([ok(&body.to_string())]);
    let read = connector(&replay, "https://github.com")
        .list(list(&["I_20", "I_21"]))
        .await;
    let Err(Outcome::Incomplete { fields, .. }) = read else {
        panic!("{read:?}");
    };
    assert_eq!(fields, ["relations"]);
}

/// An issue deleted since a probe named it has no relation to read, and one the token can't
/// read at the other end is no relation it can show.
#[tokio::test]
async fn an_issue_that_is_gone_is_left_out() {
    let mut read = node(20);
    read["blockedBy"] = connection(vec![Value::Null, end(50, 5)], None);
    let body = json!({
        "data": { "nodes": [null, read] },
        "errors": [{ "type": "NOT_FOUND", "path": ["nodes", 0], "message": "gone" }],
    });
    let replay = Replay::new([ok(&body.to_string())]);
    let listed = connector(&replay, "https://github.com")
        .list(list(&["I_19", "I_20"]))
        .await
        .unwrap();
    assert!(listed.incomplete.is_empty());
    assert_eq!(listed.relations.len(), 1);
    assert_eq!(
        relations_of(&listed.relations[0]),
        [(RelationKind::Blocks, "50", "20")]
    );
}

/// ADR 0008: a call asks for 100 issues, and for half after a timeout.
#[tokio::test(start_paused = true)]
async fn a_call_that_times_out_is_asked_again_for_half_its_issues() {
    let references: Vec<String> = (0..150).map(|i| format!("I_{i}")).collect();
    let references: Vec<&str> = references.iter().map(String::as_str).collect();
    let timeout = Response::builder()
        .status(StatusCode::BAD_GATEWAY)
        .header("x-replay-delay-ms", "10000")
        .body(Bytes::new())
        .unwrap();
    let replay = Replay::new([
        timeout,
        nodes((0..50).map(node).collect()),
        nodes((50..150).map(node).collect()),
    ]);
    let listed = connector_here(&replay, "https://github.com")
        .list(list(&references))
        .await
        .unwrap();
    assert_eq!(listed.relations.len(), 150);
    let asked: Vec<usize> = (0..3)
        .map(|request| variables(&replay, request)["ids"].as_array().unwrap().len())
        .collect();
    assert_eq!(asked, [100, 50, 100]);
}

fn event(id: u64, name: &str, issue: &str) -> Value {
    json!({
        "id": id,
        "event": name,
        "created_at": "2026-12-01T09:00:00Z",
        "issue": { "id": 1, "node_id": issue, "number": 1 },
    })
}

fn events(events: Vec<Value>, etag: &str, next: Option<&str>) -> Response<Bytes> {
    let mut response = Response::builder()
        .header(http::header::DATE, DATE)
        .header(http::header::ETAG, etag);
    if let Some(next) = next {
        response = response.header(http::header::LINK, format!("<{next}>; rel=\"next\""));
    }
    response
        .body(Bytes::from(Value::Array(events).to_string()))
        .unwrap()
}

fn known(relations_due: bool) -> Known {
    Known {
        counts: vec![strait_sdk::protocol::KnownCount {
            repository: "4242".into(),
            kind: ObjectKind::Issue,
            count: 3,
        }],
        relations_due: Some(relations_due),
        ..Known::default()
    }
}

/// A sweep in which nothing but relations changed, `probes` answering its probe. Gadgets has
/// its issues disabled, and is never probed.
async fn sweep(
    cursor: Option<&Cursor>,
    due: bool,
    probes: Vec<Response<Bytes>>,
) -> (Detection, Replay) {
    let replay = Replay::new(
        [ok(PAGE_1), ok(PAGE_2), collections()]
            .into_iter()
            .chain(probes),
    );
    let detection = connector_here(&replay, "https://github.com")
        .detect(&org("acme"), cursor, &known(due))
        .await
        .unwrap();
    (detection, replay)
}

fn flagged(detection: &Detection) -> Vec<&str> {
    assert!(
        detection
            .changed
            .iter()
            .all(|changed| changed.kind == ObjectKind::Relation && changed.repository == "4242"),
        "{:?}",
        detection.changed
    );
    detection
        .changed
        .iter()
        .flat_map(|changed| &changed.issues)
        .map(String::as_str)
        .collect()
}

/// GH-A5: a relation added with no other change is found through a `200` on the probe, and
/// nothing is on a `304`.
#[tokio::test]
async fn a_relation_change_is_flagged_by_a_200_and_nothing_by_a_304() {
    // The first sweep has nothing to read back to: it asks nothing, and its issues are read
    // whole after it.
    let (first, replay) = sweep(None, true, vec![]).await;
    assert_eq!(replay.requests().len(), 3);

    // The first probe has no event to read back to but the time of that sweep.
    let mut older = event(7, "blocked_by_added", "I_old");
    older["created_at"] = json!("2026-11-01T09:00:00Z");
    let (second, replay) = sweep(
        Some(&first.cursor),
        true,
        vec![events(
            vec![
                event(9, "labeled", "I_a"),
                event(8, "parent_issue_added", "I_b"),
                older,
            ],
            "W/\"one\"",
            None,
        )],
    )
    .await;
    assert_eq!(flagged(&second), ["I_b"]);
    let requests = replay.requests();
    assert_eq!(
        requests.len(),
        4,
        "gadgets, its issues disabled, isn't probed"
    );
    let (method, uri, bucket, headers) = &requests[3];
    assert_eq!((method.as_str(), uri.as_str()), ("GET", REPOSITORY_EVENTS));
    assert_eq!(*bucket, Some(REST));
    assert!(!headers.contains_key(http::header::IF_NONE_MATCH));

    // Nothing new: a `304` to the tag kept.
    let not_modified = status(StatusCode::NOT_MODIFIED);
    let (third, replay) = sweep(Some(&second.cursor), true, vec![not_modified]).await;
    assert!(third.changed.is_empty(), "{:?}", third.changed);
    assert_eq!(
        replay.requests()[3].3[http::header::IF_NONE_MATCH],
        "W/\"one\""
    );

    // A new event: read back to the last one read, whose issue isn't named again.
    let mut of_pull_request = event(12, "marked_as_duplicate", "PR_c");
    of_pull_request["issue"]["pull_request"] = json!({});
    let (fourth, _) = sweep(
        Some(&third.cursor),
        true,
        vec![events(
            vec![
                of_pull_request,
                event(11, "relates_to_removed", "I_d"),
                event(9, "labeled", "I_a"),
                event(8, "parent_issue_added", "I_b"),
            ],
            "W/\"two\"",
            None,
        )],
    )
    .await;
    assert_eq!(flagged(&fourth), ["I_d"]);
}

/// Out of its cadence, no repository is probed, and what it would find waits.
#[tokio::test]
async fn nothing_is_probed_until_the_cadence_is_due() {
    let (first, _) = sweep(None, true, vec![]).await;
    let (second, replay) = sweep(Some(&first.cursor), false, vec![]).await;
    assert_eq!(replay.requests().len(), 3);
    let probe = events(vec![event(9, "sub_issue_added", "I_a")], "W/\"one\"", None);
    let (third, _) = sweep(Some(&second.cursor), true, vec![probe]).await;
    assert_eq!(flagged(&third), ["I_a"]);
}

/// GH-16: the listing is read back page by page to the newest event the cursor holds.
#[tokio::test]
async fn the_events_are_read_back_past_their_first_page() {
    let (first, _) = sweep(None, true, vec![]).await;
    let (second, _) = sweep(
        Some(&first.cursor),
        true,
        vec![events(vec![event(5, "labeled", "I_x")], "W/\"one\"", None)],
    )
    .await;
    let page_2 = "https://api.github.com/repositories/4242/issues/events?per_page=100&page=2";
    let page_3 = "https://api.github.com/repositories/4242/issues/events?per_page=100&page=3";
    let (third, replay) = sweep(
        Some(&second.cursor),
        true,
        vec![
            events(
                vec![event(9, "blocking_added", "I_a")],
                "W/\"two\"",
                Some(page_2),
            ),
            events(
                vec![
                    event(6, "blocked_by_added", "I_b"),
                    event(5, "labeled", "I_x"),
                ],
                "W/\"p2\"",
                Some(page_3),
            ),
        ],
    )
    .await;
    assert_eq!(flagged(&third), ["I_a", "I_b"]);
    assert_eq!(replay.requests()[4].1, page_2);
    assert_eq!(
        replay.requests().len(),
        5,
        "the third page holds nothing new"
    );
}

/// A probe that fails holds the sweep back from nothing, and the next one finds the change.
#[tokio::test]
async fn a_failed_probe_is_caught_by_the_next() {
    let (first, _) = sweep(None, true, vec![]).await;
    let page_2 = "https://api.github.com/repositories/4242/issues/events?per_page=100&page=2";
    let change = event(9, "blocked_by_added", "I_a");
    let (second, _) = sweep(
        Some(&first.cursor),
        true,
        vec![
            events(vec![change.clone()], "W/\"one\"", Some(page_2)),
            status(StatusCode::FORBIDDEN),
        ],
    )
    .await;
    assert!(second.changed.is_empty(), "{:?}", second.changed);
    let (third, replay) = sweep(
        Some(&second.cursor),
        true,
        vec![events(vec![change], "W/\"one\"", None)],
    )
    .await;
    assert_eq!(flagged(&third), ["I_a"]);
    assert!(
        !replay.requests()[3]
            .3
            .contains_key(http::header::IF_NONE_MATCH)
    );
}

/// A cursor from before relations were read has the repository's issues read again, once.
#[tokio::test]
async fn a_cursor_from_before_relations_has_its_issues_read_again_once() {
    let (first, _) = sweep(None, false, vec![]).await;
    let mut older: Value = serde_json::from_str(&first.cursor.0).unwrap();
    for marks in older["repositories"].as_object_mut().unwrap().values_mut() {
        marks.as_object_mut().unwrap().remove("events").unwrap();
    }
    let (second, _) = sweep(Some(&Cursor(older.to_string())), false, vec![]).await;
    let changed: Vec<_> = second
        .changed
        .iter()
        .map(|changed| (changed.repository.as_str(), changed.kind))
        .collect();
    assert_eq!(changed, [("4242", ObjectKind::Issue)]);
    let (third, _) = sweep(Some(&second.cursor), false, vec![]).await;
    assert!(third.changed.is_empty(), "{:?}", third.changed);
}

/// The recorded issues' listing, its relations answered with `relations`.
fn issues_listing(relations: Response<Bytes>, rest: Vec<Response<Bytes>>) -> Replay {
    Replay::new(
        [
            ok(include_str!("../../tests/fixtures/issues-page-1.json")),
            relations,
        ]
        .into_iter()
        .chain(rest),
    )
}

fn issues(cursor: Option<Cursor>) -> List {
    List {
        kind: ObjectKind::Issue,
        cursor,
        ..list(&[])
    }
}

/// GH-18, GH-A6: every issue a delta read finds has its relations read again, in one call,
/// and a pull request is asked nothing about.
#[tokio::test]
async fn a_delta_read_reads_the_relations_of_every_issue_it_finds() {
    let mut read = node(900003);
    read["blockedBy"] = connection(vec![end(900006, 6)], None);
    let replay = issues_listing(
        nodes(vec![read, node(900006)]),
        vec![
            ok(include_str!("../../tests/fixtures/issue-3-comments.json")),
            ok(include_str!("../../tests/fixtures/issue-6.json")),
        ],
    );
    let listed = connector(&replay, "https://github.com")
        .list(issues(None))
        .await
        .unwrap();
    let read: Vec<_> = listed
        .relations
        .iter()
        .map(|read| (read.issue.key.as_str(), relations_of(read)))
        .collect();
    assert_eq!(
        read,
        [
            ("900003", vec![(RelationKind::Blocks, "900006", "900003")]),
            ("900006", vec![]),
        ]
    );
    assert_eq!(
        variables(&replay, 1)["ids"],
        json!(["I_kwDOAAAQkc4AA9-j", "I_kwDOAAAQkc4AA9-m"])
    );
}

/// GH-36: an issue whose relations weren't read isn't propagated, and names them.
#[tokio::test]
async fn an_issue_whose_relations_werent_read_is_incomplete() {
    let body = json!({
        "data": { "nodes": [node(900003), node(900006)] },
        "errors": [{ "type": "FORBIDDEN", "path": ["nodes", 0, "blockedBy"], "message": "no" }],
    });
    let replay = issues_listing(
        ok(&body.to_string()),
        vec![ok(include_str!("../../tests/fixtures/issue-6.json"))],
    );
    let listed = connector(&replay, "https://github.com")
        .list(issues(None))
        .await
        .unwrap();
    assert_eq!(listed.relations.len(), 1);
    assert_eq!(listed.incomplete.len(), 1);
    assert_eq!(listed.incomplete[0].origin, issue("900003"));
    assert_eq!(listed.incomplete[0].fields, ["relations"]);
}

/// A cursor from before relations were read has every issue read again, and the one after it
/// reads on from where it left.
#[tokio::test]
async fn an_issue_cursor_from_before_relations_reads_every_issue_again() {
    let older = Cursor(r#"{"version":1,"since":"2026-11-01T00:00:00Z"}"#.into());
    let replay = Replay::new([ok("[]"), ok("[]")]);
    let github = connector(&replay, "https://github.com");
    let listed = github.list(issues(Some(older))).await.unwrap();
    github.list(issues(Some(listed.cursor))).await.unwrap();
    let requests = replay.requests();
    assert!(!requests[0].1.contains("since="), "{}", requests[0].1);
    assert!(requests[1].1.contains("since="), "{}", requests[1].1);
}
