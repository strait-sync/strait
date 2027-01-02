// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The example connector against the fake forge, in process: every request goes through a
//! stand-in for the engine's transport, which presents the token, and no socket is opened.

use std::sync::{Arc, Mutex};

use jiff::Timestamp;
use strait_fake_forge::{Answer, FakeForge, Forge, KIND, manifest};
use strait_sdk::model::{LockReason, ObjectFormat, ObjectKind, Origin, Visibility};
use strait_sdk::protocol::{
    Action, Compose, ComposeText, Cursor, Known, Namespace, NamespaceKind, ObjectPath, Outcome,
    Parse, Presentation, Rendering, ReplicaKey, ReplicaObject, ReplicaRepository, ReplicaSettings,
    RepositoryPath, ResolvedSpan, Role, Side, SourceText, Target, TextKind, TextLimit, TextUnit,
    WriteItem,
};
use strait_sdk::testing::start;
use strait_sdk::transport::HttpService;
use strait_sdk::{Connector, ConnectorContext};

const ADA_TOKEN: &str = "fake-SENTINEL-ada-token";
const BOT_TOKEN: &str = "fake-SENTINEL-bot-token";

fn organization(login: &str) -> Namespace {
    Namespace {
        kind: NamespaceKind::Organization,
        login: login.into(),
    }
}

fn user(login: &str) -> Namespace {
    Namespace {
        kind: NamespaceKind::User,
        login: login.into(),
    }
}

struct World {
    _dir: tempfile::TempDir,
    forge: Forge,
    /// The forge's clock, which moves only when a test sets it.
    time: Arc<Mutex<Timestamp>>,
}

impl World {
    /// A forge with the organization `acme`, the users `ada` and `strait-bot`, and acme's
    /// `widgets`.
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let time = Arc::new(Mutex::new(Timestamp::UNIX_EPOCH));
        let clock = time.clone();
        let forge = Forge::new(dir.path(), move || *clock.lock().unwrap());
        forge.organization("acme");
        forge.user("ada", ADA_TOKEN);
        forge.user("strait-bot", BOT_TOKEN);
        forge.repository("acme", "widgets");
        World {
            _dir: dir,
            forge,
            time,
        }
    }

    fn set_time(&self, to: Timestamp) {
        *self.time.lock().unwrap() = to;
    }

    /// The connector for the instance `fake`, with `token`'s credential.
    fn connector(&self, token: &str) -> Arc<dyn Connector> {
        start(
            FakeForge::new,
            ConnectorContext {
                instance: "fake".into(),
                url: self.forge.url().clone(),
                credential: "test".into(),
                credential_kind: "token".into(),
                engine: Default::default(),
                transport: self.forge.transport(token),
            },
        )
    }
}

#[test]
fn the_manifest_declares_both_roles_and_a_bearer_token() {
    let manifest = manifest();
    assert_eq!(manifest.id, KIND);
    assert_eq!(manifest.roles, [Role::Source, Role::Destination]);
    let token = manifest.credential_kind("token").unwrap();
    assert_eq!(token.presentation, Presentation::Bearer);
    assert_eq!(manifest.buckets, ["api", "git"]);
}

#[tokio::test]
async fn the_probe_reports_the_account_and_the_namespace_of_either_kind() {
    let world = World::new();
    let connector = world.connector(ADA_TOKEN);
    let ada = world.forge.id("ada");

    let probe = connector.probe(&organization("acme")).await.unwrap();
    assert_eq!(
        (probe.account.id, probe.account.login.as_str()),
        (ada, "ada")
    );
    let acme = probe.namespace.unwrap();
    assert_eq!(acme.kind, NamespaceKind::Organization);
    assert_eq!(
        (acme.id, acme.login.as_str()),
        (world.forge.id("acme"), "acme")
    );

    let probe = connector.probe(&organization("strait-bot")).await.unwrap();
    let bot = probe.namespace.unwrap();
    assert_eq!(bot.kind, NamespaceKind::User, "reported, never refused");

    let probe = connector.probe(&organization("nobody")).await.unwrap();
    assert_eq!(probe.namespace, None);
    assert_eq!(probe.namespace_owner, None);
}

#[tokio::test]
async fn the_probe_reports_whether_the_account_owns_the_namespace() {
    let world = World::new();
    let connector = world.connector(ADA_TOKEN);
    // Its own personal namespace, and not another's.
    let probe = connector.probe(&organization("ada")).await.unwrap();
    assert_eq!(probe.namespace_owner, Some(true));
    let probe = connector.probe(&organization("strait-bot")).await.unwrap();
    assert_eq!(probe.namespace_owner, Some(false));

    // An organization, as an owner of it or not.
    let probe = connector.probe(&organization("acme")).await.unwrap();
    assert_eq!(probe.namespace_owner, Some(false));
    world.forge.set_owner("acme", "ada", true);
    let probe = connector.probe(&organization("acme")).await.unwrap();
    assert_eq!(probe.namespace_owner, Some(true));
}

#[tokio::test]
async fn the_probe_reports_the_forges_repository_size_limit() {
    let world = World::new();
    let connector = world.connector(BOT_TOKEN);
    let probe = connector.probe(&organization("acme")).await.unwrap();
    assert_eq!(probe.repository_size_limit, None);

    world.forge.set_repository_size_limit(Some(1 << 30));
    let probe = connector.probe(&organization("acme")).await.unwrap();
    assert_eq!(probe.repository_size_limit, Some(1 << 30));
}

#[tokio::test]
async fn a_token_the_forge_doesnt_take_has_no_access() {
    let world = World::new();
    let connector = world.connector("not-a-token");
    let outcome = connector.probe(&organization("acme")).await.unwrap_err();
    assert_eq!(outcome, Outcome::NoAccess);
}

#[tokio::test]
async fn detect_reads_the_repositories_a_namespace_owns_and_which_refs_moved() {
    let world = World::new();
    world.forge.repository("ada", "dotfiles");
    let created = Timestamp::from_second(1_700_000_000).unwrap();
    world.set_time(created);
    world.forge.repository("acme", "gadgets");
    let connector = world.connector(ADA_TOKEN);
    let acme = organization("acme");

    let first = connector
        .detect(&acme, None, &Known::default())
        .await
        .unwrap();
    assert_eq!(first.namespace_id, world.forge.id("acme"));
    let names: Vec<_> = first
        .repositories
        .iter()
        .map(|swept| swept.repository.name.as_str())
        .collect();
    assert_eq!(names, ["gadgets", "widgets"], "acme's own, never ada's");
    let gadgets = &first.repositories[0];
    assert_eq!(
        gadgets.repository.origin,
        Origin {
            instance: "fake".into(),
            key: world.forge.get("acme", "gadgets").unwrap().id.to_string(),
            kind: ObjectKind::Repository,
        }
    );
    assert_eq!(gadgets.repository.owner, "acme");
    assert_eq!(gadgets.repository.created_at, created);
    assert_eq!(gadgets.repository.object_format, ObjectFormat::Sha1);
    assert_eq!(gadgets.repository.visibility, Visibility::Public);
    assert_eq!(gadgets.repository.default_branch.as_deref(), Some("main"));
    assert!(first.repositories.iter().all(|swept| swept.refs_moved));

    // Nothing pushed since: no refs moved. A push moves the refs of that repository alone.
    let second = connector
        .detect(&acme, Some(&first.cursor), &Known::default())
        .await
        .unwrap();
    assert!(second.repositories.iter().all(|swept| !swept.refs_moved));
    world.forge.pushed("acme", "widgets");
    let third = connector
        .detect(&acme, Some(&second.cursor), &Known::default())
        .await
        .unwrap();
    let moved: Vec<_> = third
        .repositories
        .iter()
        .map(|swept| (swept.repository.name.as_str(), swept.refs_moved))
        .collect();
    assert_eq!(moved, [("gadgets", false), ("widgets", true)]);
}

#[tokio::test]
async fn a_source_repository_says_what_it_was_forked_from_whether_a_template_and_its_topics() {
    let world = World::new();
    world.forge.repository("acme", "upstream");
    let upstream = world.forge.get("acme", "upstream").unwrap().id;
    world.forge.update_repository("acme", "widgets", |widgets| {
        widgets.fork_of = Some(upstream);
        widgets.template = true;
        widgets.topics = vec!["rust".into(), "sync".into()];
    });
    let connector = world.connector(ADA_TOKEN);
    let detection = connector
        .detect(&organization("acme"), None, &Known::default())
        .await
        .unwrap();
    let widgets = detection
        .repositories
        .iter()
        .find(|swept| swept.repository.name == "widgets")
        .unwrap();
    assert_eq!(
        widgets.repository.fork_of,
        Some(Origin {
            instance: "fake".into(),
            key: upstream.to_string(),
            kind: ObjectKind::Repository,
        })
    );
    assert!(widgets.repository.template);
    assert_eq!(widgets.repository.topics, ["rust", "sync"]);
    let upstream = detection
        .repositories
        .iter()
        .find(|swept| swept.repository.name == "upstream")
        .unwrap();
    assert_eq!(upstream.repository.fork_of, None);
    assert!(!upstream.repository.template);
}

#[tokio::test]
async fn a_cursor_holds_no_name_and_one_it_cant_read_is_unusable() {
    let world = World::new();
    let connector = world.connector(ADA_TOKEN);
    let acme = organization("acme");
    let detection = connector
        .detect(&acme, None, &Known::default())
        .await
        .unwrap();
    assert!(!detection.cursor.0.contains("widgets") && !detection.cursor.0.contains("acme"));

    let garbage = Cursor("not a cursor".into());
    let outcome = connector
        .detect(&acme, Some(&garbage), &Known::default())
        .await
        .unwrap_err();
    assert_eq!(outcome, Outcome::CursorUnusable);
}

#[tokio::test]
async fn detect_over_a_namespace_that_doesnt_resolve_is_not_found() {
    let world = World::new();
    let connector = world.connector(ADA_TOKEN);
    for namespace in [organization("nobody"), user("acme")] {
        let outcome = connector
            .detect(&namespace, None, &Known::default())
            .await
            .unwrap_err();
        assert_eq!(outcome, Outcome::NotFound, "{namespace:?}");
    }
}

fn create(namespace: Namespace, name: &str, format: ObjectFormat) -> WriteItem {
    WriteItem {
        action: Action::Create,
        replica: None,
        copy: None,
        parent: None,
        object: ReplicaObject::Repository(ReplicaRepository {
            path: None,
            namespace: Some(namespace),
            name: name.into(),
            visibility: Visibility::Private,
            archived: None,
            object_format: Some(format),
            default_branch: Some("main".into()),
            features_off: None,
            description: None,
            topics: Vec::new(),
        }),
        mask: Vec::new(),
    }
}

#[tokio::test]
async fn a_created_replica_is_empty_private_and_in_the_sources_format() {
    let world = World::new();
    world.forge.organization("replicas");
    let connector = world.connector(BOT_TOKEN);

    let results = connector
        .write(vec![create(
            organization("replicas"),
            "widgets",
            ObjectFormat::Sha256,
        )])
        .await;
    let written = results.into_iter().next().unwrap().unwrap();
    assert_eq!(
        written.key,
        ReplicaKey {
            key: world
                .forge
                .get("replicas", "widgets")
                .unwrap()
                .id
                .to_string(),
            path: RepositoryPath {
                owner: "replicas".into(),
                name: "widgets".into(),
            },
        }
    );
    let replica = world.forge.get("replicas", "widgets").unwrap();
    assert_eq!(replica.visibility, Visibility::Private);
    assert_eq!(replica.object_format, ObjectFormat::Sha256);
    let path = world.forge.path("replicas", "widgets");
    let format = std::process::Command::new("git")
        .args(["rev-parse", "--show-object-format"])
        .env("GIT_DIR", &path)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&format.stdout).trim(), "sha256");
}

#[tokio::test]
async fn a_path_taken_and_a_personal_namespace_of_another_account_are_refused() {
    let world = World::new();
    let connector = world.connector(BOT_TOKEN);
    let results = connector
        .write(vec![
            create(organization("acme"), "widgets", ObjectFormat::Sha1),
            create(user("ada"), "widgets", ObjectFormat::Sha1),
            create(user("strait-bot"), "widgets", ObjectFormat::Sha1),
        ])
        .await;
    assert_eq!(results[0], Err(Outcome::PathTaken));
    assert!(
        matches!(results[1], Err(Outcome::Refused { .. })),
        "{:?}",
        results[1]
    );
    assert!(results[2].is_ok(), "{:?}", results[2]);
    assert!(world.forge.get("ada", "widgets").is_none());
}

fn replica_of(world: &World, owner: &str, name: &str) -> ReplicaKey {
    ReplicaKey {
        key: world.forge.get(owner, name).unwrap().id.to_string(),
        path: RepositoryPath {
            owner: owner.into(),
            name: name.into(),
        },
    }
}

/// An update of a replica's fields `mask` names, to `visibility` and `archived`.
fn update(
    replica: &ReplicaKey,
    visibility: Visibility,
    archived: Option<bool>,
    mask: &[&str],
) -> WriteItem {
    WriteItem {
        action: Action::Update,
        replica: Some(replica.clone()),
        copy: None,
        parent: None,
        object: ReplicaObject::Repository(ReplicaRepository {
            path: None,
            namespace: None,
            name: replica.path.name.clone(),
            visibility,
            archived,
            object_format: None,
            default_branch: None,
            features_off: None,
            description: None,
            topics: Vec::new(),
        }),
        mask: mask.iter().map(|field| field.to_string()).collect(),
    }
}

#[tokio::test]
async fn a_replicas_visibility_and_archived_flag_change_as_the_mask_names_them() {
    let world = World::new();
    let connector = world.connector(BOT_TOKEN);
    let widgets = replica_of(&world, "acme", "widgets");
    assert_eq!(
        world.forge.get("acme", "widgets").unwrap().visibility,
        Visibility::Public
    );

    let written = connector
        .write(vec![update(
            &widgets,
            Visibility::Private,
            None,
            &["visibility"],
        )])
        .await;
    let written = written.into_iter().next().unwrap().unwrap();
    assert_eq!(written.key, widgets);
    assert!(written.dropped.is_empty());
    assert_eq!(
        world.forge.get("acme", "widgets").unwrap().visibility,
        Visibility::Private
    );

    // A field the mask doesn't name is left alone.
    connector
        .write(vec![update(
            &widgets,
            Visibility::Public,
            Some(true),
            &["archived"],
        )])
        .await
        .remove(0)
        .unwrap();
    let stored = world.forge.get("acme", "widgets").unwrap();
    assert!(stored.archived);
    assert_eq!(stored.visibility, Visibility::Private);

    // An archived repository takes nothing but its unarchiving.
    let refused = connector
        .write(vec![update(
            &widgets,
            Visibility::Public,
            None,
            &["visibility"],
        )])
        .await;
    assert!(
        matches!(refused[0], Err(Outcome::Validation { .. })),
        "{refused:?}"
    );
    let results = connector
        .write(vec![
            update(&widgets, Visibility::Public, Some(false), &["archived"]),
            update(&widgets, Visibility::Public, None, &["visibility"]),
        ])
        .await;
    assert!(results.iter().all(Result::is_ok), "{results:?}");
    let stored = world.forge.get("acme", "widgets").unwrap();
    assert!(!stored.archived);
    assert_eq!(stored.visibility, Visibility::Public);
}

#[tokio::test]
async fn a_forge_forcing_private_repositories_keeps_a_replica_private_and_says_so() {
    let world = World::new();
    world.forge.organization("replicas");
    world.forge.force_private(true);
    let connector = world.connector(BOT_TOKEN);
    let mut public = create(organization("replicas"), "widgets", ObjectFormat::Sha1);
    if let ReplicaObject::Repository(repository) = &mut public.object {
        repository.visibility = Visibility::Public;
    }
    let written = connector.write(vec![public]).await.remove(0).unwrap();
    assert_eq!(written.dropped, ["visibility"]);
    assert_eq!(
        world.forge.get("replicas", "widgets").unwrap().visibility,
        Visibility::Private
    );

    let widgets = replica_of(&world, "replicas", "widgets");
    let widened = connector
        .write(vec![update(
            &widgets,
            Visibility::Public,
            None,
            &["visibility"],
        )])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(widened.dropped, ["visibility"]);
    assert_eq!(
        world.forge.get("replicas", "widgets").unwrap().visibility,
        Visibility::Private
    );
    // A private one was kept as asked.
    let narrowed = connector
        .write(vec![update(
            &widgets,
            Visibility::Private,
            None,
            &["visibility"],
        )])
        .await
        .remove(0)
        .unwrap();
    assert!(narrowed.dropped.is_empty());
}

#[tokio::test]
async fn a_forge_refusing_visibility_changes_refuses_a_narrowing() {
    let world = World::new();
    world.forge.refuse_visibility_changes(true);
    let connector = world.connector(BOT_TOKEN);
    let widgets = replica_of(&world, "acme", "widgets");
    let refused = connector
        .write(vec![update(
            &widgets,
            Visibility::Private,
            None,
            &["visibility"],
        )])
        .await;
    assert!(
        matches!(refused[0], Err(Outcome::Refused { .. })),
        "{refused:?}"
    );
    assert_eq!(
        world.forge.get("acme", "widgets").unwrap().visibility,
        Visibility::Public
    );
}

/// The source's page, which replica settings signpost.
const SOURCE_PAGE: &str = "https://source.example/acme/widgets";

fn settings(replica: &ReplicaKey, features_off: bool, signpost: Option<&str>) -> WriteItem {
    WriteItem {
        action: Action::Update,
        replica: Some(replica.clone()),
        copy: None,
        parent: None,
        object: ReplicaObject::ReplicaSettings(ReplicaSettings {
            features_off,
            signpost: signpost.map(str::to_string),
            forking_off: None,
            protected_branch: None,
            issue_tracker: None,
            lfs_off: None,
        }),
        mask: Vec::new(),
    }
}

#[tokio::test]
async fn replica_settings_switch_features_off_and_signpost_the_source() {
    let world = World::new();
    let connector = world.connector(BOT_TOKEN);
    let replica = replica_of(&world, "acme", "widgets");
    let results = connector
        .write(vec![settings(&replica, true, Some(SOURCE_PAGE))])
        .await;
    assert_eq!(results[0].as_ref().unwrap().key, replica);
    assert!(results[0].as_ref().unwrap().degraded.is_empty());
    let written = world.forge.get("acme", "widgets").unwrap();
    assert!(written.features_off);
    assert_eq!(written.website.as_deref(), Some(SOURCE_PAGE));

    // A replayed write converges on the same end state.
    connector
        .write(vec![settings(&replica, true, Some(SOURCE_PAGE))])
        .await[0]
        .as_ref()
        .unwrap();
    assert_eq!(world.forge.get("acme", "widgets").unwrap(), written);

    // A signpost longer than the forge keeps is dropped, and reported degraded: a loss
    // that depends on this replica's own value (ENG-39).
    let long = format!("https://source.example/acme/{}", "w".repeat(64));
    let results = connector
        .write(vec![settings(&replica, true, Some(&long))])
        .await;
    assert_eq!(results[0].as_ref().unwrap().degraded, ["signpost"]);
    assert_eq!(world.forge.get("acme", "widgets").unwrap().website, None);
}

/// ENG-67, FJ-17: settings land where the replica's id is, never on the repository that took
/// the path it was recorded at, and a replica its id no longer finds is `not_found`.
#[tokio::test]
async fn replica_settings_are_written_where_the_replicas_id_is() {
    let world = World::new();
    let connector = world.connector(BOT_TOKEN);
    let replica = replica_of(&world, "acme", "widgets");
    world.forge.rename("acme", "widgets", "gears");
    world.forge.repository("acme", "widgets");
    let other = world.forge.get("acme", "widgets").unwrap();

    let written = connector
        .write(vec![settings(&replica, true, Some(SOURCE_PAGE))])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(written.key.key, replica.key);
    assert_eq!(written.key.path.name, "gears", "where they were written");
    let gears = world.forge.get("acme", "gears").unwrap();
    assert!(gears.features_off);
    assert_eq!(gears.website.as_deref(), Some(SOURCE_PAGE));
    assert_eq!(world.forge.get("acme", "widgets"), Some(other.clone()));

    world.forge.delete("acme", "gears");
    let results = connector
        .write(vec![settings(&replica, true, Some(SOURCE_PAGE))])
        .await;
    assert_eq!(results, [Err(Outcome::NotFound)]);
    assert_eq!(world.forge.get("acme", "widgets"), Some(other));
}

/// ENG-32: an answer for another repository, which took the replica's path between the
/// lookup and the write, is never reported as the replica's settings written.
#[tokio::test]
async fn replica_settings_answered_for_another_repository_are_not_found() {
    let world = World::new();
    let replica = replica_of(&world, "acme", "widgets");
    let (forge, transport) = (world.forge.clone(), world.forge.transport(BOT_TOKEN));
    let connector = start(
        FakeForge::new,
        ConnectorContext {
            instance: "fake".into(),
            url: world.forge.url().clone(),
            credential: "test".into(),
            credential_kind: "token".into(),
            engine: Default::default(),
            transport: HttpService::new(tower::service_fn(move |request: http::Request<_>| {
                if request.method() == http::Method::PATCH {
                    forge.rename("acme", "widgets", "gears");
                    forge.repository("acme", "widgets");
                }
                tower::ServiceExt::oneshot(transport.clone(), request)
            })),
        },
    );
    let results = connector
        .write(vec![settings(&replica, true, Some(SOURCE_PAGE))])
        .await;
    assert_eq!(results, [Err(Outcome::NotFound)]);
}

#[tokio::test]
async fn git_remotes_and_pages_are_under_the_forges_url() {
    let world = World::new();
    let connector = world.connector(ADA_TOKEN);
    let path = RepositoryPath {
        owner: "acme".into(),
        name: "widgets".into(),
    };
    for side in [Side::Source, Side::Destination] {
        let remote = connector.git_remote(&path, side).await.unwrap();
        assert_eq!(
            remote.url,
            format!("{}git/acme/widgets.git", world.forge.url())
        );
        assert_eq!(
            remote.presentation,
            Presentation::Basic {
                username: "strait".into()
            }
        );
    }
    let detection = connector
        .detect(&organization("acme"), None, &Known::default())
        .await
        .unwrap();
    let repository = &detection.repositories[0].repository;
    let page = connector
        .url_of(&ObjectPath::Repository {
            owner: repository.owner.clone(),
            name: repository.name.clone(),
        })
        .await
        .unwrap();
    assert_eq!(page.as_str(), format!("{}acme/widgets", world.forge.url()));
}

#[tokio::test]
async fn every_request_names_the_api_bucket_and_carries_the_token_the_transport_presents() {
    let world = World::new();
    let connector = world.connector(ADA_TOKEN);
    connector.probe(&organization("acme")).await.unwrap();
    let requests = world.forge.requests();
    assert_eq!(
        requests
            .iter()
            .map(|r| format!("{} {}", r.method, r.path))
            .collect::<Vec<_>>(),
        [
            "GET /api/account",
            "GET /api/limits",
            "GET /api/fields",
            "GET /api/namespaces/acme",
            "GET /api/namespaces/acme/role"
        ]
    );
    assert!(
        requests
            .iter()
            .all(|r| r.token.as_deref() == Some(ADA_TOKEN))
    );
}

fn widgets_origin(world: &World) -> Origin {
    Origin {
        instance: "fake".into(),
        kind: ObjectKind::Repository,
        key: world.forge.get("acme", "widgets").unwrap().id.to_string(),
    }
}

fn widgets_path() -> RepositoryPath {
    RepositoryPath {
        owner: "acme".into(),
        name: "widgets".into(),
    }
}

fn known_issues(world: &World, count: u64) -> Known {
    Known {
        counts: vec![strait_sdk::protocol::KnownCount {
            repository: widgets_origin(world).key,
            kind: ObjectKind::Issue,
            count,
        }],
        collections_due: None,
        relations_due: None,
    }
}

#[tokio::test]
async fn issues_are_flagged_by_their_newest_update_and_their_count() {
    let world = World::new();
    let connector = world.connector(ADA_TOKEN);
    let acme = organization("acme");

    let first = connector
        .detect(&acme, None, &Known::default())
        .await
        .unwrap();
    assert!(first.changed.is_empty(), "no issues yet");

    world.set_time("2026-12-01T10:00:00Z".parse().unwrap());
    world
        .forge
        .open_issue("acme", "widgets", "ada", "Widgets break", Some("Steps"));
    let second = connector
        .detect(&acme, Some(&first.cursor), &Known::default())
        .await
        .unwrap();
    assert_eq!(second.changed.len(), 1);
    assert_eq!(second.changed[0].repository, widgets_origin(&world).key);
    assert_eq!(second.changed[0].kind, ObjectKind::Issue);

    // The issue was updated in the second that sweep started, by the forge's clock, so it
    // may have changed again after the sweep read it: the next sweep flags it once more.
    world.set_time("2026-12-01T10:05:00Z".parse().unwrap());
    let again = connector
        .detect(&acme, Some(&second.cursor), &known_issues(&world, 1))
        .await
        .unwrap();
    assert_eq!(again.changed.len(), 1);

    // Once the engine knows the one issue, nothing changed.
    let third = connector
        .detect(&acme, Some(&again.cursor), &known_issues(&world, 1))
        .await
        .unwrap();
    assert!(third.changed.is_empty());

    // An edit moves the newest update.
    world.set_time("2026-12-01T11:00:00Z".parse().unwrap());
    world.forge.edit_issue("acme", "widgets", 1, |issue| {
        issue.title = "Widgets break badly".into();
    });
    let fourth = connector
        .detect(&acme, Some(&third.cursor), &known_issues(&world, 1))
        .await
        .unwrap();
    assert_eq!(fourth.changed.len(), 1);
}

#[tokio::test]
async fn issues_are_listed_since_the_window_and_read_by_number() {
    let world = World::new();
    let connector = world.connector(ADA_TOKEN);
    world.set_time("2026-12-01T10:00:00Z".parse().unwrap());
    world
        .forge
        .open_issue("acme", "widgets", "ada", "One", Some("first"));
    world.set_time("2026-12-01T11:00:00Z".parse().unwrap());
    world
        .forge
        .open_issue("acme", "widgets", "ada", "Two", None);

    let list = |cursor| strait_sdk::protocol::List {
        kind: ObjectKind::Issue,
        repository: widgets_origin(&world),
        path: widgets_path(),
        cursor,
        issues: Vec::new(),
    };
    let listed = connector.list(list(None)).await.unwrap();
    let titles: Vec<_> = listed
        .snapshots
        .iter()
        .filter_map(|snapshot| match snapshot {
            strait_sdk::model::Snapshot::Issue(issue) => Some(issue.title.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(titles, ["One", "Two"]);
    let strait_sdk::model::Snapshot::Issue(one) = &listed.snapshots[0] else {
        panic!("the first snapshot is an issue");
    };
    assert_eq!(one.author.login, "ada");
    assert_eq!(one.repository, widgets_origin(&world));
    assert!(!listed.cursor.0.contains("One") && !listed.cursor.0.contains("ada"));

    // The next window starts when the forge answered, by its clock, inclusive: an issue
    // updated in that second is read again.
    let again = connector
        .list(list(Some(listed.cursor.clone())))
        .await
        .unwrap();
    assert_eq!(again.snapshots.len(), 1);
    // Never the newest update read: the window moves with the forge's clock.
    world.set_time("2026-12-01T12:00:00Z".parse().unwrap());
    let quiet = connector.list(list(Some(again.cursor))).await.unwrap();
    assert_eq!(quiet.snapshots.len(), 1);
    connector.list(list(Some(quiet.cursor))).await.unwrap();
    let last = world.forge.requests().pop().unwrap();
    assert!(
        last.path.contains("since=2026-12-01T12%3A00%3A00Z"),
        "{}",
        last.path
    );

    // `cursor_now` is a window starting at the forge's time, whatever the issues hold.
    world.set_time("2026-12-01T10:30:00Z".parse().unwrap());
    let now = connector
        .cursor_now(strait_sdk::protocol::CursorNow {
            kind: ObjectKind::Issue,
            repository: widgets_origin(&world),
            path: widgets_path(),
        })
        .await
        .unwrap();
    assert!(!now.0.contains("widgets") && !now.0.contains("acme"));
    let since_now = connector.list(list(Some(now))).await.unwrap();
    assert_eq!(since_now.snapshots.len(), 1, "Two, updated at 11:00");

    let read = connector
        .read(strait_sdk::protocol::Read {
            comments: None,
            origin: one.origin.clone(),
            repository: Some(widgets_origin(&world)),
            path: widgets_path(),
            number: Some(1),
            parent: None,
        })
        .await
        .unwrap();
    assert_eq!(read.snapshot, listed.snapshots[0]);
    assert_eq!(read.relations.unwrap(), listed.relations[0]);
    let another = connector
        .read(strait_sdk::protocol::Read {
            comments: None,
            origin: one.origin.clone(),
            repository: Some(widgets_origin(&world)),
            path: widgets_path(),
            number: Some(2),
            parent: None,
        })
        .await
        .unwrap_err();
    assert_eq!(another, Outcome::NotFound);
}

#[tokio::test]
async fn an_issue_is_written_and_its_result_comes_from_a_re_read() {
    let world = World::new();
    let connector = world.connector(BOT_TOKEN);
    let replica = ReplicaKey {
        key: widgets_origin(&world).key,
        path: widgets_path(),
    };
    let issue = |title: &str, state| strait_sdk::protocol::ReplicaIssue {
        labels: Vec::new(),
        milestone: None,
        title: title.into(),
        body: "body".into(),
        state,
        locked: false,
        lock_reason: None,
        number: None,
        created_at: None,
    };
    let created = connector
        .write(vec![WriteItem {
            action: Action::Create,
            replica: Some(replica.clone()),
            copy: None,
            parent: None,
            object: ReplicaObject::Issue(issue("One", strait_sdk::model::IssueState::Closed)),
            mask: issue_mask(),
        }])
        .await
        .remove(0)
        .unwrap();
    let copy = created.copy.clone().unwrap();
    assert_eq!(copy.number, Some(1));
    let stored = &world.forge.issues("acme", "widgets")[0];
    assert_eq!(copy.key, stored.id.to_string());
    assert_eq!(stored.state, strait_sdk::model::IssueState::Closed);
    assert_eq!(stored.author.as_ref().unwrap().login, "strait-bot");
    assert_eq!(
        created.fingerprint,
        Some(
            strait_sdk::field_mask::FieldMask::new(&issue_mask())
                .fingerprint(&issue("One", strait_sdk::model::IssueState::Closed))
        )
    );

    let updated = connector
        .write(vec![WriteItem {
            action: Action::Update,
            replica: Some(replica),
            copy: Some(copy),
            parent: None,
            object: ReplicaObject::Issue(issue("Uno", strait_sdk::model::IssueState::Open)),
            mask: issue_mask(),
        }])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(world.forge.issues("acme", "widgets")[0].title, "Uno");
    assert_ne!(updated.fingerprint, created.fingerprint);
}

/// Every field of an issue the connector writes.
fn issue_mask() -> Vec<String> {
    ["title", "body", "state", "locked"]
        .map(String::from)
        .to_vec()
}

/// The lock requests the forge received, as `METHOD path`.
fn lock_calls(world: &World) -> Vec<String> {
    world
        .forge
        .requests()
        .into_iter()
        .filter(|request| request.path.ends_with("/lock"))
        .map(|request| format!("{} {}", request.method, request.path))
        .collect()
}

#[tokio::test]
async fn a_created_issue_is_locked_by_a_second_call_and_never_locked_again_for_its_reason() {
    let world = World::new();
    let connector = world.connector(BOT_TOKEN);
    let replica = ReplicaKey {
        key: widgets_origin(&world).key,
        path: widgets_path(),
    };
    let issue = |reason| strait_sdk::protocol::ReplicaIssue {
        labels: Vec::new(),
        milestone: None,
        title: "One".into(),
        body: "body".into(),
        state: strait_sdk::model::IssueState::Open,
        locked: true,
        lock_reason: reason,
        number: None,
        created_at: None,
    };
    let created = connector
        .write(vec![WriteItem {
            action: Action::Create,
            replica: Some(replica.clone()),
            copy: None,
            parent: None,
            // No reason: the signposting text.
            object: ReplicaObject::Issue(issue(None)),
            mask: issue_mask(),
        }])
        .await
        .remove(0)
        .unwrap();
    let stored = &world.forge.issues("acme", "widgets")[0];
    assert!(stored.locked);
    assert_eq!(
        stored.lock_reason.as_deref(),
        Some("Replica: comment on the source")
    );
    assert_eq!(
        lock_calls(&world),
        ["PUT /api/repositories/acme/widgets/issues/1/lock"]
    );

    // Another reason locks nothing again, and the fingerprint doesn't hold it.
    let updated = connector
        .write(vec![WriteItem {
            action: Action::Update,
            replica: Some(replica.clone()),
            copy: created.copy.clone(),
            parent: None,
            object: ReplicaObject::Issue(issue(Some(LockReason::Spam))),
            mask: issue_mask(),
        }])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(lock_calls(&world).len(), 1);
    assert_eq!(updated.fingerprint, created.fingerprint);
    assert!(updated.degraded.is_empty(), "{:?}", updated.degraded);

    // Unlocked when the item says so; left locked when its mask leaves the lock alone.
    let unlocked = strait_sdk::protocol::ReplicaIssue {
        labels: Vec::new(),
        milestone: None,
        locked: false,
        lock_reason: None,
        ..issue(None)
    };
    let mut without_lock = issue_mask();
    without_lock.retain(|field| field != "locked");
    connector
        .write(vec![WriteItem {
            action: Action::Update,
            replica: Some(replica.clone()),
            copy: created.copy.clone(),
            parent: None,
            object: ReplicaObject::Issue(unlocked.clone()),
            mask: without_lock,
        }])
        .await
        .remove(0)
        .unwrap();
    assert!(world.forge.issues("acme", "widgets")[0].locked);
    connector
        .write(vec![WriteItem {
            action: Action::Update,
            replica: Some(replica),
            copy: created.copy,
            parent: None,
            object: ReplicaObject::Issue(unlocked),
            mask: issue_mask(),
        }])
        .await
        .remove(0)
        .unwrap();
    assert!(!world.forge.issues("acme", "widgets")[0].locked);
    assert_eq!(
        lock_calls(&world)[1],
        "DELETE /api/repositories/acme/widgets/issues/1/lock"
    );
}

#[tokio::test]
async fn a_lock_call_that_fails_leaves_the_created_issue_unfinished() {
    let world = World::new();
    let connector = world.connector(BOT_TOKEN);
    // The create is served; the lock call meets the forge down.
    world
        .forge
        .answer_api([Answer::Serve, Answer::Unavailable(503)]);
    let refused = connector
        .write(vec![WriteItem {
            action: Action::Create,
            replica: Some(ReplicaKey {
                key: widgets_origin(&world).key,
                path: widgets_path(),
            }),
            copy: None,
            parent: None,
            object: ReplicaObject::Issue(strait_sdk::protocol::ReplicaIssue {
                labels: Vec::new(),
                milestone: None,
                title: "One".into(),
                body: String::new(),
                state: strait_sdk::model::IssueState::Open,
                locked: true,
                lock_reason: None,
                number: None,
                created_at: None,
            }),
            mask: issue_mask(),
        }])
        .await
        .remove(0)
        .unwrap();
    // The issue exists already, so the item names its copy and is never created again.
    assert_eq!(refused.unfinished, Some(Outcome::Unavailable));
    assert_eq!(refused.copy.unwrap().number, Some(1));
    assert_eq!(refused.fingerprint, None);
    assert_eq!(world.forge.issues("acme", "widgets").len(), 1);
}

#[tokio::test]
async fn the_probe_declares_the_fields_the_forge_serves_of_each_kind() {
    let world = World::new();
    let connector = world.connector(ADA_TOKEN);
    let readable = || async {
        connector
            .probe(&organization("acme"))
            .await
            .unwrap()
            .readable
    };
    let fields = readable().await;
    let kinds: Vec<_> = fields.iter().map(|readable| readable.kind).collect();
    assert_eq!(
        kinds,
        [
            ObjectKind::Issue,
            ObjectKind::Comment,
            ObjectKind::Label,
            ObjectKind::Milestone,
            ObjectKind::Release,
            ObjectKind::Asset
        ]
    );
    assert!(fields[0].fields.iter().any(|field| field == "locked"));
    assert!(fields[0].fields.iter().any(|field| field == "reactions"));
    assert!(fields[1].fields.iter().any(|field| field == "minimized"));

    world.forge.withhold_issue_field("locked");
    let fields = readable().await;
    assert!(!fields[0].fields.iter().any(|field| field == "locked"));
    assert!(fields[0].fields.iter().any(|field| field == "title"));
}

#[tokio::test]
async fn the_probe_reports_the_forges_title_limit() {
    let world = World::new();
    let limit = TextLimit {
        max: 40.try_into().unwrap(),
        unit: TextUnit::Bytes,
    };
    world.forge.set_title_limit(Some(limit));
    let probe = world
        .connector(ADA_TOKEN)
        .probe(&organization("acme"))
        .await
        .unwrap();
    assert_eq!(probe.title_limit, Some(limit));
}

fn list_widgets(world: &World, cursor: Option<Cursor>) -> strait_sdk::protocol::List {
    strait_sdk::protocol::List {
        kind: ObjectKind::Issue,
        repository: widgets_origin(world),
        path: widgets_path(),
        cursor,
        issues: Vec::new(),
    }
}

#[tokio::test]
async fn a_listing_reads_every_page_and_one_cut_off_is_incomplete() {
    let world = World::new();
    let connector = world.connector(ADA_TOKEN);
    world.forge.set_issue_page_size(1);
    for title in ["One", "Two", "Three"] {
        world
            .forge
            .open_issue("acme", "widgets", "ada", title, None);
    }
    let listed = connector.list(list_widgets(&world, None)).await.unwrap();
    assert_eq!(listed.snapshots.len(), 3);

    world.forge.cut_off_issue_listings("acme", "widgets", 1);
    let outcome = connector
        .list(list_widgets(&world, None))
        .await
        .unwrap_err();
    assert_eq!(
        outcome,
        Outcome::Incomplete {
            reason: "the listing was cut off mid-pagination".into(),
            fields: vec!["issues".into()],
        }
    );
    // The fault is spent: the next listing is whole.
    assert_eq!(
        connector
            .list(list_widgets(&world, None))
            .await
            .unwrap()
            .snapshots
            .len(),
        3
    );
}

#[tokio::test]
async fn an_unreadable_issue_is_incomplete_never_an_issue_with_no_author() {
    let world = World::new();
    let connector = world.connector(ADA_TOKEN);
    world
        .forge
        .open_issue("acme", "widgets", "ada", "One", None);
    world
        .forge
        .open_issue("acme", "widgets", "ada", "Two", None);
    world.forge.set_issue_unreadable("acme", "widgets", 1, true);

    let listed = connector.list(list_widgets(&world, None)).await.unwrap();
    assert_eq!(listed.snapshots.len(), 1);
    assert_eq!(listed.incomplete.len(), 1);
    assert_eq!(listed.incomplete[0].fields, ["author"]);
    let one = &world.forge.issues("acme", "widgets")[0];
    assert_eq!(listed.incomplete[0].origin.key, one.id.to_string());

    let outcome = connector
        .read(strait_sdk::protocol::Read {
            comments: None,
            origin: listed.incomplete[0].origin.clone(),
            repository: Some(widgets_origin(&world)),
            path: widgets_path(),
            number: Some(1),
            parent: None,
        })
        .await
        .unwrap_err();
    assert!(
        matches!(&outcome, Outcome::Incomplete { fields, .. } if fields == &["author"]),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn a_refused_create_is_a_validation_outcome() {
    let world = World::new();
    let connector = world.connector(BOT_TOKEN);
    world
        .forge
        .refuse_writes(422, |_, path, _| path.ends_with("/issues"));
    let item = || WriteItem {
        action: Action::Create,
        replica: Some(ReplicaKey {
            key: widgets_origin(&world).key,
            path: widgets_path(),
        }),
        copy: None,
        parent: None,
        object: ReplicaObject::Issue(strait_sdk::protocol::ReplicaIssue {
            labels: Vec::new(),
            milestone: None,
            title: "One".into(),
            body: String::new(),
            state: strait_sdk::model::IssueState::Open,
            locked: false,
            lock_reason: None,
            number: None,
            created_at: None,
        }),
        mask: issue_mask(),
    };
    let refused = connector.write(vec![item()]).await.remove(0).unwrap_err();
    assert_eq!(refused, Outcome::Validation { field: None });
    assert!(world.forge.issues("acme", "widgets").is_empty());
    world.forge.accept_writes();
    assert!(connector.write(vec![item()]).await.remove(0).is_ok());
}

#[tokio::test]
async fn a_deletion_a_complete_read_explained_flags_its_repository_once() {
    let world = World::new();
    let connector = world.connector(ADA_TOKEN);
    let acme = organization("acme");
    world
        .forge
        .open_issue("acme", "widgets", "ada", "One", None);
    world
        .forge
        .open_issue("acme", "widgets", "ada", "Two", None);
    let first = connector
        .detect(&acme, None, &known_issues(&world, 0))
        .await
        .unwrap();

    world.set_time("2026-12-01T10:00:00Z".parse().unwrap());
    world.forge.delete_issue("acme", "widgets", 1);
    // The engine still holds both: the count flags the repository...
    let flagged = connector
        .detect(&acme, Some(&first.cursor), &known_issues(&world, 2))
        .await
        .unwrap();
    assert_eq!(flagged.changed.len(), 1);
    // ...and once the engine recorded the cursor after a complete read, not again.
    let after = connector
        .detect(&acme, Some(&flagged.cursor), &known_issues(&world, 2))
        .await
        .unwrap();
    assert!(after.changed.is_empty());

    // A deleted issue's number is never given again.
    assert_eq!(
        world
            .forge
            .open_issue("acme", "widgets", "ada", "Three", None),
        3
    );
}

#[tokio::test]
async fn an_issues_comments_follow_it_in_a_listing_and_read_alone() {
    let world = World::new();
    let connector = world.connector(ADA_TOKEN);
    let number = world
        .forge
        .open_issue("acme", "widgets", "ada", "One", None);
    let id = world
        .forge
        .comment("acme", "widgets", number, "ada", "Same here");
    world.forge.edit_comment("acme", "widgets", id, |comment| {
        comment.minimized = Some("off_topic".into());
        comment.reactions = vec![strait_fake_forge::api::Reaction {
            emoji: "\u{2764}\u{FE0F}".into(),
            count: 2,
        }];
    });
    world
        .forge
        .open_issue("acme", "widgets", "ada", "Quiet", None);

    let listed = connector
        .list(strait_sdk::protocol::List {
            kind: ObjectKind::Issue,
            repository: widgets_origin(&world),
            path: widgets_path(),
            cursor: None,
            issues: Vec::new(),
        })
        .await
        .unwrap();
    let kinds: Vec<_> = listed
        .snapshots
        .iter()
        .map(|snapshot| match snapshot {
            strait_sdk::model::Snapshot::Issue(issue) => issue.title.clone(),
            strait_sdk::model::Snapshot::Comment(comment) => comment.origin.key.clone(),
            other => panic!("an issue listing answered {other:?}"),
        })
        .collect();
    assert_eq!(
        kinds,
        ["One".to_string(), id.to_string(), "Quiet".to_string()]
    );
    let strait_sdk::model::Snapshot::Comment(comment) = &listed.snapshots[1] else {
        panic!("a comment follows its issue");
    };
    let strait_sdk::model::Snapshot::Issue(issue) = &listed.snapshots[0] else {
        panic!("the issue comes first");
    };
    assert_eq!(comment.issue, issue.origin);
    assert_eq!(comment.minimized.as_deref(), Some("off_topic"));
    // The emoji key: U+FE0F removed (GH-32).
    assert_eq!(comment.reactions[0].emoji, "\u{2764}");
    // Only the commented issue's comments are listed.
    let listings = world
        .forge
        .requests()
        .iter()
        .filter(|request| request.path.ends_with("/comments"))
        .count();
    assert_eq!(listings, 1);

    let read = connector
        .read(strait_sdk::protocol::Read {
            comments: None,
            origin: comment.origin.clone(),
            repository: Some(widgets_origin(&world)),
            path: widgets_path(),
            number: Some(number),
            parent: Some(issue.origin.clone()),
        })
        .await
        .unwrap();
    assert_eq!(read.snapshot, listed.snapshots[1]);
}

/// An issue read with its comments is what a listing reads of it, and one of them the forge
/// can't serve whole is incomplete.
#[tokio::test]
async fn an_issue_is_read_with_its_comments_where_they_are_asked_for() {
    let world = World::new();
    let connector = world.connector(ADA_TOKEN);
    let number = world
        .forge
        .open_issue("acme", "widgets", "ada", "One", None);
    let comment = |text| {
        let forge = &world.forge;
        forge.comment("acme", "widgets", number, "ada", text)
    };
    let (first, second) = (comment("Same here"), comment("And here"));
    world.forge.set_comment_unreadable(second, true);
    use strait_sdk::model::Snapshot;
    let listed = connector.list(list_widgets(&world, None)).await.unwrap();
    let [Snapshot::Issue(issue), Snapshot::Comment(whole)] = &listed.snapshots[..] else {
        panic!("{:?}", listed.snapshots);
    };
    assert_eq!(whole.origin.key, first.to_string());

    let read = |comments| {
        connector.read(strait_sdk::protocol::Read {
            comments,
            origin: issue.origin.clone(),
            repository: Some(widgets_origin(&world)),
            path: widgets_path(),
            number: Some(number),
            parent: None,
        })
    };
    let with = read(Some(true)).await.unwrap();
    assert_eq!(with.snapshot, listed.snapshots[0]);
    assert_eq!(with.relations.as_ref(), listed.relations.first());
    assert_eq!(with.comments, std::slice::from_ref(whole));
    assert_eq!(with.incomplete, listed.incomplete);
    assert_eq!(with.incomplete[0].origin.key, second.to_string());
    let without = read(None).await.unwrap();
    assert_eq!((without.comments, without.incomplete), (vec![], vec![]));
}

#[tokio::test]
async fn a_copy_is_read_as_stored_and_a_lost_repository_tells_no_access_from_not_found() {
    use strait_sdk::model::IssueState;
    use strait_sdk::protocol::{CopyKey, ReadCopy, ReplicaComment, ReplicaIssue};

    let world = World::new();
    let connector = world.connector(BOT_TOKEN);
    let replica = ReplicaKey {
        key: widgets_origin(&world).key,
        path: widgets_path(),
    };
    let number = world
        .forge
        .open_issue("acme", "widgets", "ada", "Native", Some("by hand"));
    let issue = world.forge.issues("acme", "widgets")[0].clone();
    let comment = world
        .forge
        .comment("acme", "widgets", number, "ada", "a comment");
    let read = |kind, copy: Option<CopyKey>| ReadCopy {
        kind,
        replica: replica.clone(),
        copy,
        parent: None,
    };
    let issue_copy = CopyKey {
        key: issue.id.to_string(),
        number: Some(number),
    };
    let comment_copy = CopyKey {
        key: comment.to_string(),
        number: None,
    };

    assert_eq!(
        connector
            .read_copy(read(ObjectKind::Issue, Some(issue_copy.clone())))
            .await,
        Ok(ReplicaObject::Issue(ReplicaIssue {
            labels: Vec::new(),
            milestone: None,
            title: "Native".into(),
            body: "by hand".into(),
            state: IssueState::Open,
            locked: false,
            lock_reason: None,
            number: Some(number),
            created_at: Some(issue.created_at),
        }))
    );
    assert_eq!(
        connector
            .read_copy(read(ObjectKind::Comment, Some(comment_copy.clone())))
            .await,
        Ok(ReplicaObject::Comment(ReplicaComment {
            body: "a comment".into(),
            created_at: Some(issue.created_at),
        }))
    );
    // With no copy, the replica itself: its path, its visibility, and whether it is archived.
    assert_eq!(
        connector
            .read_copy(read(ObjectKind::Repository, None))
            .await,
        Ok(ReplicaObject::Repository(ReplicaRepository {
            path: Some(widgets_path()),
            namespace: None,
            name: "widgets".into(),
            visibility: Visibility::Public,
            archived: Some(false),
            object_format: Some(ObjectFormat::Sha1),
            default_branch: Some("main".into()),
            features_off: None,
            description: None,
            topics: Vec::new(),
        }))
    );

    // Another issue at the copy's number is not the copy.
    let other = CopyKey {
        key: "999999".into(),
        number: Some(number),
    };
    assert_eq!(
        connector
            .read_copy(read(ObjectKind::Issue, Some(other)))
            .await,
        Err(Outcome::NotFound)
    );

    // Lost access is `no_access`, for a copy and the replica alike.
    world.forge.set_access("acme", "widgets", false);
    for (kind, copy) in [
        (ObjectKind::Issue, Some(issue_copy.clone())),
        (ObjectKind::Comment, Some(comment_copy)),
        (ObjectKind::Repository, None),
    ] {
        assert_eq!(
            connector.read_copy(read(kind, copy)).await,
            Err(Outcome::NoAccess)
        );
    }
    world.forge.set_access("acme", "widgets", true);

    // Renamed, it is read where it is now, though another repository took its path.
    world.forge.rename("acme", "widgets", "gears");
    world.forge.repository("acme", "widgets");
    let read_there = connector
        .read_copy(read(ObjectKind::Repository, None))
        .await;
    let Ok(ReplicaObject::Repository(renamed)) = read_there else {
        panic!("{read_there:?}");
    };
    let gears = RepositoryPath {
        name: "gears".into(),
        ..widgets_path()
    };
    assert_eq!(renamed.path, Some(gears));
    world.forge.delete("acme", "widgets");
    world.forge.rename("acme", "gears", "widgets");

    // Another repository at the replica's path is not the replica, which is gone here.
    let elsewhere = ReadCopy {
        kind: ObjectKind::Repository,
        replica: ReplicaKey {
            key: "999999".into(),
            path: widgets_path(),
        },
        copy: None,
        parent: None,
    };
    assert_eq!(connector.read_copy(elsewhere).await, Err(Outcome::NotFound));

    // A deleted copy is `not_found`, and so is a deleted replica.
    world.forge.delete_issue("acme", "widgets", number);
    assert_eq!(
        connector
            .read_copy(read(ObjectKind::Issue, Some(issue_copy)))
            .await,
        Err(Outcome::NotFound)
    );
    world.forge.delete("acme", "widgets");
    assert_eq!(
        connector
            .read_copy(read(ObjectKind::Repository, None))
            .await,
        Err(Outcome::NotFound)
    );
}

#[tokio::test]
async fn an_issue_named_by_its_number_is_a_span() {
    let world = World::new();
    let connector = world.connector(ADA_TOKEN);
    let path = |name: &str| RepositoryPath {
        owner: "acme".into(),
        name: name.into(),
    };
    let text = "See #4, acme/gadgets#15; not a#1, x/y/z#2 or #x.";
    let parsed = connector
        .parse(Parse {
            repository: path("widgets"),
            texts: vec![SourceText {
                kind: TextKind::Body,
                text: text.into(),
            }],
        })
        .await
        .unwrap();
    let found: Vec<_> = parsed[0]
        .spans
        .iter()
        .map(|span| (&text[span.start as usize..span.end as usize], &span.target))
        .collect();
    let number = |name, number| Target::Number {
        repository: path(name),
        number,
    };
    assert_eq!(
        found,
        [
            ("#4", &number("widgets", 4)),
            ("acme/gadgets#15", &number("gadgets", 15))
        ]
    );
}

#[tokio::test]
async fn no_reference_starts_inside_another() {
    let world = World::new();
    let text = "#1/a#2 and #3#4";
    let parsed = world
        .connector(ADA_TOKEN)
        .parse(Parse {
            repository: RepositoryPath {
                owner: "acme".into(),
                name: "widgets".into(),
            },
            texts: vec![SourceText {
                kind: TextKind::Body,
                text: text.into(),
            }],
        })
        .await
        .unwrap();
    let found: Vec<_> = parsed[0]
        .spans
        .iter()
        .map(|span| &text[span.start as usize..span.end as usize])
        .collect();
    assert_eq!(found, ["#1", "#3"]);
}

#[tokio::test]
async fn a_title_takes_a_link_s_text_alone() {
    let world = World::new();
    let text = |kind| ComposeText {
        kind,
        text: "See #9".into(),
        spans: vec![ResolvedSpan {
            start: 4,
            end: 6,
            rendering: Rendering::Link {
                text: "acme/widgets#9".into(),
                url: "https://alpha.test/acme/widgets/issues/9".into(),
            },
        }],
        blocks: Vec::new(),
    };
    let composed = world
        .connector(ADA_TOKEN)
        .compose(Compose {
            texts: vec![text(TextKind::Title), text(TextKind::Body)],
            external_tracker: None,
            command_ran: None,
            techniques: Vec::new(),
        })
        .await
        .unwrap();
    let composed: Vec<_> = composed.iter().map(|composed| &*composed.text).collect();
    assert_eq!(
        composed,
        [
            "See acme/widgets#9",
            "See [acme/widgets#9](https://alpha.test/acme/widgets/issues/9)"
        ]
    );
}
