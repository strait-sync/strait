// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Labels and milestones: detection from the sweep and the collection listing (GH-14,
//! GH-15), their listings and their snapshots (GH-28, GH-34), against recorded responses.

use serde_json::json;
use strait_sdk::model::{MilestoneState, ObjectKind, Origin, Snapshot};
use strait_sdk::protocol::{Changed, Detection, List, Listed};

use super::*;

const LABELS: &str = include_str!("../../tests/fixtures/labels-page.json");
const MILESTONES: &str = include_str!("../../tests/fixtures/milestones-page.json");

/// The recorded sweep, widgets (4242) holding `labels` labels, the newest created at
/// `label_created`, and `milestones` milestones, the newest updated at `milestone_updated`.
fn sweep_page(
    (labels, label_created): (u64, &str),
    (milestones, milestone_updated): (u64, Option<&str>),
) -> String {
    let milestone_nodes = match milestone_updated {
        Some(at) => format!(r#"[ {{ "updatedAt": "{at}" }} ]"#),
        None => "[]".into(),
    };
    PAGE_1
        .replace(
            r#""milestones": { "totalCount": 0, "nodes": [] },"#,
            &format!(r#""milestones": {{ "totalCount": {milestones}, "nodes": {milestone_nodes} }},"#),
        )
        .replace(
            r#""labels": { "totalCount": 9, "nodes": [ { "createdAt": "2024-03-04T05:06:08Z" } ] }"#,
            &format!(r#""labels": {{ "totalCount": {labels}, "nodes": [ {{ "createdAt": "{label_created}" }} ] }}"#),
        )
}

/// The collection listing of widgets, its first labels last edited at `first`, with more
/// past them when `more`, and gadgets with none.
fn listing(first: &[&str], more: bool) -> Response<Bytes> {
    let nodes: Vec<_> = first.iter().map(|at| json!({ "updatedAt": at })).collect();
    ok(&json!({
        "data": {
            "nodes": [
                {
                    "databaseId": 4242,
                    "labels": {
                        "pageInfo": { "hasNextPage": more, "endCursor": more.then_some("Y3Vyc29yOjEwMA==") },
                        "nodes": nodes,
                    },
                    "releases": {
                    "totalCount": 0,
                    "pageInfo": { "hasNextPage": false, "endCursor": null },
                    "nodes": [],
                },
                },
                {
                    "databaseId": 4343,
                    "labels": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [] },
                    "releases": {
                    "totalCount": 0,
                    "pageInfo": { "hasNextPage": false, "endCursor": null },
                    "nodes": [],
                },
                },
            ]
        }
    })
    .to_string())
}

/// A page of labels past the first 100, last edited at `edited`.
fn beyond(edited: &str) -> Response<Bytes> {
    ok(&json!({
        "data": {
            "node": {
                "labels": {
                    "pageInfo": { "hasNextPage": false, "endCursor": null },
                    "nodes": [ { "updatedAt": edited } ],
                }
            }
        }
    })
    .to_string())
}

/// 100 labels, all last edited when they were created.
fn hundred() -> Vec<&'static str> {
    vec!["2024-03-04T05:06:08Z"; 100]
}

async fn detect_with(
    responses: Vec<Response<Bytes>>,
    cursor: Option<&Cursor>,
    due: bool,
) -> (Detection, Replay) {
    let replay = Replay::new(responses);
    let known = Known {
        counts: Vec::new(),
        collections_due: Some(due),
        relations_due: None,
    };
    let detection = connector(&replay, "https://github.com")
        .detect(&org("acme"), cursor, &known)
        .await
        .unwrap();
    (detection, replay)
}

/// The kinds a detection flagged for widgets, issues left out.
fn flagged(detection: &Detection) -> Vec<ObjectKind> {
    detection
        .changed
        .iter()
        .filter(
            |Changed {
                 repository, kind, ..
             }| repository == "4242" && *kind != ObjectKind::Issue,
        )
        .map(|changed| changed.kind)
        .collect()
}

const LABEL_CREATED: &str = "2024-03-04T05:06:08Z";
const MILESTONE_UPDATED: &str = "2026-11-01T08:00:00Z";

/// A cursor from a first sweep of widgets with 9 labels and 2 milestones, and its
/// detection, which flags both, since the cursor knew neither.
async fn baseline() -> Detection {
    let page = sweep_page((9, LABEL_CREATED), (2, Some(MILESTONE_UPDATED)));
    let (first, _) = detect_with(
        vec![ok(&page), ok(PAGE_2), listing(&[LABEL_CREATED], false)],
        None,
        false,
    )
    .await;
    assert_eq!(flagged(&first), [ObjectKind::Milestone, ObjectKind::Label]);
    first
}

/// GH-A5 (part): a milestone deletion lowers the count and flags a listing; an edit or a
/// creation moves the newest stamp and flags one too; a quiet sweep flags nothing.
#[tokio::test]
async fn a_milestone_deletion_or_edit_flags_a_listing() {
    let first = baseline().await;
    let quiet_page = sweep_page((9, LABEL_CREATED), (2, Some(MILESTONE_UPDATED)));
    let quiet_listing = || listing(&[LABEL_CREATED], false);
    let (quiet, _) = detect_with(
        vec![ok(&quiet_page), ok(PAGE_2), quiet_listing()],
        Some(&first.cursor),
        false,
    )
    .await;
    assert!(flagged(&quiet).is_empty(), "{:?}", quiet.changed);

    // The older of the two deleted: the newest stays, the count goes down.
    let deleted = sweep_page((9, LABEL_CREATED), (1, Some(MILESTONE_UPDATED)));
    let (detection, _) = detect_with(
        vec![ok(&deleted), ok(PAGE_2), quiet_listing()],
        Some(&quiet.cursor),
        false,
    )
    .await;
    assert_eq!(flagged(&detection), [ObjectKind::Milestone]);

    // The newest deleted: its stamp moves back.
    let newest_deleted = sweep_page((9, LABEL_CREATED), (1, Some("2026-10-01T08:00:00Z")));
    let (detection, _) = detect_with(
        vec![ok(&newest_deleted), ok(PAGE_2), quiet_listing()],
        Some(&quiet.cursor),
        false,
    )
    .await;
    assert_eq!(flagged(&detection), [ObjectKind::Milestone]);

    // An edit moves the newest stamp forward.
    let edited = sweep_page((9, LABEL_CREATED), (2, Some("2026-11-30T08:00:00Z")));
    let (detection, _) = detect_with(
        vec![ok(&edited), ok(PAGE_2), quiet_listing()],
        Some(&quiet.cursor),
        false,
    )
    .await;
    assert_eq!(flagged(&detection), [ObjectKind::Milestone]);
}

/// GH-A5 (part): a label created and another deleted in one window keeps the count and
/// changes the newest label, which flags a listing; a deletion alone lowers the count.
#[tokio::test]
async fn a_label_created_and_another_deleted_in_one_window_flags_a_listing() {
    let first = baseline().await;
    let swapped = sweep_page((9, "2026-11-30T08:00:00Z"), (2, Some(MILESTONE_UPDATED)));
    let (detection, _) = detect_with(
        vec![
            ok(&swapped),
            ok(PAGE_2),
            listing(&[LABEL_CREATED, "2026-11-30T08:00:00Z"], false),
        ],
        Some(&first.cursor),
        false,
    )
    .await;
    assert_eq!(flagged(&detection), [ObjectKind::Label]);

    let fewer = sweep_page((8, LABEL_CREATED), (2, Some(MILESTONE_UPDATED)));
    let (detection, _) = detect_with(
        vec![ok(&fewer), ok(PAGE_2), listing(&[LABEL_CREATED], false)],
        Some(&first.cursor),
        false,
    )
    .await;
    assert_eq!(flagged(&detection), [ObjectKind::Label]);
}

/// GH-A5 (part): in a repository with 100 labels, an edit, which moves neither the newest
/// label nor the count, is caught by the collection listing in the cycle.
#[tokio::test]
async fn a_label_edit_among_100_is_caught_in_the_cycle() {
    let page = sweep_page((100, LABEL_CREATED), (2, Some(MILESTONE_UPDATED)));
    let (first, _) = detect_with(
        vec![ok(&page), ok(PAGE_2), listing(&hundred(), false)],
        None,
        false,
    )
    .await;
    let (quiet, _) = detect_with(
        vec![ok(&page), ok(PAGE_2), listing(&hundred(), false)],
        Some(&first.cursor),
        false,
    )
    .await;
    assert!(flagged(&quiet).is_empty(), "{:?}", quiet.changed);

    let mut edited = hundred();
    edited[99] = "2026-11-30T12:00:00Z";
    let (detection, replay) = detect_with(
        vec![ok(&page), ok(PAGE_2), listing(&edited, false)],
        Some(&quiet.cursor),
        false,
    )
    .await;
    assert_eq!(flagged(&detection), [ObjectKind::Label]);
    // The listing asked for both repositories at once, by their node ids (GH-15).
    let sent: serde_json::Value =
        serde_json::from_slice(replay.requests.lock().unwrap()[2].0.body()).unwrap();
    assert_eq!(
        sent["variables"]["ids"],
        json!(["R_kgDO4242", "R_kgDO4343"])
    );
}

/// GH-A5 (part): with 101 labels, an edit to the 101st isn't seen by the listing of the
/// first 100, and is caught at the collection-listing cadence, when the engine says it is
/// due; the next due listing flags it no more.
#[tokio::test]
async fn a_label_edit_past_100_is_caught_at_the_collection_listing_cadence() {
    let page = sweep_page((101, LABEL_CREATED), (2, Some(MILESTONE_UPDATED)));
    let first_page = || listing(&hundred(), true);
    let (first, _) = detect_with(
        vec![ok(&page), ok(PAGE_2), first_page(), beyond(LABEL_CREATED)],
        None,
        true,
    )
    .await;

    // The 101st edited, the cadence not due: nothing past the first page is read.
    let (not_due, replay) = detect_with(
        vec![ok(&page), ok(PAGE_2), first_page()],
        Some(&first.cursor),
        false,
    )
    .await;
    assert!(flagged(&not_due).is_empty(), "{:?}", not_due.changed);
    assert_eq!(replay.requests().len(), 3);

    // Due: the page past the first 100 is read, from the first page's end.
    let (due, replay) = detect_with(
        vec![
            ok(&page),
            ok(PAGE_2),
            first_page(),
            beyond("2026-11-30T12:00:00Z"),
        ],
        Some(&not_due.cursor),
        true,
    )
    .await;
    assert_eq!(flagged(&due), [ObjectKind::Label]);
    let sent: serde_json::Value =
        serde_json::from_slice(replay.requests.lock().unwrap()[3].0.body()).unwrap();
    assert_eq!(sent["variables"]["id"], "R_kgDO4242");
    assert_eq!(sent["variables"]["after"], "Y3Vyc29yOjEwMA==");

    // Read and recorded: the next due listing finds nothing new.
    let (after, _) = detect_with(
        vec![
            ok(&page),
            ok(PAGE_2),
            first_page(),
            beyond("2026-11-30T12:00:00Z"),
        ],
        Some(&due.cursor),
        true,
    )
    .await;
    assert!(flagged(&after).is_empty(), "{:?}", after.changed);
}

/// GH-15: a collection listing that fails holds back neither the sweep nor the issues it
/// flags, and a label edit it missed is caught by the next cycle's listing.
#[tokio::test]
async fn a_failed_collection_listing_holds_nothing_back_and_its_edit_is_caught_next() {
    let first = baseline().await;
    let page = sweep_page((9, LABEL_CREATED), (2, Some(MILESTONE_UPDATED)));
    let (failed, _) = detect_with(
        vec![ok(&page), ok(PAGE_2), status(StatusCode::BAD_GATEWAY)],
        Some(&first.cursor),
        false,
    )
    .await;
    assert!(flagged(&failed).is_empty(), "{:?}", failed.changed);
    assert_eq!(failed.repositories.len(), 2);

    let (next, _) = detect_with(
        vec![
            ok(&page),
            ok(PAGE_2),
            listing(&["2026-11-30T12:00:00Z"], false),
        ],
        Some(&failed.cursor),
        false,
    )
    .await;
    assert_eq!(flagged(&next), [ObjectKind::Label]);
}

fn list_of(kind: ObjectKind) -> List {
    List {
        kind,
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
        issues: Vec::new(),
    }
}

async fn listed(kind: ObjectKind, body: &str) -> (Listed, Replay) {
    let replay = Replay::new([ok(body)]);
    let listed = connector(&replay, "https://github.com")
        .list(list_of(kind))
        .await
        .unwrap();
    (listed, replay)
}

/// GH-A11 (part), GH-28, GH-34: labels are listed whole, keyed by id, a colour without `#`
/// normalised to `#rrggbb` in lowercase, an empty description read as none.
#[tokio::test]
async fn a_label_listing_reads_every_label_its_colour_normalised() {
    let (listed, replay) = listed(ObjectKind::Label, LABELS).await;
    assert!(listed.incomplete.is_empty());
    let labels: Vec<_> = listed
        .snapshots
        .iter()
        .map(|snapshot| match snapshot {
            Snapshot::Label(label) => {
                assert_eq!(label.repository.key, "4242");
                assert_eq!(label.origin.kind, ObjectKind::Label);
                (
                    label.origin.key.as_str(),
                    label.name.as_str(),
                    label.color.as_str(),
                    label.description.as_deref(),
                )
            }
            other => panic!("a label listing answered {other:?}"),
        })
        .collect();
    assert_eq!(
        labels,
        [
            (
                "208045946",
                "bug",
                "#d73a4a",
                Some("Something isn't working")
            ),
            ("208045947", "area/ui", "#c5def5", None),
            ("208045948", "wontfix", "#ffffff", None),
        ]
    );
    let uris: Vec<_> = replay
        .requests()
        .into_iter()
        .map(|request| request.1)
        .collect();
    assert_eq!(
        uris,
        ["https://api.github.com/repos/acme/widgets/labels?per_page=100"]
    );
}

/// GH-36: a label whose colour isn't one is incomplete, never synced with another colour.
#[tokio::test]
async fn a_label_with_no_colour_the_model_reads_is_incomplete() {
    let body = LABELS.replacen("\"d73a4a\"", "\"red\"", 1);
    let (listed, _) = listed(ObjectKind::Label, &body).await;
    assert_eq!(listed.snapshots.len(), 2);
    assert_eq!(listed.incomplete[0].origin.key, "208045946");
    assert_eq!(listed.incomplete[0].fields, ["color"]);
}

/// GH-A11 (part), GH-28, GH-34: milestones are listed whole in every state, keyed by id; a
/// `due_on` at midnight UTC and one at 07:00 UTC, midnight Pacific in summer, are each
/// their own date by the pinned rule; an open milestone has no `closed_at`.
#[tokio::test]
async fn a_milestone_listing_reads_every_state_and_converts_due_on() {
    let (listed, replay) = listed(ObjectKind::Milestone, MILESTONES).await;
    assert!(listed.incomplete.is_empty());
    let milestones: Vec<_> = listed
        .snapshots
        .iter()
        .map(|snapshot| match snapshot {
            Snapshot::Milestone(milestone) => milestone,
            other => panic!("a milestone listing answered {other:?}"),
        })
        .collect();
    let keys: Vec<_> = milestones
        .iter()
        .map(|milestone| (milestone.origin.key.as_str(), milestone.number))
        .collect();
    assert_eq!(keys, [("7001", 1), ("7002", 2), ("7003", 3)]);
    let due: Vec<_> = milestones
        .iter()
        .map(|milestone| milestone.due.map(|date| date.to_string()))
        .collect();
    assert_eq!(
        due,
        [
            Some("2026-12-24".to_string()),
            Some("2026-06-30".to_string()),
            None
        ]
    );
    assert_eq!(milestones[0].state, MilestoneState::Open);
    assert_eq!(
        milestones[0].description.as_deref(),
        Some("The first release")
    );
    assert_eq!(milestones[0].closed_at, None);
    assert_eq!(milestones[1].state, MilestoneState::Closed);
    assert_eq!(milestones[1].description, None);
    assert_eq!(
        milestones[1].closed_at,
        Some("2026-07-01T09:30:00Z".parse().unwrap())
    );
    let uris: Vec<_> = replay
        .requests()
        .into_iter()
        .map(|request| request.1)
        .collect();
    assert_eq!(
        uris,
        ["https://api.github.com/repos/acme/widgets/milestones?state=all&per_page=100"]
    );
}
