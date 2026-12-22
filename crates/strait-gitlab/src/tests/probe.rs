// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The probe of a destination group, as far as repositories and refs need it.

use strait_sdk::protocol::{CapabilityLevel, CapabilityReason, ProbedNamespace};

use super::*;

fn user() -> Response<Bytes> {
    respond(
        200,
        json!({ "id": 7, "username": "strait", "name": "Strait" }),
    )
}

fn members(levels: &[(u64, u64)]) -> Response<Bytes> {
    let members: Vec<Value> = levels
        .iter()
        .map(|(id, level)| json!({ "id": id, "username": "someone", "access_level": level }))
        .collect();
    respond(200, json!(members))
}

fn acme() -> Namespace {
    Namespace {
        kind: NamespaceKind::Organization,
        login: "acme/replicas".into(),
    }
}

async fn probed(levels: &[(u64, u64)]) -> Probe {
    let replay = Replay::new([user(), group(), members(levels)]);
    let probe = gitlab(&replay).probe(&acme()).await.unwrap();
    assert_eq!(
        replay.sent(),
        [
            "GET /user",
            "GET /groups/acme%2Freplicas",
            "GET /groups/9/members/all?user_ids%5B%5D=7",
        ]
    );
    probe
}

/// What the probe found lower than full, but for the kinds not written yet.
fn lower(probe: &Probe) -> Vec<(&str, CapabilityLevel, CapabilityReason)> {
    probe
        .lower
        .iter()
        .filter(|lower| lower.reason != CapabilityReason::Unsupported)
        .map(|lower| (lower.capability.as_str(), lower.level, lower.reason))
        .collect()
}

#[tokio::test]
async fn an_owner_holds_everything_in_the_group() {
    // Two memberships of one account, inherited and direct: the highest counts.
    let probe = probed(&[(7, 30), (7, 50)]).await;
    assert_eq!(
        (probe.account.id, probe.account.login.as_str()),
        (7, "strait")
    );
    assert_eq!(
        probe.namespace,
        Some(ProbedNamespace {
            kind: NamespaceKind::Organization,
            login: "acme/replicas".into(),
            id: 9,
            node_id: None,
        })
    );
    assert_eq!(
        (probe.namespace_owner, probe.can_create),
        (Some(true), Some(true))
    );
    assert_eq!(probe.lfs, Some(true));
    assert!(lower(&probe).is_empty());
    assert_eq!(
        probe.visibilities,
        [
            Visibility::Private,
            Visibility::Internal,
            Visibility::Public
        ]
    );
}

/// GL-16, GL-20: without Owner, no visibility change, no archiving, no deletion.
#[tokio::test]
async fn a_maintainer_creates_and_holds_none_of_what_takes_owner() {
    let probe = probed(&[(7, 40)]).await;
    assert_eq!(
        (probe.namespace_owner, probe.can_create),
        (Some(false), Some(true))
    );
    let role = CapabilityReason::Role;
    assert_eq!(
        lower(&probe),
        [
            ("repository.visibility", CapabilityLevel::NotHeld, role),
            ("repository.archived", CapabilityLevel::NotHeld, role),
            ("repository.delete", CapabilityLevel::Degraded, role),
        ]
    );
    // A Developer, or a member of nothing, creates none: the engine refuses it.
    for levels in [&[(7, 30)][..], &[(8, 50)][..], &[][..]] {
        let probe = probed(levels).await;
        assert_eq!(probe.can_create, Some(false), "{levels:?}");
    }
}

/// The kinds the connector doesn't write are declared and not held, so that the engine
/// writes no copy of them and waits for none.
#[tokio::test]
async fn the_kinds_not_written_yet_are_not_held() {
    let probe = probed(&[(7, 50)]).await;
    let unwritten: Vec<&str> = probe
        .lower
        .iter()
        .filter(|lower| {
            lower.level == CapabilityLevel::NotHeld && lower.reason == CapabilityReason::Unsupported
        })
        .map(|lower| lower.capability.as_str())
        .collect();
    assert_eq!(unwritten, ["issue", "comment", "label", "milestone"]);
    let declared: Vec<String> = manifest()
        .capabilities
        .into_iter()
        .map(|declared| declared.name)
        .collect();
    for lower in &probe.lower {
        assert!(declared.contains(&lower.capability), "{}", lower.capability);
    }
}

#[tokio::test]
async fn no_group_at_the_path_is_no_namespace() {
    let replay = Replay::new([user(), not_found()]);
    let probe = gitlab(&replay).probe(&acme()).await.unwrap();
    assert_eq!(probe.namespace, None);
    assert_eq!((probe.namespace_owner, probe.can_create), (None, None));

    // GitLab takes a path of digits for an id, and answers another group.
    let replay = Replay::new([user(), group()]);
    let digits = Namespace {
        login: "9".into(),
        ..acme()
    };
    let probe = gitlab(&replay).probe(&digits).await.unwrap();
    assert_eq!(probe.namespace, None);

    let replay = Replay::new([]);
    let personal = Namespace {
        kind: NamespaceKind::User,
        login: "someone".into(),
    };
    assert!(matches!(
        gitlab(&replay).probe(&personal).await,
        Err(Outcome::Refused { .. })
    ));
}

/// The token's own refusals reach the engine as what they are.
#[tokio::test]
async fn a_token_gitlab_refuses_is_no_access() {
    let replay = Replay::new([respond(401, json!({ "message": "401 Unauthorized" }))]);
    assert_eq!(gitlab(&replay).probe(&acme()).await, Err(Outcome::NoAccess));
}

#[tokio::test]
async fn the_container_probe_reads_whether_issues_are_on() {
    let probe = |project| async {
        let replay = Replay::new([project]);
        gitlab(&replay)
            .probe_container(ProbeContainer {
                namespace: acme(),
                replica: widgets(),
            })
            .await
    };
    assert_eq!(probe(project(json!({}))).await.unwrap().issues, Some(true));
    let off = project(json!({ "issues_access_level": "disabled" }));
    assert_eq!(probe(off).await.unwrap().issues, Some(false));
    assert_eq!(probe(not_found()).await, Err(Outcome::NotFound));
}
