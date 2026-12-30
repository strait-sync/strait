// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What the forge lets the token's account do, and what its probes report of it: the role
//! in an organization, the version, each replica's permissions, a milestone a repository
//! drops, a number and a date it takes from an owner alone, a command it runs, and a token
//! scope the token lacks (PROTO-30, PROTO-31).

use std::sync::Arc;

use strait_fake_forge::{Answer, FakeForge, Forge};
use strait_sdk::model::{IssueState, MilestoneState, ObjectFormat, Visibility};
use strait_sdk::protocol::{
    Action, CapabilityLevel, CapabilityReason, CapabilityScopeKind, Compose, ComposeText,
    LowerCapability, Namespace, NamespaceKind, Outcome, ProbeContainer, ReplicaComment,
    ReplicaIssue, ReplicaKey, ReplicaObject, ReplicaRepository, ReplicaSettings, RepositoryPath,
    Syntax, TextKind, WriteItem,
};
use strait_sdk::testing::{start, start_here};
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

    fn connector(&self) -> Arc<dyn Connector> {
        start(
            FakeForge::new,
            ConnectorContext {
                instance: "fake".into(),
                url: self.forge.url().clone(),
                credential: "test".into(),
                credential_kind: "token".into(),
                engine: Default::default(),
                transport: self.forge.transport(BOT_TOKEN),
            },
        )
    }

    /// The connector of a forge that takes numbers and dates from an owner.
    fn numbering(&self) -> Arc<dyn Connector> {
        start_here(
            FakeForge::numbering,
            ConnectorContext {
                instance: "fake".into(),
                url: self.forge.url().clone(),
                credential: "test".into(),
                credential_kind: "token".into(),
                engine: Default::default(),
                transport: self.forge.transport(BOT_TOKEN),
            },
        )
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

fn container(world: &World) -> ProbeContainer {
    ProbeContainer {
        namespace: replicas(),
        replica: world.replica(),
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
    let probed = connector.probe_container(container(&world)).await.unwrap();
    assert_eq!((probed.push, probed.admin), (Some(true), Some(true)));
    assert!(probed.lower.is_empty());

    world
        .forge
        .set_permissions("replicas", "widgets", true, false);
    let probed = connector.probe_container(container(&world)).await.unwrap();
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
            forking_off: None,
            protected_branch: None,
            issue_tracker: None,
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
    let probed = connector.probe_container(container(&world)).await.unwrap();
    assert_eq!(probed.push, Some(false));

    let gone = ProbeContainer {
        namespace: replicas(),
        replica: ReplicaKey {
            key: "999".into(),
            path: RepositoryPath {
                owner: "replicas".into(),
                name: "gone".into(),
            },
        },
    };
    assert_eq!(
        connector.probe_container(gone).await,
        Err(Outcome::NotFound)
    );
}

/// ENG-32: the probe reads the replica its key names: one renamed away is found by its id,
/// with what the test set on it, and the repository that took its old path isn't probed in
/// its place.
#[tokio::test]
async fn the_container_probe_follows_a_moved_replica_and_what_was_set_on_it() {
    let world = World::new();
    let replica = world.replica();
    world
        .forge
        .set_permissions("replicas", "widgets", true, false);
    world.forge.rename("replicas", "widgets", "gadgets");
    world.forge.repository("replicas", "widgets");
    world
        .forge
        .set_permissions("replicas", "widgets", false, false);
    let probed = world
        .connector()
        .probe_container(ProbeContainer {
            namespace: replicas(),
            replica,
        })
        .await
        .unwrap();
    assert_eq!((probed.push, probed.admin), (Some(true), Some(false)));
}

/// The container probe reports whether the replica's tracker is on, as its settings left it.
#[tokio::test]
async fn the_container_probe_reports_the_trackers_state() {
    let world = World::new();
    let connector = world.connector();
    let probed = connector.probe_container(container(&world)).await.unwrap();
    assert_eq!(probed.issues, Some(true));
    let settings = WriteItem {
        action: Action::Update,
        replica: Some(world.replica()),
        copy: None,
        parent: None,
        object: ReplicaObject::ReplicaSettings(ReplicaSettings {
            features_off: true,
            signpost: None,
            forking_off: None,
            protected_branch: None,
            issue_tracker: None,
            lfs_off: None,
        }),
        mask: Vec::new(),
    };
    connector.write(vec![settings]).await.remove(0).unwrap();
    let probed = connector.probe_container(container(&world)).await.unwrap();
    assert_eq!(probed.issues, Some(false));
}

/// An organization takes a repository from an Owner, or from an account it lets create one,
/// and refuses anyone else, as Forgejo's `can_create_repository`.
#[tokio::test]
async fn an_organization_refuses_a_create_to_an_account_it_doesnt_let_create() {
    let world = World::new();
    let create = |name: &str| WriteItem {
        action: Action::Create,
        replica: None,
        copy: None,
        parent: None,
        object: ReplicaObject::Repository(ReplicaRepository {
            path: None,
            namespace: Some(replicas()),
            name: name.into(),
            visibility: Visibility::Private,
            archived: None,
            object_format: Some(ObjectFormat::Sha1),
            default_branch: Some("main".into()),
            features_off: None,
            description: None,
            topics: Vec::new(),
        }),
        mask: Vec::new(),
    };
    world.forge.set_owner("replicas", "strait-bot", false);
    world.forge.set_can_create("replicas", "strait-bot", false);
    let results = world.connector().write(vec![create("gadgets")]).await;
    assert!(
        matches!(results[0], Err(Outcome::Refused { .. })),
        "{results:?}"
    );
    assert!(world.forge.get("replicas", "gadgets").is_none());

    world.forge.set_owner("replicas", "strait-bot", true);
    let results = world.connector().write(vec![create("gadgets")]).await;
    assert!(results[0].is_ok(), "{results:?}");
}

/// A Git push to a repository the account has no push to is refused, and a fetch isn't.
#[tokio::test(flavor = "multi_thread")]
async fn a_git_push_without_push_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let forge = Forge::serve(dir.path().join("forge"), || jiff::Timestamp::UNIX_EPOCH).await;
    forge.organization("replicas");
    forge.user("strait-bot", BOT_TOKEN);
    forge.repository("replicas", "widgets");
    let mut remote = forge.url().join("git/replicas/widgets.git").unwrap();
    remote.set_username("x").unwrap();
    remote.set_password(Some(BOT_TOKEN)).unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let setup = sh(
        &work,
        "git init -q -b main . && echo one > f && git add f && git commit -qm one",
    );
    assert!(setup.status.success(), "{setup:?}");

    forge.set_permissions("replicas", "widgets", false, true);
    let refused = sh(&work, &format!("git push -q {remote} main"));
    assert!(!refused.status.success(), "{refused:?}");
    let fetched = sh(&work, &format!("git ls-remote {remote}"));
    assert!(fetched.status.success(), "{fetched:?}");

    forge.set_permissions("replicas", "widgets", true, true);
    let landed = sh(&work, &format!("git push -q {remote} main"));
    assert!(landed.status.success(), "{landed:?}");
}

fn sh(dir: &std::path::Path, script: &str) -> std::process::Output {
    std::process::Command::new("sh")
        .arg("-ec")
        .arg(script)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .output()
        .unwrap()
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
            number: None,
            created_at: None,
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

/// As GitLab: a closed milestone put on an issue is ignored, which the forge says of itself, and
/// an issue in one before it closed stays in it.
#[tokio::test]
async fn a_closed_milestone_takes_no_issue_where_the_forge_says_so() {
    let world = World::new();
    world.forge.set_closed_milestones_ignored(true);
    let connector = world.numbering();
    let probe = connector.probe(&replicas()).await.unwrap();
    let declared = LowerCapability {
        capability: "issue.closed_milestone".into(),
        level: CapabilityLevel::NotHeld,
        reason: CapabilityReason::Forge,
    };
    assert!(probe.lower.contains(&declared), "{:?}", probe.lower);
    let named = |one: &strait_sdk::protocol::CapabilityDeclaration| {
        (one.name == declared.capability).then_some(one.scope)
    };
    let scopes: Vec<_> = strait_fake_forge::numbering_manifest()
        .capabilities
        .iter()
        .filter_map(named)
        .collect();
    assert_eq!(scopes, [CapabilityScopeKind::Instance]);

    let id = world.forge.create_milestone("replicas", "widgets", "v1");
    let held = |number| {
        let issues = world.forge.issues("replicas", "widgets");
        let mut issues = issues.into_iter();
        issues
            .find(|issue| issue.number == number)
            .unwrap()
            .milestone
    };
    let put = async || {
        let mut item = issue(Some(id.to_string()));
        item.replica = Some(world.replica());
        let written = connector.write(vec![item]).await.remove(0).unwrap();
        written.copy.unwrap().number.unwrap()
    };
    let before = put().await;
    world
        .forge
        .edit_milestone("replicas", "widgets", id, |milestone| {
            milestone.state = MilestoneState::Closed;
        });
    let after = put().await;
    assert_eq!((held(before), held(after)), (Some(id), None));
}

/// An edit setting a milestone on a repository that drops them leaves the issue without
/// one, the milestone it held before included, and reports it dropped.
#[tokio::test]
async fn an_edit_on_a_repository_dropping_milestones_clears_the_issues() {
    let world = World::new();
    let milestone = world
        .forge
        .create_milestone("replicas", "widgets", "v1")
        .to_string();
    let mut item = issue(Some(milestone.clone()));
    item.replica = Some(world.replica());
    let created = world.connector().write(vec![item]).await.remove(0).unwrap();
    assert!(
        world.forge.issues("replicas", "widgets")[0]
            .milestone
            .is_some()
    );

    world
        .forge
        .drop_issue_milestones("replicas", "widgets", true);
    let mut item = issue(Some(milestone));
    item.action = Action::Update;
    item.replica = Some(world.replica());
    item.copy = created.copy;
    let written = world.connector().write(vec![item]).await.remove(0).unwrap();
    assert_eq!(written.dropped, ["milestone"]);
    assert_eq!(world.forge.issues("replicas", "widgets")[0].milestone, None);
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

/// An issue to create at the number and date its source gives it.
fn numbered(world: &World, number: u64) -> WriteItem {
    let mut item = issue(None);
    item.replica = Some(world.replica());
    item.mask.extend(["number", "created_at"].map(String::from));
    if let ReplicaObject::Issue(issue) = &mut item.object {
        issue.number = Some(number);
        issue.created_at = Some(OPENED);
    }
    item
}

const OPENED: jiff::Timestamp = jiff::Timestamp::constant(1_700_000_000, 0);

/// GL-21, GL-22: an owner gives an issue its number and its date. A number another issue
/// holds makes it take the next free one, dropping nothing, and a gap is filled by an issue
/// that asks for it, never by one that doesn't.
#[tokio::test]
async fn an_owner_gives_an_issue_its_number_and_date() {
    let world = World::new();
    world.forge.set_owner("replicas", "strait-bot", true);
    let connector = world.numbering();
    assert!(connector.probe(&replicas()).await.unwrap().lower.is_empty());
    let mut taken = Vec::new();
    for asked in [3, 3, 1] {
        let item = numbered(&world, asked);
        let written = connector.write(vec![item]).await.remove(0).unwrap();
        assert!(written.dropped.is_empty(), "{:?}", written.dropped);
        assert!(written.degraded.is_empty(), "{:?}", written.degraded);
        taken.push(written.copy.unwrap().number.unwrap());
    }
    assert_eq!(taken, [3, 4, 1]);
    let native = world
        .forge
        .open_issue("replicas", "widgets", "strait-bot", "Native", None);
    assert_eq!(native, 5);
    let issues = world.forge.issues("replicas", "widgets");
    let dated: Vec<bool> = issues
        .iter()
        .map(|issue| issue.created_at == OPENED)
        .collect();
    assert_eq!(dated, [true, true, true, false]);
}

/// GL-8, GL-40: anyone else's number and date are dropped without a word, which the probe says
/// beforehand and the re-read reports.
#[tokio::test]
async fn a_number_and_a_date_from_another_account_are_dropped() {
    let world = World::new();
    let connector = world.numbering();
    let lower = connector.probe(&replicas()).await.unwrap().lower;
    for capability in ["issue.number", "issue.created_at", "comment.created_at"] {
        assert!(lower.contains(&not_held(capability)), "{capability}");
        let declared = strait_fake_forge::numbering_manifest().capabilities;
        assert!(declared.iter().any(|declared| declared.name == capability));
    }
    let item = numbered(&world, 3);
    let written = connector.write(vec![item]).await.remove(0).unwrap();
    assert_eq!(written.dropped, ["number", "created_at"]);
    assert_eq!(written.copy.unwrap().number, Some(1));
}

/// NEU-21: a line the forge ran as a command is reported, and nothing it changed as a loss.
#[tokio::test]
async fn a_command_the_forge_ran_is_a_failed_escape() {
    let world = World::new();
    world.forge.set_commands(true);
    let mut item = issue(None);
    item.replica = Some(world.replica());
    if let ReplicaObject::Issue(issue) = &mut item.object {
        issue.body = "Steps\n/close\nDone".into();
        issue.locked = true;
    }
    let written = world.connector().write(vec![item]).await.remove(0).unwrap();
    assert_eq!(written.failed_escapes, ["body"]);
    assert!(written.degraded.is_empty(), "{:?}", written.degraded);
    let stored = &world.forge.issues("replicas", "widgets")[0];
    assert_eq!(stored.body.as_deref(), Some("Steps\nDone"));
    // Nothing more is written after it.
    assert!(!stored.locked);

    // Composed knowing that, no line of the text is one.
    let text = |kind, text: &str| ComposeText {
        kind,
        text: text.into(),
        spans: Vec::new(),
        blocks: Vec::new(),
    };
    let texts = vec![
        text(TextKind::Title, "/T"),
        text(TextKind::Body, "Steps\n/close\nDone"),
    ];
    let composed = async |command_ran| {
        let arguments = Compose {
            texts: texts.clone(),
            external_tracker: None,
            command_ran,
            techniques: Vec::new(),
        };
        let composed = world.connector().compose(arguments).await.unwrap();
        composed
            .into_iter()
            .map(|composed| composed.text)
            .collect::<Vec<_>>()
    };
    assert_eq!(composed(None).await, ["/T", "Steps\n/close\nDone"]);
    assert_eq!(composed(Some(true)).await, ["/T", "Steps\n`/close`\nDone"]);

    // Each fallback is told, in the text's order.
    let composed = world
        .connector()
        .compose(Compose {
            texts: vec![text(TextKind::Body, "ABC-1\n/close ABC-2\nSee ABC-3")],
            external_tracker: Some(true),
            command_ran: Some(true),
            techniques: Vec::new(),
        })
        .await;
    let [composed] = composed.unwrap().try_into().unwrap();
    assert_eq!(composed.text, "`ABC-1`\n`/close ABC-2`\nSee `ABC-3`");
    let syntaxes: Vec<_> = composed.degraded.iter().map(|told| told.syntax).collect();
    assert_eq!(
        syntaxes,
        [
            Syntax::ExternalReference,
            Syntax::QuickAction,
            Syntax::ExternalReference
        ]
    );
}

/// NEU-21, GL-40: what the answer to a write says of a command, a number or a date is
/// reported even when a later request fails, since no other write would find it.
#[tokio::test]
async fn a_write_cut_short_still_reports_what_its_first_answer_said() {
    let world = World::new();
    world.forge.set_commands(true);
    let connector = world.numbering();
    let cut_short = || {
        let answers = [Answer::Serve, Answer::Unavailable(503)];
        world.forge.answer_api(answers);
    };
    let mut item = numbered(&world, 3);
    if let ReplicaObject::Issue(issue) = &mut item.object {
        issue.body = "Steps\n/close".into();
    }
    cut_short();
    let written = connector.write(vec![item.clone()]).await.remove(0).unwrap();
    assert_eq!(written.unfinished, Some(Outcome::Unavailable));
    assert_eq!(written.failed_escapes, ["body"]);
    assert_eq!(written.dropped, ["number", "created_at"]);

    let copy = written.copy;
    item.action = Action::Update;
    item.copy = copy.clone();
    item.mask = vec!["body".into()];
    cut_short();
    let written = connector.write(vec![item]).await.remove(0).unwrap();
    assert_eq!(written.unfinished, Some(Outcome::Unavailable));
    assert_eq!(written.failed_escapes, ["body"]);
    assert_eq!(written.copy, copy);

    let mut item = WriteItem {
        action: Action::Create,
        replica: Some(world.replica()),
        copy: None,
        parent: copy,
        object: ReplicaObject::Comment(ReplicaComment {
            body: "Same\n/close".into(),
            created_at: Some(OPENED),
        }),
        mask: vec!["body".into(), "created_at".into()],
    };
    cut_short();
    let written = connector.write(vec![item.clone()]).await.remove(0).unwrap();
    assert_eq!(written.failed_escapes, ["body"]);
    assert_eq!(written.dropped, ["created_at"]);

    item.action = Action::Update;
    item.copy = written.copy;
    item.mask = vec!["body".into()];
    cut_short();
    let written = connector.write(vec![item]).await.remove(0).unwrap();
    assert_eq!(written.unfinished, Some(Outcome::Unavailable));
    assert_eq!(written.failed_escapes, ["body"]);
}
