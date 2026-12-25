// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The probe's role, version and capabilities, and the container probe (FJ-6, FJ-11,
//! FJ-13, FJ-A2).

use strait_sdk::protocol::{
    AccountRole, CapabilityLevel, CapabilityReason, CapabilityScopeKind, LowerCapability,
    ProbeContainer,
};

use strait_sdk::model::ObjectKind;

use super::*;

fn organization_json() -> Response<Bytes> {
    respond(
        StatusCode::OK,
        serde_json::json!({ "id": 3, "name": "replicas", "username": "replicas" }),
    )
}

fn role_json(is_owner: bool, can_create_repository: bool) -> Response<Bytes> {
    respond(
        StatusCode::OK,
        serde_json::json!({
            "is_owner": is_owner,
            "is_admin": is_owner,
            "can_write": true,
            "can_read": true,
            "can_create_repository": can_create_repository,
        }),
    )
}

/// The probe of the organization `replicas` by `strait`, whose role there is `role`.
async fn organization_probe(role: Response<Bytes>) -> Probe {
    let replay = probed([
        respond(StatusCode::OK, user_json(7, "strait")),
        organization_json(),
        role,
    ]);
    forgejo(&replay)
        .probe(&namespace(NamespaceKind::Organization, "replicas"))
        .await
        .unwrap()
}

fn lower(capability: &str, level: CapabilityLevel, reason: CapabilityReason) -> LowerCapability {
    LowerCapability {
        capability: capability.into(),
        level,
        reason,
    }
}

/// FJ-A2 (part): an Owner holds everything; `can_create_repository` alone is accepted with
/// deletion degraded; neither is reported for the engine to refuse.
#[tokio::test]
async fn the_probe_reports_the_role_and_what_it_makes_lower() {
    let owner = organization_probe(role_json(true, false)).await;
    assert_eq!(
        (owner.namespace_owner, owner.can_create),
        (Some(true), Some(true))
    );
    assert!(owner.lower.is_empty(), "{:?}", owner.lower);

    let creator = organization_probe(role_json(false, true)).await;
    assert_eq!(
        (creator.namespace_owner, creator.can_create),
        (Some(false), Some(true))
    );
    assert_eq!(
        creator.lower,
        [lower(
            "repository.delete",
            CapabilityLevel::Degraded,
            CapabilityReason::Role
        )]
    );

    let member = organization_probe(role_json(false, false)).await;
    assert_eq!(
        (member.namespace_owner, member.can_create),
        (Some(false), Some(false))
    );
    let stranger = organization_probe(respond(StatusCode::FORBIDDEN, serde_json::json!({}))).await;
    assert_eq!(
        (stranger.namespace_owner, stranger.can_create),
        (Some(false), Some(false))
    );
}

/// FJ-A2 (part), FJ-A11: a personal namespace's owner is reported with nothing degraded.
#[tokio::test]
async fn a_personal_namespaces_owner_has_nothing_degraded() {
    let replay = probed([respond(StatusCode::OK, user_json(5, "ada"))]);
    let probe = forgejo(&replay)
        .probe(&namespace(NamespaceKind::User, "ada"))
        .await
        .unwrap();
    assert_eq!(
        (probe.namespace_owner, probe.can_create),
        (Some(true), Some(true))
    );
    assert!(probe.lower.is_empty(), "{:?}", probe.lower);
    // Only what no account can set, whatever its role: a milestone's closing time, a
    // release's date, and what Forgejo keeps nothing of on an asset.
    let kinds: Vec<_> = probe.degraded.iter().map(|of| of.kind).collect();
    assert_eq!(
        kinds,
        [
            ObjectKind::Milestone,
            ObjectKind::Release,
            ObjectKind::Asset
        ]
    );
}

/// FJ-A2 (part): the version, the visibility order, no keys-only listing, and whether a
/// drift check is possible (FJ-11, ENG-34).
#[tokio::test]
async fn the_probe_reports_the_version_and_what_listing_allows() {
    let probe = organization_probe(role_json(true, true)).await;
    assert_eq!(probe.version.as_deref(), Some("17.0.3+gitea-1.22.0"));
    assert_eq!(
        probe.visibilities,
        [Visibility::Private, Visibility::Public]
    );
    assert_eq!(probe.keys_only, Some(false));
    assert_eq!(probe.drift_check, Some(true));
}

/// SCOPE-10: a version off the proven line runs on what the probe finds, its rendering
/// proofs lower than full for `unproven_version`; one the instance doesn't answer is
/// unknown, and the probe stands.
#[tokio::test]
async fn a_version_off_the_proven_line_is_reported_unproven() {
    let unproven = [lower(
        "neutralisation",
        CapabilityLevel::Degraded,
        CapabilityReason::UnprovenVersion,
    )];
    for (answer, version, lowered) in [
        (
            version_json("15.0.1+gitea-1.22.0"),
            Some("15.0.1+gitea-1.22.0"),
            true,
        ),
        (version_json("v17.1.0"), Some("v17.1.0"), true),
        (
            version_json("17.0.0-dev-123"),
            Some("17.0.0-dev-123"),
            false,
        ),
        (not_found(), None, false),
    ] {
        let mut answers = vec![respond(StatusCode::OK, user_json(5, "ada"))];
        answers.extend(instance_settings().into_iter().take(2));
        answers.push(answer);
        let replay = Replay::new(answers);
        let probe = forgejo(&replay)
            .probe(&namespace(NamespaceKind::User, "ada"))
            .await
            .unwrap();
        assert_eq!(probe.version.as_deref(), version);
        let expected: &[LowerCapability] = if lowered { &unproven } else { &[] };
        assert_eq!(probe.lower, expected, "{version:?}");
    }
}

fn replica_json(push: bool, admin: bool, dependencies: bool) -> serde_json::Value {
    let mut repository = repository_json(17, "replicas", "widgets");
    repository["permissions"] = serde_json::json!({ "admin": admin, "push": push, "pull": true });
    repository["has_issues"] = serde_json::json!(true);
    repository["internal_tracker"] = serde_json::json!({
        "enable_time_tracker": false,
        "allow_only_contributors_to_track_time": true,
        "enable_issue_dependencies": dependencies,
    });
    repository
}

fn container(namespace_kind: NamespaceKind) -> ProbeContainer {
    ProbeContainer {
        namespace: namespace(namespace_kind, "replicas"),
        replica: ReplicaKey {
            key: "17".into(),
            path: RepositoryPath {
                owner: "replicas".into(),
                name: "widgets".into(),
            },
        },
    }
}

/// FJ-A2 (part), FJ-13: the container probe reads `permissions` and `internal_tracker` from
/// `GET /repos/{owner}/{repo}`, a route on the list; a replica without `admin` has its
/// settings and archiving not held; one without `push` is reported for the engine to
/// refuse.
#[tokio::test]
async fn the_container_probe_reads_the_permissions_and_the_tracker() {
    let replay = Replay::new([respond(StatusCode::OK, replica_json(true, true, true))]);
    let probed = forgejo(&replay)
        .probe_container(container(NamespaceKind::Organization))
        .await
        .unwrap();
    assert_eq!(
        (
            probed.push,
            probed.admin,
            probed.issues,
            probed.issue_dependencies
        ),
        (Some(true), Some(true), Some(true), Some(true))
    );
    assert!(probed.lower.is_empty());
    let request = replay.request(0);
    assert_eq!(request.method(), "GET");
    assert_eq!(
        request.uri(),
        "https://forgejo.example/api/v1/repos/replicas/widgets"
    );
    assert!(route_of("GET", "/repos/replicas/widgets").is_some());

    let replay = Replay::new([respond(StatusCode::OK, replica_json(true, false, false))]);
    let probed = forgejo(&replay)
        .probe_container(container(NamespaceKind::Organization))
        .await
        .unwrap();
    assert_eq!(probed.issue_dependencies, Some(false));
    assert_eq!(
        probed.lower,
        [
            lower(
                "replica_settings",
                CapabilityLevel::NotHeld,
                CapabilityReason::Role
            ),
            lower(
                "repository.archived",
                CapabilityLevel::NotHeld,
                CapabilityReason::Role
            ),
        ]
    );

    let replay = Replay::new([respond(StatusCode::OK, replica_json(false, false, true))]);
    let probed = forgejo(&replay)
        .probe_container(container(NamespaceKind::Organization))
        .await
        .unwrap();
    assert_eq!(probed.push, Some(false));

    // SCOPE-3: the role on the replica, for a refusal to name.
    for (push, admin, held) in [
        (true, true, "Admin"),
        (true, false, "Write"),
        (false, false, "Read"),
    ] {
        let replay = Replay::new([respond(StatusCode::OK, replica_json(push, admin, true))]);
        let probed = forgejo(&replay)
            .probe_container(container(NamespaceKind::Organization))
            .await
            .unwrap();
        let role = AccountRole {
            held: Some(held.into()),
            needed: "Write".into(),
        };
        assert_eq!(probed.role, Some(role));
    }

    // Not at its path, nor by its id: gone.
    let replay = Replay::new([not_found(), not_found()]);
    let outcome = forgejo(&replay)
        .probe_container(container(NamespaceKind::Organization))
        .await
        .unwrap_err();
    assert_eq!(outcome, Outcome::NotFound);
}

/// ENG-32: a repository that took the replica's old path isn't the replica: the probe reads
/// the replica by its id, and reports its permissions, never the other's.
#[tokio::test]
async fn the_container_probe_reads_a_moved_replica_by_its_id() {
    let mut other = replica_json(false, false, true);
    other["id"] = serde_json::json!(99);
    let mut moved = replica_json(true, true, true);
    moved["name"] = serde_json::json!("gadgets");
    let replay = Replay::new([
        respond(StatusCode::OK, other),
        respond(StatusCode::OK, moved),
    ]);
    let probed = forgejo(&replay)
        .probe_container(container(NamespaceKind::Organization))
        .await
        .unwrap();
    assert_eq!((probed.push, probed.admin), (Some(true), Some(true)));
    assert!(probed.lower.is_empty());
    assert_eq!(
        replay.request(1).uri(),
        "https://forgejo.example/api/v1/repositories/17"
    );
    assert!(route_of("GET", "/repositories/17").is_some());
}

/// FJ-A2 (part): a `403` whose message names a missing token scope names it in the outcome,
/// from Forgejo's closed list and never the message (CLI-31).
#[tokio::test]
async fn a_403_naming_a_missing_scope_names_it() {
    let replay = Replay::new([respond(
        StatusCode::FORBIDDEN,
        serde_json::json!({
            "message": "token does not have at least one of required scope(s): [write:repository]",
            "url": "https://forgejo.example/api/swagger",
        }),
    )]);
    let results = forgejo(&replay)
        .write(vec![create("replicas", "widgets")])
        .await;
    let Err(outcome) = &results[0] else {
        panic!("{results:?}")
    };
    assert_eq!(
        outcome,
        &Outcome::Refused {
            lacking: "a permission".into(),
            token_scopes: vec!["write:repository".into()],
        }
    );
    let report = outcome.to_string();
    assert_eq!(report, "refused: the token scope write:repository lacking");
    assert!(!report.contains("does not have"));

    // An organization a token without `read:organization` probes.
    let replay = Replay::new([
        respond(StatusCode::OK, user_json(7, "strait")),
        respond(
            StatusCode::FORBIDDEN,
            serde_json::json!({
                "message": "token does not have at least one of required scope(s): [read:organization]"
            }),
        ),
    ]);
    let outcome = forgejo(&replay)
        .probe(&namespace(NamespaceKind::Organization, "replicas"))
        .await
        .unwrap_err();
    assert_eq!(
        outcome.to_string(),
        "refused: the token scope read:organization lacking"
    );
}

/// PROTO-30: the manifest states each capability's scope.
#[test]
fn the_manifest_states_each_capabilitys_scope() {
    let scopes: Vec<_> = manifest()
        .capabilities
        .into_iter()
        .map(|declared| (declared.name, declared.scope))
        .collect();
    assert_eq!(
        scopes,
        [
            (
                "repository.visibility".into(),
                CapabilityScopeKind::Instance
            ),
            ("neutralisation".into(), CapabilityScopeKind::Instance),
            (
                "repository.delete".into(),
                CapabilityScopeKind::Organization
            ),
            ("replica_settings".into(), CapabilityScopeKind::Repository),
            (
                "repository.archived".into(),
                CapabilityScopeKind::Repository
            ),
        ]
    );
}
