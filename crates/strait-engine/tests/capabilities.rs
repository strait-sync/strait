// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Capabilities, from a fake-forge source to a fake-forge destination: what the probes
//! find, per scope; a field the destination drops, downgraded once and the issue rewritten
//! with its rendering; lifted only by a probe with another result; the container probes'
//! triggers; the account's role and permissions refusing a destination; and no request a
//! drift check would make; a token lacking a scope downgrading what it refused for the
//! organization; and `strait retry` lifting what lies within its scope alone (ticket #27:
//! ENG-34 to ENG-38, PROTO-32, ST-16, FJ-6, FJ-13; ENG-A8, ENG-A10, PROTO-A10, ST-A3 in
//! part).

#[allow(dead_code)]
mod support;

use jiff::SignedDuration;
use rusqlite::Connection;
use strait_engine::credential;
use strait_engine::sync_log::Kind;
use strait_engine::{Daemon, Registry, Stop};
use strait_sdk::model::Visibility;
use support::{World, registry};

/// A capability row: scope, capability, value, source, reason, and the token scopes.
type CapabilityRow = (String, String, String, String, String, Option<String>);

fn capabilities(world: &World) -> Vec<CapabilityRow> {
    let connection = Connection::open(world.dir.join("data/state.sqlite")).unwrap();
    let mut statement = connection
        .prepare(
            "SELECT scope, capability, value, source, reason, lacking FROM capabilities
             ORDER BY scope, capability",
        )
        .unwrap();
    statement
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// The capability entries of the sync log: scope, capability, before and after.
fn entries(world: &World) -> Vec<(String, String, Option<String>, Option<String>)> {
    world
        .log()
        .into_iter()
        .filter(|logged| logged.entry.kind == Kind::Capability)
        .map(|logged| {
            let entry = logged.entry;
            (
                entry.scope.unwrap_or_default(),
                entry.field.unwrap_or_default(),
                entry.before,
                entry.after,
            )
        })
        .collect()
}

fn row(scope: &str, capability: &str, value: &str, source: &str, reason: &str) -> CapabilityRow {
    (
        scope.into(),
        capability.into(),
        value.into(),
        source.into(),
        reason.into(),
        None,
    )
}

/// The replica's key on the destination.
fn replica_key(world: &World) -> String {
    world
        .destination
        .get("replicas", "widgets")
        .unwrap()
        .id
        .to_string()
}

/// The container probes the destination answered since the start.
fn container_probes(world: &World) -> usize {
    world
        .destination
        .requests()
        .iter()
        .filter(|request| request.path.ends_with("/permissions"))
        .count()
}

/// The next cycle, five minutes later.
async fn next(world: &World) -> strait_engine::Report {
    world.clock.advance(SignedDuration::from_mins(5));
    world.run_once().await
}

/// ENG-A10, PROTO-A10 (part), ST-A3 (part): a milestone the replica drops downgrades the
/// capability once, for the scope the manifest gives it, and the issue is rewritten with the
/// milestone on its fields line; a later write's success, a restart and a probe with the
/// same result don't lift it; a probe with another result does, and re-renders the issue.
#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_milestone_downgrades_once_until_a_probe_finds_another_result() {
    let world = World::new().await;
    let v1 = world.source.create_milestone("acme", "widgets", "v1.0");
    let number = world
        .source
        .open_issue("acme", "widgets", "ada", "Widgets break", None);
    world.source.edit_issue("acme", "widgets", number, |issue| {
        issue.milestone = Some(v1);
    });
    world
        .destination
        .drop_issue_milestones("replicas", "widgets", true);

    // The drop is found by the create, and the same cycle's gradual queue rewrites the issue.
    let report = world.run_once().await;
    assert_eq!(
        (
            report.issues_created,
            report.issues_updated,
            report.failures
        ),
        (1, 1, 0),
        "{report:?}"
    );
    let scope = format!("beta:repository:{}", replica_key(&world));
    let downgraded = row(
        &scope,
        "issue.milestone",
        "downgraded",
        "outcome",
        "dropped",
    );
    assert_eq!(capabilities(&world), std::slice::from_ref(&downgraded));
    let entry = (
        scope.clone(),
        "issue.milestone".to_string(),
        None,
        Some("downgraded".to_string()),
    );
    assert_eq!(entries(&world), std::slice::from_ref(&entry));

    // Rewritten with the documented rendering: the milestone on the fields line.
    let copy = &world.destination.issues("replicas", "widgets")[0];
    assert_eq!(copy.milestone, None);
    let body = copy.body.clone().unwrap();
    assert!(body.contains("Milestone: v1.0"), "{body}");
    let report = next(&world).await;
    assert_eq!(report.issues_updated, 0, "{report:?}");
    assert_eq!(
        entries(&world),
        std::slice::from_ref(&entry),
        "recorded once"
    );

    // A later write that succeeds lifts nothing, and neither does a restart that probes the
    // same result: each run here is a start.
    world.source.edit_issue("acme", "widgets", number, |issue| {
        issue.title = "Widgets break often".into();
    });
    let report = next(&world).await;
    assert_eq!(report.issues_updated, 1, "{report:?}");
    world.clock.advance(SignedDuration::from_hours(24));
    world.run_once().await;
    assert_eq!(capabilities(&world), std::slice::from_ref(&downgraded));
    let body = world.destination.issues("replicas", "widgets")[0]
        .body
        .clone()
        .unwrap();
    assert!(body.contains("Milestone: v1.0"), "{body}");

    // A probe with another result lifts it, and the issue is rendered again: the
    // milestone natively, once the replica keeps it.
    world
        .destination
        .drop_issue_milestones("replicas", "widgets", false);
    world
        .destination
        .set_issue_dependencies("replicas", "widgets", false);
    world.clock.advance(SignedDuration::from_hours(24));
    // The probe runs before the drain: the same cycle re-renders the issue.
    let report = world.run_once().await;
    assert!(
        capabilities(&world).is_empty(),
        "{:?}",
        capabilities(&world)
    );
    assert_eq!(report.issues_updated, 1, "{report:?}");
    let copy = &world.destination.issues("replicas", "widgets")[0];
    let milestone = world.destination.milestones("replicas", "widgets")[0].id;
    assert_eq!(copy.milestone, Some(milestone));
    assert!(!copy.body.clone().unwrap().contains("Milestone:"));
    assert_eq!(
        entries(&world),
        [
            entry,
            (
                scope,
                "issue.milestone".to_string(),
                Some("downgraded".to_string()),
                None
            )
        ]
    );
}

/// ENG-37: the issues written after the one whose write found the milestone dropped are
/// rendered with it on their fields line, in the same drain: none is left without it.
#[tokio::test(flavor = "multi_thread")]
async fn the_issues_after_a_dropped_milestone_carry_it_on_their_fields_line() {
    let world = World::new().await;
    let v1 = world.source.create_milestone("acme", "widgets", "v1.0");
    for title in ["Widgets break", "Widgets bend"] {
        let number = world
            .source
            .open_issue("acme", "widgets", "ada", title, None);
        world.source.edit_issue("acme", "widgets", number, |issue| {
            issue.milestone = Some(v1);
        });
    }
    world
        .destination
        .drop_issue_milestones("replicas", "widgets", true);
    world.run_once().await;
    next(&world).await;

    let copies = world.destination.issues("replicas", "widgets");
    assert_eq!(copies.len(), 2);
    for copy in copies {
        let body = copy.body.clone().unwrap_or_default();
        assert!(body.contains("Milestone: v1.0"), "{}: {body}", copy.title);
    }
}

/// A daemon on the world, as `strait run` opens it.
async fn daemon<'a>(world: &'a World, registry: &'a Registry) -> Daemon<'a> {
    Daemon::open(
        &world.config,
        &world.data,
        registry,
        &world.pacing,
        &Stop::default(),
    )
    .await
    .unwrap()
}

/// ENG-A10, ENG-36: the container probes run at start, when the instance's version or the
/// account changes, daily, and for a replica with no probe recorded; a replica Strait
/// created needs none, its creator holding every role on it.
#[tokio::test(flavor = "multi_thread")]
async fn the_container_probes_run_at_their_triggers_only() {
    let world = World::new().await;
    let registry = registry();
    let mut daemon = daemon(&world, &registry).await;
    daemon.next_cycle().await.unwrap();
    daemon.next_cycle().await.unwrap();
    assert_eq!(container_probes(&world), 0, "created by Strait");

    world.destination.set_version(Some("2.0.0"));
    daemon.next_cycle().await.unwrap();
    assert_eq!(container_probes(&world), 1, "a new version");
    daemon.next_cycle().await.unwrap();
    assert_eq!(container_probes(&world), 1);

    world.clock.advance(SignedDuration::from_hours(24));
    daemon.next_cycle().await.unwrap();
    assert_eq!(container_probes(&world), 2, "daily");

    // Another account behind the credential: a token of `strait-two`, an owner too, which a
    // person accepts with the daemon stopped (CLI-14).
    world
        .destination
        .user("strait-two", "fake-SENTINEL-second-token");
    world.destination.set_owner("replicas", "strait-two", true);
    std::fs::write(
        world.dir.join("destination-token"),
        "fake-SENTINEL-second-token\n",
    )
    .unwrap();
    daemon.next_cycle().await.unwrap_err();
    assert_eq!(container_probes(&world), 2, "not accepted yet");
    drop(daemon);
    credential::accept(&world.config, &world.data, "bot").unwrap();
    let mut daemon = self::daemon(&world, &registry).await;
    daemon.next_cycle().await.unwrap();
    assert_eq!(container_probes(&world), 3, "a new account");

    // A replica with no probe recorded, as one an earlier release created, joins with one.
    Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .execute(
            "DELETE FROM probes WHERE scope LIKE 'beta:repository:%'",
            [],
        )
        .unwrap();
    daemon.next_cycle().await.unwrap();
    assert_eq!(container_probes(&world), 4, "a container joining");
    daemon.next_cycle().await.unwrap();
    assert_eq!(container_probes(&world), 4);

    // A restart probes again.
    drop(daemon);
    world.run_once().await;
    assert_eq!(container_probes(&world), 5, "at start");
}

/// ENG-36: two destinations behind one credential each probe their own replicas at a
/// trigger: the first doesn't spend the second's.
#[tokio::test(flavor = "multi_thread")]
async fn each_destination_behind_one_credential_probes_its_replicas() {
    let world =
        World::with("[syncs.main.destinations.spare]\ncredential = \"bot\"\norg = \"spares\"")
            .await;
    world.destination.organization("spares");
    world.destination.set_owner("spares", "strait-bot", true);
    let registry = registry();
    let mut daemon = daemon(&world, &registry).await;
    daemon.next_cycle().await.unwrap();
    assert!(world.destination.get("spares", "widgets").is_some());
    let probed = |world: &World| -> Vec<String> {
        world
            .destination
            .requests()
            .iter()
            .filter(|request| request.path.ends_with("/permissions"))
            .map(|request| request.path.clone())
            .collect()
    };
    world.destination.set_version(Some("2.0.0"));
    daemon.next_cycle().await.unwrap();
    let mut seen = probed(&world);
    seen.sort();
    assert_eq!(
        seen,
        [
            "/api/repositories/replicas/widgets/permissions",
            "/api/repositories/spares/widgets/permissions"
        ]
    );
}

/// ADR 0016's lift rule: a probe that couldn't read a value the last one read, such as a
/// version a failed request didn't return, lifts nothing; one that reads another does.
#[tokio::test(flavor = "multi_thread")]
async fn a_probe_that_reads_less_lifts_nothing() {
    let world = World::with(
        "ceiling = \"public\"\n[syncs.main.destinations.home.protections]\ncreate_private = false",
    )
    .await;
    world.destination.set_version(Some("2.0.0"));
    world.destination.force_private(true);
    world.run_once().await;
    let widening = row(
        "beta",
        "repository.visibility",
        "downgraded",
        "outcome",
        "dropped",
    );
    assert_eq!(capabilities(&world), std::slice::from_ref(&widening));

    world.destination.set_version(None);
    world.destination.force_private(false);
    let report = next(&world).await;
    assert_eq!(report.widened, 0, "{report:?}");
    assert_eq!(capabilities(&world), std::slice::from_ref(&widening));

    world.destination.set_version(Some("2.0.1"));
    next(&world).await;
    assert!(
        capabilities(&world).is_empty(),
        "{:?}",
        capabilities(&world)
    );
    next(&world).await;
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert_eq!(replica.visibility, Visibility::Public);
}

/// FJ-6, ENG-38: a replica without Admin has its settings and archiving not held, from the
/// probe, with the reason; once Admin is back, a probe upgrades both, and the settings are
/// written again.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_without_admin_holds_no_settings_until_a_probe_finds_admin() {
    let world = World::new().await;
    world.run_once().await;
    let scope = format!("beta:repository:{}", replica_key(&world));
    world
        .destination
        .set_permissions("replicas", "widgets", true, false);
    world.destination.set_version(Some("2.0.0"));
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(
        capabilities(&world),
        [
            row(&scope, "replica_settings", "not_held", "probe", "role"),
            row(&scope, "repository.archived", "not_held", "probe", "role"),
        ]
    );

    // Archived at the source: the replica isn't, since its archiving isn't held.
    world
        .source
        .update_repository("acme", "widgets", |widgets| widgets.archived = true);
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert!(
        !world
            .destination
            .get("replicas", "widgets")
            .unwrap()
            .archived
    );

    world
        .destination
        .set_permissions("replicas", "widgets", true, true);
    world.destination.set_version(Some("2.0.1"));
    let before = world.destination.requests().len();
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert!(
        capabilities(&world).is_empty(),
        "{:?}",
        capabilities(&world)
    );
    let settings = world.destination.requests()[before..]
        .iter()
        .filter(|request| {
            request.method == "PATCH" && request.path == "/api/repositories/replicas/widgets"
        })
        .count();
    assert!(settings >= 1, "the settings are written again");
    assert!(
        world
            .destination
            .get("replicas", "widgets")
            .unwrap()
            .archived
    );
}

/// FJ-6: an account with neither the Owner role nor the right to create repositories fails
/// the sync, as does one that can't push to a replica it has, each before anything but a
/// narrowing is written; one that can create repositories without owning the organization
/// is taken, deletion degraded.
#[tokio::test(flavor = "multi_thread")]
async fn the_accounts_role_and_push_decide_whether_a_destination_is_taken() {
    let world = World::new().await;
    world.run_once().await;

    world.destination.set_owner("replicas", "strait-bot", false);
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    let namespace = format!("beta:namespace:{}", world.destination.id("replicas"));
    assert_eq!(
        capabilities(&world),
        [row(
            &namespace,
            "repository.delete",
            "degraded",
            "probe",
            "role"
        )]
    );

    // Nothing is written to a destination the sync is refused on: a commit isn't pushed.
    let replica_main = || support::refs(&world.replica())["refs/heads/main"].clone();
    let before = replica_main();
    world.commit_on_source("refused");
    world
        .destination
        .set_can_create("replicas", "strait-bot", false);
    let report = next(&world).await;
    assert_eq!(report.failures, 1, "{report:?}");
    assert_eq!(replica_main(), before);

    world
        .destination
        .set_can_create("replicas", "strait-bot", true);
    world
        .destination
        .set_permissions("replicas", "widgets", false, false);
    world.destination.set_version(Some("2.0.0"));
    let report = next(&world).await;
    assert_eq!(report.failures, 1, "{report:?}");
    assert_eq!(replica_main(), before);

    // Push back: the next probes take the destination again, and the commit lands.
    world
        .destination
        .set_permissions("replicas", "widgets", true, true);
    world.destination.set_version(Some("2.0.1"));
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_ne!(replica_main(), before);
}

/// FJ-6, ENG-61: a destination refused for a replica it can't push to still has its
/// narrowings written in the cycle that refuses it: a source gone private is private on
/// its replica, and nothing else reaches it.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_destination_still_narrows_what_its_source_made_private() {
    let world = World::with("ceiling = \"public\"").await;
    world.run_once().await;
    let replica = || world.destination.get("replicas", "widgets").unwrap();
    assert_eq!(replica().visibility, Visibility::Public);
    let replica_main = || support::refs(&world.replica())["refs/heads/main"].clone();
    let before = replica_main();

    world.commit_on_source("refused");
    world
        .source
        .update_repository("acme", "widgets", |widgets| {
            widgets.visibility = Visibility::Private;
        });
    world
        .destination
        .set_permissions("replicas", "widgets", false, true);
    world.destination.set_version(Some("2.0.0"));
    let report = next(&world).await;
    assert_eq!((report.failures, report.narrowed), (1, 1), "{report:?}");
    assert_eq!(replica().visibility, Visibility::Private);
    assert_eq!(replica_main(), before);
}

/// GL-7, SCOPE-3: where only an owner changes a repository's visibility, an account that isn't
/// one is taken under a private ceiling alone: under a public one, the destination is refused
/// before anything but a narrowing is written.
#[tokio::test(flavor = "multi_thread")]
async fn a_ceiling_above_private_takes_an_account_that_can_change_visibility() {
    let refused = World::with("ceiling = \"public\"").await;
    let taken = World::with("ceiling = \"private\"").await;
    for world in [&refused, &taken] {
        world.destination.set_visibility_for_owners(true);
        world.destination.set_owner("replicas", "strait-bot", false);
    }
    let report = refused.run_once().await;
    assert_eq!(report.failures, 1, "{report:?}");
    assert!(refused.destination.get("replicas", "widgets").is_none());
    assert_eq!(capabilities(&refused), []);

    let report = taken.run_once().await;
    assert_eq!(report.failures, 0, "{report:?}");
    let replica = taken.destination.get("replicas", "widgets").unwrap();
    assert_eq!(replica.visibility, Visibility::Private);

    // Owner again: the next cycle takes the destination.
    refused
        .destination
        .set_owner("replicas", "strait-bot", true);
    let report = next(&refused).await;
    assert_eq!(report.failures, 0, "{report:?}");
    let replica = refused.destination.get("replicas", "widgets").unwrap();
    assert_eq!(replica.visibility, Visibility::Public);
}

/// GL-8, GL-13, ENG-38: a forge may tell a namespace's tier to its owners alone. An account
/// that loses Owner loses the tier with it, and what the role held is still recorded as not
/// held; Owner back lifts it.
#[tokio::test(flavor = "multi_thread")]
async fn a_role_lost_with_the_tier_it_read_is_recorded() {
    let world = World::new().await;
    world.destination.set_tier_for_owners(Some("free"));
    world.run_once().await;
    assert_eq!(capabilities(&world), []);

    world.destination.set_owner("replicas", "strait-bot", false);
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    let namespace = format!("beta:namespace:{}", world.destination.id("replicas"));
    let lowered = row(&namespace, "repository.delete", "degraded", "probe", "role");
    assert_eq!(capabilities(&world), [lowered]);

    world.destination.set_owner("replicas", "strait-bot", true);
    next(&world).await;
    assert_eq!(capabilities(&world), []);
}

/// GL-13, ENG-38: a repository limit that goes, as a group's does when its plan changes, is
/// another result for the namespace, not one that couldn't be read: it lifts what an outcome
/// lowered there.
#[tokio::test(flavor = "multi_thread")]
async fn a_repository_limit_that_goes_is_another_result() {
    let world = World::new().await;
    world
        .destination
        .set_repository_size_limit(Some(1024 * 1024 * 1024));
    world
        .source
        .open_issue("acme", "widgets", "ada", "Widgets break", None);
    world.destination.set_missing_scope(Some("write:issue"));
    world.run_once().await;
    let namespace = format!("beta:namespace:{}", world.destination.id("replicas"));
    let lowered = capabilities(&world);
    assert_eq!(lowered.len(), 1, "{lowered:?}");
    assert_eq!(
        (&lowered[0].0, lowered[0].1.as_str()),
        (&namespace, "issue")
    );

    // The same limit lifts nothing.
    world.destination.set_missing_scope(None);
    next(&world).await;
    assert_eq!(capabilities(&world), lowered);

    world.destination.set_repository_size_limit(None);
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert_eq!(capabilities(&world), []);
    assert_eq!(world.destination.issues("replicas", "widgets").len(), 1);
}

/// GIT-28, FJ-15: a replica's settings come before its content. A new replica whose
/// settings a token lacking a scope can't write gets nothing more, its refs included,
/// until `strait retry` lifts the downgrade.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_replica_gets_nothing_before_its_settings() {
    let world = World::new().await;
    world
        .destination
        .set_missing_scope(Some("write:repository"));
    let report = world.run_once().await;
    assert_eq!(report.failures, 1, "{report:?}");
    assert!(world.destination.get("replicas", "widgets").is_some());
    let refs = support::refs(&world.replica());
    assert!(!refs.contains_key("refs/heads/main"), "{refs:?}");
    assert!(world.destination.issues("replicas", "widgets").is_empty());

    // Waiting for `retry`, it is neither written nor counted again.
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert!(!support::refs(&world.replica()).contains_key("refs/heads/main"));

    world.destination.set_missing_scope(None);
    let lifted = world.retry(None, None).await.unwrap();
    assert_eq!(lifted.len(), 1, "{lifted:?}");
    let report = next(&world).await;
    assert_eq!(report.failures, 0, "{report:?}");
    assert!(support::refs(&world.replica()).contains_key("refs/heads/main"));
}

/// ENG-A8 (part), ENG-34: two days of a daemon's quiet cycles send the destination's API
/// nothing but the probes: no copy or collection is read on a schedule, and the container
/// probe, daily, reads the account's permissions on the replica, never its content. The
/// daily listing of the replica's refs belongs to its kept tips' expiry (GIT-16), and isn't
/// counted here, but for the lookup of where the replica is that comes before it (GIT-34).
#[tokio::test(flavor = "multi_thread")]
async fn quiet_cycles_send_the_destination_nothing_a_drift_check_would() {
    let world = World::new().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "Widgets break", None);
    let registry = registry();
    let mut daemon = daemon(&world, &registry).await;
    daemon.next_cycle().await.unwrap();
    let before = world.destination.requests().len();
    let start = world.now();
    while world.now() < start + SignedDuration::from_hours(48) {
        let report = daemon.next_cycle().await.unwrap();
        assert_eq!(report.failures, 0, "{report:?}");
    }
    let probes = [
        "/api/account",
        "/api/limits",
        "/api/fields",
        "/api/namespaces/replicas",
        "/api/namespaces/replicas/role",
        "/api/repositories/replicas/widgets/permissions",
    ];
    let requests = world.destination.requests();
    let other: Vec<_> = requests[before..]
        .iter()
        .filter(|request| request.path.starts_with("/api/"))
        .filter(|request| !probes.contains(&request.path.as_str()))
        .map(|request| format!("{} {}", request.method, request.path))
        .collect();
    let replica = world.destination.get("replicas", "widgets").unwrap().id;
    let lookup = format!("GET /api/repository-ids/{replica}");
    assert_eq!(other, [lookup.clone(), lookup], "daily");
    let containers = requests[before..]
        .iter()
        .filter(|request| request.path.ends_with("/permissions"))
        .count();
    assert_eq!(containers, 2, "daily");
}

/// The issue requests the destination answered since `seen`, which moves to the end.
fn issue_writes(world: &World, seen: &mut usize) -> usize {
    let requests = world.destination.requests();
    let writes = requests[*seen..]
        .iter()
        .filter(|request| request.method != "GET" && request.path.contains("/issues"))
        .count();
    *seen = requests.len();
    writes
}

/// ENG-37, FJ-6, PROTO-A10 (part): a write the token lacks a scope for downgrades its kind
/// for the organization once, naming the scope, and the issues wait unwritten; fixing the
/// token lifts nothing by itself, nor does a `retry` of one repository, outside that scope;
/// `retry --destination` does, and the issue is written.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_lacking_a_scope_waits_for_strait_retry_in_its_scope() {
    let world = World::new().await;
    world
        .source
        .open_issue("acme", "widgets", "ada", "Widgets break", None);
    world.destination.set_missing_scope(Some("write:issue"));

    let report = world.run_once().await;
    assert_eq!(
        (report.failures, report.issues_created),
        (1, 0),
        "{report:?}"
    );
    let namespace = format!("beta:namespace:{}", world.destination.id("replicas"));
    let mut refused = row(&namespace, "issue", "downgraded", "outcome", "refused");
    refused.5 = Some("write:issue".into());
    assert_eq!(capabilities(&world), [refused.clone()]);
    assert_eq!(entries(&world).len(), 1);

    // The next cycles write no issue, and count no failure: the capability waits.
    let mut seen = world.destination.requests().len();
    world.destination.set_missing_scope(None);
    let report = next(&world).await;
    assert_eq!(
        (report.failures, report.issues_created),
        (0, 0),
        "{report:?}"
    );
    assert_eq!(issue_writes(&world, &mut seen), 0);
    assert_eq!(capabilities(&world), [refused.clone()]);

    // A retry of one repository lifts nothing at the organization.
    assert_eq!(world.retry(Some("acme/widgets"), None).await.unwrap(), []);
    assert_eq!(capabilities(&world), [refused]);

    let lifted = world.retry(None, Some("home")).await.unwrap();
    assert_eq!(lifted.len(), 1, "{lifted:?}");
    assert_eq!(
        (lifted[0].capability.as_str(), lifted[0].lacking.as_deref()),
        ("issue", Some("write:issue"))
    );
    assert!(capabilities(&world).is_empty());
    let report = next(&world).await;
    assert_eq!(
        (report.failures, report.issues_created),
        (0, 1),
        "{report:?}"
    );
    let logged = entries(&world);
    assert_eq!(
        logged.last().unwrap(),
        &(
            namespace,
            "issue".to_string(),
            Some("downgraded".to_string()),
            None
        )
    );
}

/// PROTO-A10 (part), ENG-A10 (part): `retry` of a repository lifts the downgrade of its
/// replica, and the issue is rendered again; one of another destination's scope stays.
#[tokio::test(flavor = "multi_thread")]
async fn strait_retry_lifts_a_replicas_downgrade_and_re_renders_its_issues() {
    let world = World::new().await;
    let v1 = world.source.create_milestone("acme", "widgets", "v1.0");
    let number = world
        .source
        .open_issue("acme", "widgets", "ada", "Widgets break", None);
    world.source.edit_issue("acme", "widgets", number, |issue| {
        issue.milestone = Some(v1);
    });
    world
        .destination
        .drop_issue_milestones("replicas", "widgets", true);
    world.run_once().await;
    next(&world).await;
    let scope = format!("beta:repository:{}", replica_key(&world));
    assert_eq!(
        capabilities(&world),
        [row(
            &scope,
            "issue.milestone",
            "downgraded",
            "outcome",
            "dropped"
        )]
    );
    // A downgrade of another scope: an instance's, which a repository's retry doesn't hold.
    Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .execute(
            "INSERT INTO capabilities (scope, capability, value, source, since, reason)
             VALUES ('beta', 'comment.reactions', 'downgraded', 'outcome',
                     '2026-01-01T00:00:00Z', 'dropped')",
            [],
        )
        .unwrap();

    world
        .destination
        .drop_issue_milestones("replicas", "widgets", false);
    let lifted = world.retry(Some("acme/widgets"), None).await.unwrap();
    assert_eq!(lifted.len(), 1, "{lifted:?}");
    assert_eq!(lifted[0].scope, scope);
    assert_eq!(
        capabilities(&world),
        [row(
            "beta",
            "comment.reactions",
            "downgraded",
            "outcome",
            "dropped"
        )]
    );
    let report = next(&world).await;
    assert_eq!(report.issues_updated, 1, "{report:?}");
    let copy = &world.destination.issues("replicas", "widgets")[0];
    assert!(copy.milestone.is_some());
    assert!(!copy.body.clone().unwrap().contains("Milestone:"));

    // A bare retry holds every scope.
    let lifted = world.retry(None, None).await.unwrap();
    assert_eq!(lifted.len(), 1, "{lifted:?}");
    assert!(capabilities(&world).is_empty());
}
