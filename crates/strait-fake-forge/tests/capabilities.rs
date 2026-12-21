// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What the forge lets the token's account do, and what its probes report of it: the role
//! in an organization, the version, each replica's permissions, a milestone a repository
//! drops, and a token scope the token lacks (PROTO-30, PROTO-31).

use strait_fake_forge::{FakeForge, Forge};
use strait_sdk::model::IssueState;
use strait_sdk::protocol::{
    Action, CapabilityLevel, CapabilityReason, CapabilityScopeKind, LowerCapability, Namespace,
    NamespaceKind, Outcome, ProbeContainer, ReplicaIssue, ReplicaKey, ReplicaObject,
    ReplicaSettings, RepositoryPath, WriteItem,
};
use strait_sdk::{Connector, ConnectorContext};

const BOT_TOKEN: &str = "fake-SENTINEL-bot-token";

struct World {
    _dir: tempfile::TempDir,
    forge: Forge,
}

impl World {
    /// A forge with the organization `replicas`, Strait's account `strait-bot` and the
    /// repository `replicas/widgets`.
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let forge = Forge::new(dir.path(), || jiff::Timestamp::UNIX_EPOCH);
        forge.organization("replicas");
        forge.user("strait-bot", BOT_TOKEN);
        forge.repository("replicas", "widgets");
        World { _dir: dir, forge }
    }

    fn connector(&self) -> FakeForge {
        FakeForge::new(ConnectorContext {
            instance: "fake".into(),
            url: self.forge.url().clone(),
            transport: self.forge.transport(BOT_TOKEN),
        })
    }

    fn replica(&self) -> ReplicaKey {
        ReplicaKey {
            key: self
                .forge
                .get("replicas", "widgets")
                .unwrap()
                .id
                .to_string(),
            path: path(),
        }
    }
}

fn replicas() -> Namespace {
    Namespace {
        kind: NamespaceKind::Organization,
        login: "replicas".into(),
    }
}

fn path() -> RepositoryPath {
    RepositoryPath {
        owner: "replicas".into(),
        name: "widgets".into(),
    }
}

fn container() -> ProbeContainer {
    ProbeContainer {
        namespace: replicas(),
        repository: path(),
    }
}

fn not_held(capability: &str) -> LowerCapability {
    LowerCapability {
        capability: capability.into(),
        level: CapabilityLevel::NotHeld,
        reason: CapabilityReason::Role,
    }
}

#[tokio::test]
async fn the_probe_reports_the_role_the_version_and_deletion_without_an_owner() {
    let world = World::new();
    world.forge.set_owner("replicas", "strait-bot", true);
    world.forge.set_version(Some("1.2.0"));
    let probe = world.connector().probe(&replicas()).await.unwrap();
    assert_eq!(
        (probe.namespace_owner, probe.can_create),
        (Some(true), Some(true))
    );
    assert_eq!(probe.version.as_deref(), Some("1.2.0"));
    assert!(probe.lower.is_empty());

    world.forge.set_owner("replicas", "strait-bot", false);
    let probe = world.connector().probe(&replicas()).await.unwrap();
    assert_eq!(
        (probe.namespace_owner, probe.can_create),
        (Some(false), Some(true))
    );
    assert_eq!(
        probe.lower,
        [LowerCapability {
            capability: "repository.delete".into(),
            level: CapabilityLevel::Degraded,
            reason: CapabilityReason::Role,
        }]
    );

    world.forge.set_can_create("replicas", "strait-bot", false);
    let probe = world.connector().probe(&replicas()).await.unwrap();
    assert_eq!(probe.can_create, Some(false));
}

#[tokio::test]
async fn the_container_probe_reads_the_replicas_permissions_and_the_forge_enforces_them() {
    let world = World::new();
    let connector = world.connector();
    let probed = connector.probe_container(container()).await.unwrap();
    assert_eq!((probed.push, probed.admin), (Some(true), Some(true)));
    assert!(probed.lower.is_empty());

    world
        .forge
        .set_permissions("replicas", "widgets", true, false);
    let probed = connector.probe_container(container()).await.unwrap();
    assert_eq!(
        probed.lower,
        [
            not_held("replica_settings"),
            not_held("repository.archived")
        ]
    );
    // Without admin, the replica's settings are refused.
    let settings = WriteItem {
        action: Action::Update,
        replica: Some(world.replica()),
        copy: None,
        parent: None,
        object: ReplicaObject::ReplicaSettings(ReplicaSettings {
            features_off: true,
            signpost: None,
            lfs_off: None,
        }),
        mask: Vec::new(),
    };
    let results = connector.write(vec![settings]).await;
    assert!(
        matches!(results[0], Err(Outcome::Refused { .. })),
        "{results:?}"
    );

    world
        .forge
        .set_permissions("replicas", "widgets", false, false);
    let probed = connector.probe_container(container()).await.unwrap();
    assert_eq!(probed.push, Some(false));

    let gone = ProbeContainer {
        repository: RepositoryPath {
            owner: "replicas".into(),
            name: "gone".into(),
        },
        ..container()
    };
    assert_eq!(
        connector.probe_container(gone).await,
        Err(Outcome::NotFound)
    );
}

fn issue(milestone: Option<String>) -> WriteItem {
    WriteItem {
        action: Action::Create,
        replica: None,
        copy: None,
        parent: None,
        object: ReplicaObject::Issue(ReplicaIssue {
            labels: Vec::new(),
            milestone,
            title: "Widgets break".into(),
            body: String::new(),
            state: IssueState::Open,
            locked: false,
            lock_reason: None,
        }),
        mask: ["title", "body", "state", "milestone"]
            .map(String::from)
            .to_vec(),
    }
}

/// PROTO-A10 (part): a milestone the repository didn't keep is reported dropped, the
/// capability the manifest scopes per repository, never a loss of the issue's own.
#[tokio::test]
async fn a_milestone_the_repository_drops_is_reported_dropped() {
    let world = World::new();
    let milestone = world
        .forge
        .create_milestone("replicas", "widgets", "v1")
        .to_string();
    world
        .forge
        .drop_issue_milestones("replicas", "widgets", true);
    let mut item = issue(Some(milestone));
    item.replica = Some(world.replica());
    let written = world.connector().write(vec![item]).await.remove(0).unwrap();
    assert_eq!(written.dropped, ["milestone"]);
    assert!(written.degraded.is_empty(), "{:?}", written.degraded);
    assert_eq!(world.forge.issues("replicas", "widgets")[0].milestone, None);
    let scope = strait_fake_forge::manifest()
        .capabilities
        .into_iter()
        .find(|declared| declared.name == "issue.milestone")
        .map(|declared| declared.scope);
    assert_eq!(scope, Some(CapabilityScopeKind::Repository));
}

/// A write the token lacks a scope for is refused, naming the scope from the forge's
/// closed list.
#[tokio::test]
async fn a_missing_scope_is_named_in_the_refusal() {
    let world = World::new();
    world.forge.set_missing_scope(Some("write:issue"));
    let mut item = issue(None);
    item.replica = Some(world.replica());
    let results = world.connector().write(vec![item]).await;
    assert_eq!(
        results[0],
        Err(Outcome::Refused {
            lacking: "a permission".into(),
            token_scopes: vec!["write:issue".into()],
        })
    );
    // A scope off the list is never named.
    world.forge.set_missing_scope(Some("SENTINEL"));
    let mut item = issue(None);
    item.replica = Some(world.replica());
    let results = world.connector().write(vec![item]).await;
    assert_eq!(results[0], Err(Outcome::refused("a permission")));
}
