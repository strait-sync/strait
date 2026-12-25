// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! GL-38, GL-A6 (part): what carries a label or a milestone, issues and merge requests, in
//! every state.

use std::collections::BTreeMap;

use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{Carrier, CarrierKind, Carriers, CarriersFound, CopyKey};

use super::*;

const LABEL: &str = "GET /projects/17/labels/12";
const MILESTONE: &str = "GET /projects/17/milestones/12";
const ISSUES: &str = "/projects/17/issues";
const MERGE_REQUESTS: &str = "/projects/17/merge_requests";

/// What carries the label or the milestone 12.
async fn ask(replay: &Replay, kind: ObjectKind) -> Result<CarriersFound, Outcome> {
    let arguments = Carriers {
        kind,
        replica: widgets(),
        copy: CopyKey {
            key: "12".into(),
            number: None,
        },
    };
    gitlab(replay).carriers(arguments).await
}

fn label(name: &str) -> Response<Bytes> {
    respond(
        200,
        json!({
            "id": 12,
            "name": name,
            "description": "",
            "color": "#c5def5",
            "is_project_label": true,
        }),
    )
}

fn milestone(title: &str) -> Response<Bytes> {
    respond(
        200,
        json!({
            "id": 12,
            "title": title,
            "description": "",
            "state": "active",
            "due_date": null,
        }),
    )
}

/// An issue or a merge request as a listing holds one, carrying the label and the milestone 12.
fn carrying(id: u64, iid: u64) -> Value {
    json!({
        "id": id,
        "iid": iid,
        "state": "closed",
        "labels": [{ "id": 11, "name": "bug" }, { "id": 12, "name": "area/ui" }],
        "milestone": { "id": 12, "title": "v1.0" },
    })
}

fn page(held: &[Value]) -> Response<Bytes> {
    respond(200, Value::from(held.to_vec()))
}

fn carrier(kind: CarrierKind, key: &str, number: u64) -> Carrier {
    Carrier {
        kind,
        object: CopyKey {
            key: key.into(),
            number: Some(number),
        },
    }
}

/// The query of the `index`th request, once it is a listing at `path`.
fn listed(replay: &Replay, index: usize, path: &str) -> BTreeMap<String, String> {
    let sent = replay.sent()[index].clone();
    let (listing, query) = sent.split_once('?').unwrap();
    assert_eq!(listing, format!("GET {path}"));
    url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}

#[tokio::test]
async fn what_carries_a_label_is_listed_in_every_state_page_after_page() {
    let replay = Replay::new([
        label("priority:\u{200B}:high"),
        page(&[carrying(900, 4)]),
        page(&[carrying(901, 5)]),
        page(&[]),
        page(&[carrying(900, 1)]),
        page(&[]),
    ]);
    let found = ask(&replay, ObjectKind::Label).await.unwrap();
    // A merge request's ids are apart from the issues': the same one names another object.
    assert_eq!(
        found.carriers,
        [
            carrier(CarrierKind::Issue, "900", 4),
            carrier(CarrierKind::Issue, "901", 5),
            carrier(CarrierKind::ChangeRequest, "900", 1),
        ]
    );
    assert_eq!(replay.sent()[0], LABEL);
    for (index, path, number) in [
        (1, ISSUES, "1"),
        (2, ISSUES, "2"),
        (3, ISSUES, "3"),
        (4, MERGE_REQUESTS, "1"),
        (5, MERGE_REQUESTS, "2"),
    ] {
        let asked = listed(&replay, index, path);
        assert_eq!(asked["state"], "all", "{path}");
        assert_eq!(asked["scope"], "all", "{path}");
        // As GitLab holds it, not as the source names it (GL-36).
        assert_eq!(asked["labels"], "priority:\u{200B}:high", "{path}");
        assert_eq!(asked["page"], number, "{path}");
    }
}

#[tokio::test]
async fn what_belongs_to_a_milestone_is_listed_by_its_title() {
    let replay = Replay::new([
        milestone("v1.0"),
        page(&[carrying(900, 4)]),
        page(&[]),
        page(&[carrying(77, 1)]),
        page(&[]),
    ]);
    let found = ask(&replay, ObjectKind::Milestone).await.unwrap();
    assert_eq!(
        found.carriers,
        [
            carrier(CarrierKind::Issue, "900", 4),
            carrier(CarrierKind::ChangeRequest, "77", 1),
        ]
    );
    assert_eq!(replay.sent()[0], MILESTONE);
    for (index, path) in [(1, ISSUES), (3, MERGE_REQUESTS)] {
        let asked = listed(&replay, index, path);
        assert_eq!(asked["state"], "all");
        assert_eq!(asked["milestone"], "v1.0");
    }
}

/// A group's milestone or label may have the same name: the copy's id tells which it is.
#[tokio::test]
async fn an_issue_that_doesnt_carry_the_copy_is_left_out() {
    let mut other = carrying(900, 4);
    other["labels"] = json!([{ "id": 99, "name": "area/ui" }]);
    other["milestone"] = json!({ "id": 99, "title": "v1.0" });
    let mut bare = carrying(901, 5);
    bare["labels"] = json!([]);
    bare["milestone"] = Value::Null;
    for (kind, read) in [
        (ObjectKind::Label, label("area/ui")),
        (ObjectKind::Milestone, milestone("v1.0")),
    ] {
        let replay = Replay::new([
            read,
            page(&[other.clone(), bare.clone()]),
            page(&[]),
            page(&[]),
        ]);
        assert_eq!(ask(&replay, kind).await.unwrap().carriers, [], "{kind}");
    }
}

/// GitLab reads some names as a filter of its own, whatever their case: `None` lists what has
/// no label. Everything is read instead.
#[tokio::test]
async fn a_name_gitlab_reads_as_a_filter_is_looked_for_everywhere() {
    for (kind, read, field) in [
        (ObjectKind::Label, label("none"), "labels"),
        (ObjectKind::Label, label("Any"), "labels"),
        (ObjectKind::Milestone, milestone("None"), "milestone"),
        (ObjectKind::Milestone, milestone("#upcoming"), "milestone"),
    ] {
        let replay = Replay::new([read, page(&[carrying(900, 4)]), page(&[]), page(&[])]);
        let found = ask(&replay, kind).await.unwrap();
        assert_eq!(found.carriers, [carrier(CarrierKind::Issue, "900", 4)]);
        let asked = listed(&replay, 1, ISSUES);
        assert_eq!(asked["state"], "all");
        assert!(!asked.contains_key(field), "{asked:?}");
    }
}

/// GL-14: Strait turns merge requests off on a replica, and GitLab then refuses to list them:
/// there is none to look at.
#[tokio::test]
async fn a_replica_with_merge_requests_off_has_none_to_list() {
    let forbidden = || respond(403, json!({ "message": "403 Forbidden" }));
    let replay = Replay::new([
        label("bug"),
        page(&[]),
        forbidden(),
        project(json!({ "merge_requests_access_level": "disabled" })),
    ]);
    let found = ask(&replay, ObjectKind::Label).await.unwrap();
    assert_eq!(found.carriers, []);
    assert_eq!(replay.sent()[3], "GET /projects/17");

    // With them on, it is refused, and nothing says whether one carries it.
    let replay = Replay::new([
        label("bug"),
        page(&[]),
        forbidden(),
        project(json!({ "merge_requests_access_level": "enabled" })),
    ]);
    let refused = ask(&replay, ObjectKind::Label).await;
    assert_eq!(refused, Err(Outcome::refused("a permission")));

    // The issues' own listing is never left out.
    let replay = Replay::new([label("bug"), forbidden()]);
    let refused = ask(&replay, ObjectKind::Label).await;
    assert_eq!(refused, Err(Outcome::refused("a permission")));
}

/// A listing cut off says nothing of what is on the pages it never read, and one GitLab
/// doesn't find says nothing of the copy, which was just read.
#[tokio::test]
async fn a_listing_that_fails_is_never_a_shorter_one() {
    let replay = Replay::new([
        label("bug"),
        page(&[carrying(900, 4)]),
        respond(503, json!({})),
    ]);
    let found = ask(&replay, ObjectKind::Label).await;
    assert!(found.is_err(), "{found:?}");

    let replay = Replay::new([label("bug"), not_found(), project(json!({}))]);
    let found = ask(&replay, ObjectKind::Label).await;
    assert!(matches!(found, Err(Outcome::Refused { .. })), "{found:?}");
    let replay = Replay::new([label("bug"), not_found(), not_found()]);
    let found = ask(&replay, ObjectKind::Label).await;
    assert_eq!(found, Err(Outcome::NoAccess));
}

/// GL-41: a copy's `404` is `not_found` only while its replica answers.
#[tokio::test]
async fn a_copy_gone_from_its_replica_is_not_found() {
    for kind in [ObjectKind::Label, ObjectKind::Milestone] {
        let replay = Replay::new([not_found(), project(json!({}))]);
        assert_eq!(ask(&replay, kind).await, Err(Outcome::NotFound));
        let replay = Replay::new([not_found(), not_found()]);
        assert_eq!(ask(&replay, kind).await, Err(Outcome::NoAccess));
    }
}

#[tokio::test]
async fn what_carries_another_kind_isnt_asked_for() {
    let replay = Replay::default();
    let found = ask(&replay, ObjectKind::Release).await;
    assert!(matches!(found, Err(Outcome::Refused { .. })), "{found:?}");
    assert!(replay.sent().is_empty());
}
