// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Labels and milestones deleted at the source (ticket #39: ENG-74, ENG-75; ENG-A17), from a
//! fake-forge source to a fake-forge destination: deleted there, unless an object Strait didn't
//! write uses them, which keeps them until it does no more.

#[allow(dead_code)]
mod support;

use std::sync::Mutex;

use http::Method;
use jiff::SignedDuration;
use strait_engine::Report;
use strait_engine::retry::Within;
use strait_engine::sync_log::{Entry, Kind};
use strait_fake_forge::api::{Issue, Label, Milestone};
use strait_fake_forge::{Answer, Forge};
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

/// Has the destination answer `answer` to the next `times` requests that `of` picks.
fn answer(world: &World, times: usize, answer: Answer, of: fn(&Method, &str) -> bool) {
    let left = Mutex::new(times);
    let destination: Forge = world.destination.clone();
    world.destination.on_api_request(move |method, path| {
        let mut left = left.lock().unwrap();
        if of(method, path) && *left > 0 {
            *left -= 1;
            destination.answer_api([answer]);
        }
    });
}

const LISTING: fn(&Method, &str) -> bool = |_, path| path.contains("/carriers");
const DELETE: fn(&Method, &str) -> bool = |method, _| *method == Method::DELETE;

/// ENG-74, where no two may have one name, as on GitLab: a label or a milestone deleted at the
/// source and made again under its name waits for the first one's copy to go when that takes
/// another cycle, and gets its own then, which the issues that carry it take.
#[tokio::test(flavor = "multi_thread")]
async fn one_made_again_waits_for_the_deletion_of_the_first() {
    for failing in [LISTING, DELETE] {
        let (world, bug, v1) = used().await;
        world.destination.refuse_taken_names();
        let source = &world.source;
        source.delete_label("acme", "widgets", bug);
        source.delete_milestone("acme", "widgets", v1);
        let bug = source.create_label("acme", "widgets", "bug", "#00ff00");
        let v1 = source.create_milestone("acme", "widgets", "v1");
        source.edit_issue("acme", "widgets", 1, |issue| {
            issue.labels = vec![bug];
            issue.milestone = Some(v1);
        });
        answer(&world, 1, Answer::Unavailable(503), failing);
        world.clock.advance(HOUR);
        let report = world.run_once().await;
        assert_eq!(report.rejected, 0, "{report:?}");
        for _ in 0..2 {
            after(&world, HOUR).await;
        }
        let (labels, milestones) = (labels(&world), milestones(&world));
        assert_eq!((labels.len(), milestones.len()), (1, 1), "{labels:?}");
        assert_eq!(labels[0].color, "#00ff00");
        let one = issue(&world, 1);
        assert_eq!(one.labels, [labels[0].id]);
        assert_eq!(one.milestone, Some(milestones[0].id));
    }
}

/// ENG-74, ENG-28: one refused because the first one's copy, which the destination won't delete,
/// has its name is tried again once that is gone, and its refusal told once.
#[tokio::test(flavor = "multi_thread")]
async fn one_whose_name_a_refused_deletion_holds_is_tried_again_once_it_is_free() {
    let (world, bug, _) = used().await;
    let destination = &world.destination;
    destination.refuse_taken_names();
    destination.refuse_writes(422, |method, _, _| *method == Method::DELETE);
    let source = &world.source;
    source.delete_label("acme", "widgets", bug);
    source.create_label("acme", "widgets", "bug", "#00ff00");
    let report = after(&world, HOUR).await;
    assert_eq!(report.rejected, 2, "{report:?}");
    after(&world, DAY).await;
    assert_eq!(entries(&world, Kind::Rejected).len(), 2);

    destination.accept_writes();
    let first = format!("alpha:label:{bug}");
    let within = Within {
        repository: None,
        destination: None,
        object: Some(&first),
    };
    world.retry_within(within).await.unwrap();
    let report = after(&world, HOUR).await;
    assert_eq!(
        (report.labels_removed, report.labels_created),
        (1, 1),
        "{report:?}"
    );
    assert_eq!(labels(&world)[0].color, "#00ff00");
}

/// ENG-28, ENG-74: a daily look the destination refuses is no more asked for until something
/// changes, and leaves nothing behind once one is answered.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_look_at_a_kept_label_is_set_aside() {
    let (world, bug, _) = used().await;
    let copy = labels(&world)[0].id;
    let theirs = native(&world, |issue| issue.labels = vec![copy]);
    world.source.delete_label("acme", "widgets", bug);
    after(&world, HOUR).await;

    answer(&world, 1, Answer::Refused(422), LISTING);
    let report = after(&world, DAY).await;
    assert_eq!(report.rejected, 1, "{report:?}");
    let mut seen = world.destination.requests().len();
    after(&world, HOUR).await;
    after(&world, DAY).await;
    assert_eq!(asked(&world, &mut seen, LISTING), 0);

    let destination = &world.destination;
    destination.edit_issue("replicas", "widgets", theirs, |issue| issue.labels.clear());
    world.retry(Some("acme/widgets"), None).await.unwrap();
    let report = after(&world, HOUR).await;
    assert_eq!(report.labels_removed, 1, "{report:?}");
}

/// ENG-14, ENG-74: so is one that makes the destination fail, but for a day: answered then, the
/// label is Strait's as before, no longer rejected.
#[tokio::test(flavor = "multi_thread")]
async fn a_look_at_a_kept_label_that_fails_is_tried_again_a_day_later() {
    let (world, bug, _) = used().await;
    let copy = labels(&world)[0].id;
    let theirs = native(&world, |issue| issue.labels = vec![copy]);
    world.source.delete_label("acme", "widgets", bug);
    after(&world, HOUR).await;

    answer(&world, 3, Answer::Unavailable(503), LISTING);
    world.clock.advance(DAY);
    let mut rejected = 0;
    for _ in 0..4 {
        rejected += world.run_once().await.rejected;
        world.clock.advance(HOUR);
    }
    assert_eq!(rejected, 1);
    let mut seen = world.destination.requests().len();
    after(&world, DAY).await;
    assert_eq!(asked(&world, &mut seen, LISTING), 1);
    assert_eq!(entries(&world, Kind::Cleared).len(), 1);
    assert_eq!(issue(&world, theirs).labels, [copy]);
}

/// ENG-29, ENG-74: a milestone a person gives a copy whose own went with the source's is an edit
/// like another, which the next write takes back and logs.
#[tokio::test(flavor = "multi_thread")]
async fn a_milestone_given_in_place_of_a_deleted_one_is_drift() {
    let (world, _, v1) = used().await;
    world.source.delete_milestone("acme", "widgets", v1);
    after(&world, HOUR).await;
    let destination = &world.destination;
    let theirs = destination.create_milestone("replicas", "widgets", "theirs");
    destination.edit_issue("replicas", "widgets", 1, |issue| {
        issue.milestone = Some(theirs);
    });
    world.source.edit_issue("acme", "widgets", 1, |issue| {
        issue.title = "One, again".into();
    });
    let report = after(&world, HOUR).await;
    assert_eq!(report.corrections, 1, "{report:?}");
    assert_eq!(issue(&world, 1).milestone, None);
}

/// ENG-73: a label made after a sync listed its repository's, which another sync of the same
/// source records first, isn't one the source deleted: both replicas get it.
#[tokio::test(flavor = "multi_thread")]
async fn a_label_made_since_a_sync_s_listing_is_not_taken_for_a_deleted_one() {
    let world = World::with(
        r#"[syncs.second]
        source = { credential = "ada", org = "acme" }

        [syncs.second.destinations.home]
        credential = "bot"
        org = "others""#,
    )
    .await;
    world.destination.organization("others");
    world.destination.set_owner("others", "strait-bot", true);
    let source = &world.source;
    let names = ["a", "b", "c", "d", "e", "f"];
    let made = names.map(|name| source.create_label("acme", "widgets", name, "#d73a4a"));
    after(&world, HOUR).await;

    // The first sync's replica has them all to make again, so that the other is done first.
    for label in labels(&world) {
        let destination = &world.destination;
        destination.delete_label("replicas", "widgets", label.id);
    }
    for label in made {
        source.edit_label("acme", "widgets", label, |label| {
            label.color = "#00ff00".into()
        });
    }
    let listings = Mutex::new(0);
    let forge: Forge = source.clone();
    source.on_api_request(move |method, path| {
        let mut listings = listings.lock().unwrap();
        if *method == Method::GET && path.ends_with("/widgets/labels") {
            *listings += 1;
            if *listings == 2 {
                forge.create_label("acme", "widgets", "new", "#0000ff");
            }
        }
    });
    for _ in 0..2 {
        after(&world, HOUR).await;
        let statuses = world.statuses("label");
        assert!(
            statuses.iter().all(|status| status == "written"),
            "{statuses:?}"
        );
    }
    for owner in ["replicas", "others"] {
        let labels = world.destination.labels(owner, "widgets");
        let made = labels.iter().filter(|label| label.name == "new").count();
        assert_eq!((labels.len(), made), (7, 1), "{owner}");
    }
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
