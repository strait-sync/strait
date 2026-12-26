// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The engine against the example connector: a fake-forge organization replicated to
//! another fake forge, on the loopback interface, with time read from a fake clock only
//! (PROTO-34, ticket #10).

#[allow(dead_code)]
mod support;

use jiff::SignedDuration;
use strait_engine::sync_log::Kind;
use strait_engine::{DeletionBound, Report};
use support::{DESTINATION_TOKEN, SOURCE_TOKEN, T0, World, refs};

#[tokio::test(flavor = "multi_thread")]
async fn an_organizations_repositories_and_refs_are_replicated_to_another_fake_forge() {
    let world = World::new().await;

    let mut report = world.run_once().await;
    // The sweep, then the one repository's refs, each estimated before it ran and its
    // cost recorded (ENG-6).
    let widgets = world.source.get("acme", "widgets").unwrap().id.to_string();
    let passes: Vec<_> = report
        .passes
        .iter()
        .map(|pass| (pass.kind.as_str(), pass.scope.as_str()))
        .collect();
    assert_eq!(passes, [("sweep", "acme"), ("refs", widgets.as_str())]);
    assert!(
        report
            .passes
            .iter()
            .all(|pass| !pass.estimated.is_empty() && !pass.actual.is_empty()),
        "{:?}",
        report.passes
    );
    report.passes.clear();
    report.slots.clear();
    assert_eq!(
        report,
        Report {
            repositories: 1,
            provisioned: 1,
            refs_pushed: 4,
            // Public on its source, held private by the default ceiling (ENG-60).
            capped: 1,
            // The reconciliation pass runs on the source's instance (ENG-11).
            deletion_bounds: [(
                "main".to_string(),
                DeletionBound::Within(SignedDuration::from_hours(24)),
            )]
            .into(),
            ..Report::default()
        }
    );

    // The replica: private, every feature off, the source's page as its website...
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert_eq!(replica.visibility, strait_sdk::model::Visibility::Private);
    assert!(replica.features_off);
    assert_eq!(
        replica.website,
        Some(format!("{}acme/widgets", world.source.url()))
    );
    // ...with the source's branches and tags, and Strait's repository marker.
    let source = refs(&world.source.path("acme", "widgets"));
    let mut replicated = refs(&world.destination.path("replicas", "widgets"));
    assert!(replicated.remove("refs/strait/replica").is_some());
    assert_eq!(replicated, source);
    // Only what acme owns: ada's repository stays on the source.
    assert!(world.destination.get("replicas", "dotfiles").is_none());

    // Each forge saw only its own token, and the engine's User-Agent.
    for (forge, token) in [
        (&world.source, SOURCE_TOKEN),
        (&world.destination, DESTINATION_TOKEN),
    ] {
        for request in forge.requests() {
            assert_eq!(request.token.as_deref(), Some(token), "{}", request.path);
            assert!(
                request
                    .user_agent
                    .as_deref()
                    .is_some_and(|agent| agent.starts_with("strait/") || agent.starts_with("git/")),
                "{:?}",
                request.user_agent
            );
        }
    }

    // A push moves and deletes refs, and the next run follows.
    world.push(&format!(
        "git checkout -q main && echo three > f && git commit -qam three
         git push -q {widgets} main :feature",
        widgets = world.source.path("acme", "widgets").display()
    ));
    let report = world.run_once().await;
    assert_eq!((report.refs_pushed, report.refs_deleted), (1, 1));
    let mut replicated = refs(&world.destination.path("replicas", "widgets"));
    replicated.remove("refs/strait/replica");
    assert_eq!(replicated, refs(&world.source.path("acme", "widgets")));
}

/// A ref change the source's last push doesn't show is caught by the daily listing of the
/// refs (GIT-6), on the engine's clock alone.
#[tokio::test(flavor = "multi_thread")]
async fn refs_a_push_date_misses_are_listed_again_after_a_day_on_the_clock() {
    let world = World::new().await;
    world.run_once().await;
    let mut seen = 0;
    world.source_git_requests(&mut seen);

    // The branch moves on the source, and the forge's last push stays where it was.
    world.work(&format!(
        "git checkout -q main && echo missed > f && git commit -qam missed
         git push -q {widgets} main",
        widgets = world.source.path("acme", "widgets").display()
    ));
    let source = refs(&world.source.path("acme", "widgets"));

    world.clock.advance(SignedDuration::from_hours(23));
    let report = world.run_once().await;
    assert_eq!(report.refs_pushed, 0);
    assert_eq!(world.source_git_requests(&mut seen), 0, "not listed yet");

    world.clock.advance(SignedDuration::from_hours(1));
    let report = world.run_once().await;
    assert_eq!(report.refs_pushed, 1);
    assert!(world.source_git_requests(&mut seen) > 0);
    let mut replicated = refs(&world.destination.path("replicas", "widgets"));
    replicated.remove("refs/strait/replica");
    assert_eq!(replicated, source);
}

/// A loss that depends on the object's value is one `degraded` entry for that object, and
/// none for the others (ENG-39, ENG-A11).
#[tokio::test(flavor = "multi_thread")]
async fn a_value_dependent_loss_logs_one_degraded_entry_for_its_object() {
    let world = World::new().await;
    // Its source URL is longer than the website the fake forge keeps.
    let long = "a-repository-whose-name-makes-its-url-too-long";
    world.source.repository("acme", long);

    let report = world.run_once().await;
    assert_eq!((report.provisioned, report.failures), (2, 0));
    assert_eq!(
        world.destination.get("replicas", long).unwrap().website,
        None
    );

    let log = world.log();
    assert_eq!(log.len(), 1, "{log:#?}");
    let entry = &log[0].entry;
    assert_eq!(entry.kind, Kind::Degraded);
    assert_eq!(entry.origin, Some(world.origin(long)));
    assert_eq!(entry.field.as_deref(), Some("signpost"));
    let copy = entry.copy.as_ref().unwrap();
    assert_eq!(
        (copy.sync.as_str(), copy.destination.as_str()),
        ("main", "home")
    );
    assert_eq!(
        copy.key.clone().unwrap(),
        world
            .destination
            .get("replicas", long)
            .unwrap()
            .id
            .to_string()
    );
    assert_eq!(entry.at, T0);
}
