// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Labels and milestones from a fake-forge source to a fake-forge destination: written
//! before the issues, which carry them natively, kept up to date, and a field the
//! destination holds degraded whatever its value recorded once per capability scope
//! (ticket #24).

#[allow(dead_code)]
mod support;

use jiff::SignedDuration;
use jiff::civil::Date;
use rusqlite::Connection;
use strait_engine::sync_log::Kind;
use strait_sdk::model::MilestoneState;
use support::World;

fn closed_at_entries(world: &World) -> usize {
    world
        .log()
        .iter()
        .filter(|logged| {
            logged.entry.kind == Kind::Degraded
                && logged.entry.field.as_deref() == Some("milestone.closed_at")
        })
        .count()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_issue_carrying_a_label_and_a_milestone_shows_both_natively_on_its_copy() {
    let world = World::new().await;
    let bug = world
        .source
        .create_label("acme", "widgets", "area/ui", "#c5def5");
    let v1 = world.source.create_milestone("acme", "widgets", "v1.0");
    world
        .source
        .edit_milestone("acme", "widgets", v1, |milestone| {
            milestone.due = Some(Date::constant(2026, 12, 24));
        });
    let number = world
        .source
        .open_issue("acme", "widgets", "ada", "Widgets break", None);
    world.source.edit_issue("acme", "widgets", number, |issue| {
        issue.labels = vec![bug];
        issue.milestone = Some(v1);
    });

    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(
        (
            report.labels_created,
            report.milestones_created,
            report.issues_created
        ),
        (1, 1, 1)
    );

    let labels = world.destination.labels("replicas", "widgets");
    assert_eq!(labels.len(), 1);
    assert_eq!(
        (labels[0].name.as_str(), labels[0].color.as_str()),
        ("area/ui", "#c5def5")
    );
    let milestones = world.destination.milestones("replicas", "widgets");
    assert_eq!(milestones.len(), 1);
    assert_eq!(milestones[0].title, "v1.0");
    assert_eq!(milestones[0].due, Some(Date::constant(2026, 12, 24)));

    let copy = &world.destination.issues("replicas", "widgets")[0];
    assert_eq!(copy.labels, [labels[0].id]);
    assert_eq!(copy.milestone, Some(milestones[0].id));
    // Held natively, the milestone isn't rendered on the fields line too (ENG-48).
    let body = copy.body.as_deref().unwrap();
    assert!(!body.contains("Milestone:"), "{body}");

    // The collection-listing cadence ran with the pass, and waits its interval (ENG-10).
    let due: String = Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .query_row(
            "SELECT due FROM schedule WHERE slot = 'collection_listing'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        due.parse::<jiff::Timestamp>().unwrap(),
        world.now() + SignedDuration::from_hours(1)
    );

    // A quiet pass writes nothing.
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(
        (
            report.labels_created + report.labels_updated,
            report.milestones_created + report.milestones_updated,
            report.issues_updated
        ),
        (0, 0, 0),
        "{report:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn edits_reach_the_copies_and_closed_at_is_degraded_once_per_scope() {
    let world = World::new().await;
    let bug = world
        .source
        .create_label("acme", "widgets", "bug", "#d73a4a");
    let v1 = world.source.create_milestone("acme", "widgets", "v1.0");
    let v2 = world.source.create_milestone("acme", "widgets", "v2.0");
    world
        .source
        .edit_milestone("acme", "widgets", v1, |milestone| {
            milestone.due = Some(Date::constant(2026, 12, 24));
        });
    world.run_once().await;
    assert_eq!(closed_at_entries(&world), 0);

    world.clock.advance(SignedDuration::from_mins(5));
    world.source.edit_label("acme", "widgets", bug, |label| {
        label.color = "#000000".into();
        label.description = Some("Something isn't working".into());
    });
    world
        .source
        .edit_milestone("acme", "widgets", v1, |milestone| {
            milestone.due = None;
            milestone.state = MilestoneState::Closed;
            milestone.closed_at = Some(milestone.updated_at);
        });
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!((report.labels_updated, report.milestones_updated), (1, 1));

    let label = &world.destination.labels("replicas", "widgets")[0];
    assert_eq!(label.color, "#000000");
    assert_eq!(
        label.description.as_deref(),
        Some("Something isn't working")
    );
    let milestone = world
        .destination
        .milestones("replicas", "widgets")
        .into_iter()
        .find(|milestone| milestone.title == "v1.0")
        .unwrap();
    assert_eq!(milestone.state, MilestoneState::Closed);
    // A cleared due date clears the copy's.
    assert_eq!(milestone.due, None);
    // The destination stamps its own close time: one entry for its scope.
    assert_eq!(closed_at_entries(&world), 1);
    let entry = world
        .log()
        .into_iter()
        .find(|logged| logged.entry.field.as_deref() == Some("milestone.closed_at"))
        .unwrap()
        .entry;
    assert_eq!(entry.scope.as_deref(), Some("beta"));
    assert_eq!(entry.origin, None);

    // Another milestone closed records nothing more.
    world.clock.advance(SignedDuration::from_mins(5));
    world
        .source
        .edit_milestone("acme", "widgets", v2, |milestone| {
            milestone.state = MilestoneState::Closed;
            milestone.closed_at = Some(milestone.updated_at);
        });
    world.clock.advance(SignedDuration::from_mins(5));
    let report = world.run_once().await;
    assert_eq!(report.milestones_updated, 1, "{report:?}");
    assert_eq!(closed_at_entries(&world), 1);
}
