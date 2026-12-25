// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Labels and milestones deleted at the source (ticket #39: ENG-74, ENG-75; ENG-A17), from a
//! fake-forge source to a fake-forge destination: deleted there, unless an object Strait didn't
//! write uses them, which keeps them until it does no more.

#[allow(dead_code)]
mod support;

use http::Method;
use jiff::SignedDuration;
use strait_engine::Report;
use strait_engine::sync_log::{Entry, Kind};
use strait_fake_forge::api::{Issue, Label, Milestone};
use strait_sdk::model::IssueState;
use support::World;

const HOUR: SignedDuration = SignedDuration::from_hours(1);
const DAY: SignedDuration = SignedDuration::from_hours(24);

async fn after(world: &World, time: SignedDuration) -> Report {
    world.clock.advance(time);
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    report
}

fn labels(world: &World) -> Vec<Label> {
    world.destination.labels("replicas", "widgets")
}

fn milestones(world: &World) -> Vec<Milestone> {
    world.destination.milestones("replicas", "widgets")
}

fn issue(world: &World, number: u64) -> Issue {
    let issues = world.destination.issues("replicas", "widgets");
    let mut issues = issues.into_iter();
    issues.find(|issue| issue.number == number).unwrap()
}

/// The entries of `kind` the sync log holds.
fn entries(world: &World, kind: Kind) -> Vec<Entry> {
    let log = world.log().into_iter().map(|logged| logged.entry);
    log.filter(|entry| entry.kind == kind).collect()
}

/// How many requests the destination received since `seen` that `of` picks.
fn asked(world: &World, seen: &mut usize, of: impl Fn(&Method, &str) -> bool) -> usize {
    let requests = world.destination.requests();
    let found = requests[*seen..]
        .iter()
        .filter(|request| of(&request.method, &request.path))
        .count();
    *seen = requests.len();
    found
}

/// A world whose issues 1 and 2 of `widgets` carry the label `bug`, and its first the milestone
/// `v1` too, all copied; with their ids at the source.
async fn used() -> (World, u64, u64) {
    let world = World::new().await;
    let source = &world.source;
    let bug = source.create_label("acme", "widgets", "bug", "#d73a4a");
    let v1 = source.create_milestone("acme", "widgets", "v1");
    for title in ["One", "Two"] {
        let number = source.open_issue("acme", "widgets", "ada", title, None);
        source.edit_issue("acme", "widgets", number, |issue| {
            issue.labels = vec![bug];
            issue.milestone = (number == 1).then_some(v1);
        });
    }
    let report = after(&world, HOUR).await;
    assert_eq!((report.labels_created, report.milestones_created), (1, 1));
    assert_eq!(issue(&world, 2).labels, [labels(&world)[0].id]);
    (world, bug, v1)
}

/// Opens an issue on the replica as a person there does, closed, and lets `edit` change it.
fn native(world: &World, edit: impl Fn(&mut Issue)) -> u64 {
    let destination = &world.destination;
    let number = destination.open_issue("replicas", "widgets", "strait-bot", "Theirs", None);
    destination.edit_issue("replicas", "widgets", number, |issue| {
        issue.state = IssueState::Closed;
        edit(issue);
    });
    number
}

/// ENG-74: with no native use, both go, and the forge takes them off Strait's copies, which is
/// nobody's drift: nothing is written to the issues for it, nor read again.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_label_and_a_deleted_milestone_go_when_nothing_native_uses_them() {
    let (world, bug, v1) = used().await;
    world.source.delete_label("acme", "widgets", bug);
    world.source.delete_milestone("acme", "widgets", v1);
    let mut seen = world.destination.requests().len();
    let report = after(&world, HOUR).await;
    assert_eq!(
        (report.labels_removed, report.milestones_removed),
        (1, 1),
        "{report:?}"
    );
    assert_eq!((labels(&world), milestones(&world)), (vec![], vec![]));
    let one = issue(&world, 1);
    assert_eq!((one.labels, one.milestone), (vec![], None));
    let issues = |_: &Method, path: &str| path.contains("/issues/");
    assert_eq!(asked(&world, &mut seen, issues), 0);

    // An edit since is one write to its copy, with no correction.
    world.source.edit_issue("acme", "widgets", 1, |issue| {
        issue.title = "One, again".into();
    });
    let report = after(&world, HOUR).await;
    assert_eq!(
        (report.issues_updated, report.corrections),
        (1, 0),
        "{report:?}"
    );
    assert!(entries(&world, Kind::NativeObjectFound).is_empty());
}

/// ENG-A17 (part), ENG-74: a label a closed native issue carries is kept, unset from Strait's
/// copies, its description telling, its users logged once; and deleted a day after none is left.
#[tokio::test(flavor = "multi_thread")]
async fn a_label_a_native_issue_carries_is_kept_until_it_does_no_more() {
    let (world, bug, _) = used().await;
    let copy = labels(&world)[0].clone();
    let theirs = native(&world, |issue| issue.labels = vec![copy.id]);
    world.source.delete_label("acme", "widgets", bug);
    let report = after(&world, HOUR).await;
    assert_eq!(
        (report.labels_kept, report.labels_removed),
        (1, 0),
        "{report:?}"
    );
    let kept = labels(&world);
    assert_eq!((kept.len(), kept[0].id), (1, copy.id));
    assert_eq!((&kept[0].name, &kept[0].color), (&copy.name, &copy.color));
    let told = kept[0].description.as_deref();
    assert_eq!(told, Some("This label was deleted at the source."));
    assert!(issue(&world, 1).labels.is_empty() && issue(&world, 2).labels.is_empty());
    assert_eq!(issue(&world, theirs).labels, [copy.id]);
    let [found] = &entries(&world, Kind::NativeObjectFound)[..] else {
        panic!("one entry");
    };
    assert_eq!(found.origin.as_ref().unwrap().key, bug.to_string());
    assert_eq!(found.field.as_deref(), Some("label"));
    let users = format!("issue {theirs}");
    assert_eq!(found.before.as_deref(), Some(users.as_str()));

    // Looked at once a day, and no more is written or logged.
    let mut seen = world.destination.requests().len();
    let listings = |_: &Method, path: &str| path.contains("/carriers");
    let report = after(&world, HOUR).await;
    assert_eq!((report.labels_kept, report.corrections), (0, 0));
    assert_eq!(asked(&world, &mut seen, listings), 0);
    let report = after(&world, DAY).await;
    assert_eq!((report.labels_kept, report.labels_removed), (0, 0));
    assert_eq!(asked(&world, &mut seen, listings), 1);
    assert_eq!(entries(&world, Kind::NativeObjectFound).len(), 1);

    let destination = &world.destination;
    destination.edit_issue("replicas", "widgets", theirs, |issue| issue.labels.clear());
    let report = after(&world, DAY).await;
    assert_eq!(report.labels_removed, 1, "{report:?}");
    assert!(labels(&world).is_empty());
}

/// ENG-74: so is a milestone a native pull request belongs to, which stays open.
#[tokio::test(flavor = "multi_thread")]
async fn a_milestone_a_native_change_request_belongs_to_is_kept() {
    let (world, _, v1) = used().await;
    let copy = milestones(&world)[0].clone();
    let destination = &world.destination;
    let number = destination.open_change_request("replicas", "widgets", |change| {
        change.milestone = Some(copy.id);
        change.open = false;
    });
    world.source.delete_milestone("acme", "widgets", v1);
    let report = after(&world, HOUR).await;
    assert_eq!(
        (report.milestones_kept, report.milestones_removed),
        (1, 0),
        "{report:?}"
    );
    let kept = milestones(&world);
    assert_eq!((kept.len(), &kept[0].title), (1, &copy.title));
    assert_eq!(kept[0].state, copy.state);
    let told = kept[0].description.as_deref();
    assert_eq!(told, Some("This milestone was deleted at the source."));
    assert_eq!(issue(&world, 1).milestone, None);
    let [found] = &entries(&world, Kind::NativeObjectFound)[..] else {
        panic!("one entry");
    };
    assert_eq!(found.field.as_deref(), Some("milestone"));
    let users = format!("merge or pull request {number}");
    assert_eq!(found.before.as_deref(), Some(users.as_str()));
}

/// ENG-74: a later object of the source takes over a kept copy of its name, written whole from
/// it, and is checked no more. What carried the copy at the source and no longer does loses it.
#[tokio::test(flavor = "multi_thread")]
async fn a_label_of_the_same_name_takes_a_kept_one_over() {
    let (world, bug, _) = used().await;
    let copy = labels(&world)[0].clone();
    let theirs = native(&world, |issue| issue.labels = vec![copy.id]);
    let source = &world.source;
    source.delete_label("acme", "widgets", bug);
    after(&world, HOUR).await;

    let again = source.create_label("acme", "widgets", "bug", "#00ff00");
    source.edit_label("acme", "widgets", again, |label| {
        label.description = Some("Broken again".into());
    });
    source.edit_issue("acme", "widgets", 2, |issue| issue.labels = vec![again]);
    let report = after(&world, HOUR).await;
    assert_eq!(
        (report.labels_created, report.labels_updated),
        (0, 1),
        "{report:?}"
    );
    let taken = labels(&world);
    assert_eq!((taken.len(), taken[0].id), (1, copy.id));
    assert_eq!(taken[0].color, "#00ff00");
    assert_eq!(taken[0].description.as_deref(), Some("Broken again"));
    assert!(issue(&world, 1).labels.is_empty());
    assert_eq!(issue(&world, 2).labels, [copy.id]);

    let destination = &world.destination;
    destination.edit_issue("replicas", "widgets", theirs, |issue| issue.labels.clear());
    let report = after(&world, DAY).await;
    assert_eq!(report.labels_removed, 0, "{report:?}");
    assert_eq!(labels(&world).len(), 1);
}

/// ENG-74: also in the very pass that finds the first one deleted, whose label no copy of an
/// issue keeps then.
#[tokio::test(flavor = "multi_thread")]
async fn a_label_deleted_and_made_again_keeps_its_copy_for_native_issues() {
    let (world, bug, _) = used().await;
    let copy = labels(&world)[0].clone();
    native(&world, |issue| issue.labels = vec![copy.id]);
    world.source.delete_label("acme", "widgets", bug);
    world
        .source
        .create_label("acme", "widgets", "bug", "#d73a4a");
    after(&world, HOUR).await;
    let taken = labels(&world);
    assert_eq!((taken.len(), taken[0].id), (1, copy.id));
    assert_eq!(taken[0].description.as_deref().unwrap_or_default(), "");
    assert!(issue(&world, 1).labels.is_empty() && issue(&world, 2).labels.is_empty());
}

/// ENG-A17 (part), ENG-75, ENG-78: a label the destination won't delete stays Strait's, with one
/// record, until `strait retry`.
#[tokio::test(flavor = "multi_thread")]
async fn a_label_that_cant_be_deleted_is_set_aside() {
    let (world, bug, _) = used().await;
    let destination = &world.destination;
    destination.refuse_writes(422, |method, _, _| *method == Method::DELETE);
    world.source.delete_label("acme", "widgets", bug);
    let report = after(&world, HOUR).await;
    assert_eq!(
        (report.rejected, report.labels_removed),
        (1, 0),
        "{report:?}"
    );
    assert_eq!(world.statuses("label"), ["pending-delete"]);
    let mut seen = destination.requests().len();
    after(&world, DAY).await;
    let of_labels = |_: &Method, path: &str| path.contains("/labels/");
    assert_eq!(asked(&world, &mut seen, of_labels), 0);

    destination.accept_writes();
    world.retry(Some("acme/widgets"), None).await.unwrap();
    let report = after(&world, HOUR).await;
    assert_eq!(report.labels_removed, 1, "{report:?}");
    assert!(world.statuses("label").is_empty());
}

/// ENG-75: one a person deleted on the replica meanwhile is there no more, which is all that was
/// asked.
#[tokio::test(flavor = "multi_thread")]
async fn a_label_already_gone_from_the_replica_is_forgotten() {
    let (world, bug, _) = used().await;
    let copy = labels(&world)[0].id;
    world.destination.delete_label("replicas", "widgets", copy);
    world.source.delete_label("acme", "widgets", bug);
    let report = after(&world, HOUR).await;
    assert_eq!((report.rejected, report.corrections), (0, 0), "{report:?}");
    assert!(world.statuses("label").is_empty());
}
