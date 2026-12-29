// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Repository events and the fields a replica follows, through the example connector in
//! process: what `detect` reports since its cursor, a rename by the replica's key, its
//! description, topics and default branch, an archived repository refusing every write
//! but its unarchiving, and `derive_path` (ticket #15: GH-12, ENG-62, ENG-66, FJ-16,
//! FJ-17, FJ-19, GIT-15).

use std::sync::Arc;

use jiff::Timestamp;
use strait_fake_forge::{FakeForge, Forge};
use strait_sdk::model::Visibility;
use strait_sdk::protocol::{
    Action, DerivePath, DerivedPath, Known, Namespace, NamespaceKind, Outcome, ReadCopy,
    ReplicaIssue, ReplicaKey, ReplicaObject, ReplicaRepository, RepositoryEvent,
    RepositoryEventKind, RepositoryPath, WriteItem,
};
use strait_sdk::testing::start;
use strait_sdk::{Connector, ConnectorContext};

const ADA_TOKEN: &str = "fake-SENTINEL-ada-token";
const BOT_TOKEN: &str = "fake-SENTINEL-bot-token";

struct World {
    _dir: tempfile::TempDir,
    forge: Forge,
}

impl World {
    /// A forge with the organization `acme`, the users `ada` and `strait-bot`, and acme's
    /// `widgets`.
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let forge = Forge::new(dir.path(), || Timestamp::UNIX_EPOCH);
        forge.organization("acme");
        forge.user("ada", ADA_TOKEN);
        forge.user("strait-bot", BOT_TOKEN);
        forge.repository("acme", "widgets");
        World { _dir: dir, forge }
    }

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

    fn id(&self, name: &str) -> String {
        self.forge.get("acme", name).unwrap().id.to_string()
    }

    /// acme's `name` as a replica key.
    fn replica(&self, name: &str) -> ReplicaKey {
        ReplicaKey {
            key: self.id(name),
            path: RepositoryPath {
                owner: "acme".into(),
                name: name.into(),
            },
        }
    }

    /// Pushes a branch `branch` with one commit into acme's `name`.
    fn push_branch(&self, name: &str, branch: &str) {
        let path = self.forge.path("acme", name);
        let script = format!(
            "git init -q -b {branch} work-{branch} && cd work-{branch} \
             && echo one > f && git add f && git commit -qm one \
             && git push -q {} {branch}",
            path.display()
        );
        let output = std::process::Command::new("sh")
            .arg("-ec")
            .arg(script)
            .current_dir(self._dir.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Ada")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_COMMITTER_NAME", "Ada")
            .env("GIT_COMMITTER_EMAIL", "ada@example.com")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn acme() -> Namespace {
    Namespace {
        kind: NamespaceKind::Organization,
        login: "acme".into(),
    }
}

fn event(repository: &str, kind: RepositoryEventKind) -> RepositoryEvent {
    RepositoryEvent {
        repository: repository.into(),
        kind,
    }
}

/// An update of the replica's fields `mask` names.
fn update(replica: &ReplicaKey, fields: ReplicaRepository, mask: &[&str]) -> WriteItem {
    WriteItem {
        action: Action::Update,
        replica: Some(replica.clone()),
        copy: None,
        parent: None,
        object: ReplicaObject::Repository(fields),
        mask: mask.iter().map(|field| field.to_string()).collect(),
    }
}

fn fields(name: &str) -> ReplicaRepository {
    ReplicaRepository {
        path: None,
        namespace: None,
        name: name.into(),
        visibility: Visibility::Public,
        archived: None,
        object_format: None,
        default_branch: None,
        features_off: None,
        description: None,
        topics: Vec::new(),
    }
}

#[tokio::test]
async fn detect_reports_each_repository_event_since_its_cursor() {
    let world = World::new();
    world.forge.repository("acme", "gadgets");
    world.forge.repository("acme", "gizmos");
    let connector = world.connector(ADA_TOKEN);
    let first = connector
        .detect(&acme(), None, &Known::default())
        .await
        .unwrap();
    // Without a cursor there is nothing to compare against.
    assert_eq!(first.events, []);

    let (widgets, gadgets, gizmos) = (world.id("widgets"), world.id("gadgets"), world.id("gizmos"));
    world.forge.rename("acme", "widgets", "sprockets");
    world.forge.update_repository("acme", "gadgets", |gadgets| {
        gadgets.archived = true;
        gadgets.visibility = Visibility::Private;
    });
    world.forge.delete("acme", "gizmos");
    world.forge.repository("acme", "doohickeys");
    let doohickeys = world.id("doohickeys");
    let second = connector
        .detect(&acme(), Some(&first.cursor), &Known::default())
        .await
        .unwrap();
    let mut events = second.events.clone();
    events.sort_by(|a, b| (&a.repository, a.kind).cmp(&(&b.repository, b.kind)));
    let mut expected = vec![
        event(&widgets, RepositoryEventKind::Renamed),
        event(&gadgets, RepositoryEventKind::Archived),
        event(&gadgets, RepositoryEventKind::VisibilityChanged),
        event(&gizmos, RepositoryEventKind::Vanished),
        event(&doohickeys, RepositoryEventKind::Created),
    ];
    expected.sort_by(|a, b| (&a.repository, a.kind).cmp(&(&b.repository, b.kind)));
    assert_eq!(events, expected);
    // The vanished repository has no snapshot; the cursor names no repository.
    assert!(
        second
            .repositories
            .iter()
            .all(|swept| swept.repository.origin.key != gizmos)
    );
    for name in ["sprockets", "widgets", "gadgets"] {
        assert!(!second.cursor.0.contains(name), "{}", second.cursor.0);
    }

    // Nothing since: no event. Unarchiving is one.
    let third = connector
        .detect(&acme(), Some(&second.cursor), &Known::default())
        .await
        .unwrap();
    assert_eq!(third.events, []);
    world
        .forge
        .update_repository("acme", "gadgets", |gadgets| gadgets.archived = false);
    let fourth = connector
        .detect(&acme(), Some(&third.cursor), &Known::default())
        .await
        .unwrap();
    assert_eq!(
        fourth.events,
        [event(&gadgets, RepositoryEventKind::Unarchived)]
    );
}

#[tokio::test]
async fn a_rename_finds_the_replica_by_its_key_and_answers_its_new_path() {
    let world = World::new();
    world.forge.repository("acme", "gadgets");
    let connector = world.connector(BOT_TOKEN);
    let widgets = world.replica("widgets");

    let written = connector
        .write(vec![update(&widgets, fields("sprockets"), &["name"])])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(written.key.key, widgets.key, "the same repository");
    assert_eq!(written.key.path.name, "sprockets");
    assert!(world.forge.get("acme", "widgets").is_none());
    assert_eq!(world.id("sprockets"), widgets.key);
    assert!(world.forge.path("acme", "sprockets").join("HEAD").exists());

    // Replayed with the key's old path, it finds the replica by its key, renamed already.
    let replayed = connector
        .write(vec![update(&widgets, fields("sprockets"), &["name"])])
        .await
        .remove(0)
        .unwrap();
    assert_eq!(replayed.key, written.key);

    // A name another repository holds is taken, and the replica keeps its own.
    let taken = connector
        .write(vec![update(&written.key, fields("gadgets"), &["name"])])
        .await;
    assert_eq!(taken[0], Err(Outcome::PathTaken));
    assert_eq!(world.id("sprockets"), widgets.key);

    // A key no repository has is not found, whatever its path holds.
    let gone = ReplicaKey {
        key: "9999".into(),
        path: written.key.path.clone(),
    };
    let missing = connector
        .write(vec![update(&gone, fields("anything"), &["name"])])
        .await;
    assert_eq!(missing[0], Err(Outcome::NotFound));
}

/// FJ-17: a field update finds the replica by its key too, and leaves the repository that
/// took the path it was recorded at as it is.
#[tokio::test]
async fn a_field_update_finds_the_replica_by_its_key() {
    let world = World::new();
    let connector = world.connector(BOT_TOKEN);
    let widgets = world.replica("widgets");
    world.forge.rename("acme", "widgets", "gears");
    world.forge.repository("acme", "widgets");
    let other = world.forge.get("acme", "widgets").unwrap();
    let described = ReplicaRepository {
        description: Some("Widgets, synced.".into()),
        ..fields("widgets")
    };
    let written = connector
        .write(vec![update(&widgets, described, &["description"])])
        .await
        .remove(0);
    assert_eq!(world.forge.get("acme", "widgets"), Some(other));
    let gears = world.forge.get("acme", "gears").unwrap();
    assert_eq!(gears.description.as_deref(), Some("Widgets, synced."));
    assert_eq!(written.unwrap().key, world.replica("gears"));
}

/// PROTO-28: an item after a rename in the same batch names the replica by its old path,
/// and is written at the new one.
#[tokio::test]
async fn a_write_after_a_rename_in_its_batch_lands_at_the_new_path() {
    let world = World::new();
    let connector = world.connector(BOT_TOKEN);
    let widgets = world.replica("widgets");
    let described = ReplicaRepository {
        description: Some("Widgets, synced.".into()),
        ..fields("sprockets")
    };
    let batch = vec![
        update(&widgets, fields("sprockets"), &["name"]),
        update(&widgets, described, &["description"]),
    ];
    for _ in 0..2 {
        let results = connector.write(batch.clone()).await;
        assert!(results.iter().all(Result::is_ok), "{results:?}");
        let sprockets = world.forge.get("acme", "sprockets").unwrap();
        assert_eq!(sprockets.description.as_deref(), Some("Widgets, synced."));
    }
}

#[tokio::test]
async fn a_replicas_description_topics_and_default_branch_follow_the_mask() {
    let world = World::new();
    world.push_branch("widgets", "main");
    let connector = world.connector(BOT_TOKEN);
    let widgets = world.replica("widgets");
    let wanted = ReplicaRepository {
        description: Some("Widgets, synced.".into()),
        topics: vec!["rust".into(), "a".repeat(36), "sync".into()],
        default_branch: Some("trunk".into()),
        ..fields("widgets")
    };
    let mask = ["description", "topics", "default_branch"];

    // A default branch the replica doesn't hold is refused: it is pushed first (GIT-15).
    let refused = connector
        .write(vec![update(&widgets, wanted.clone(), &mask)])
        .await;
    assert!(
        matches!(refused[0], Err(Outcome::Validation { .. })),
        "{refused:?}"
    );
    assert_eq!(
        world.forge.get("acme", "widgets").unwrap().description,
        None
    );

    world.push_branch("widgets", "trunk");
    let written = connector
        .write(vec![update(&widgets, wanted.clone(), &mask)])
        .await
        .remove(0)
        .unwrap();
    // The topic over the forge's limit is left out, the others written.
    assert_eq!(written.degraded, ["topics"]);
    let stored = world.forge.get("acme", "widgets").unwrap();
    assert_eq!(stored.description.as_deref(), Some("Widgets, synced."));
    assert_eq!(stored.topics, ["rust", "sync"]);
    assert_eq!(stored.default_branch.as_deref(), Some("trunk"));
    let read = connector
        .read_copy(ReadCopy {
            kind: strait_sdk::model::ObjectKind::Repository,
            replica: widgets.clone(),
            copy: None,
            parent: None,
        })
        .await
        .unwrap();
    let ReplicaObject::Repository(read) = read else {
        panic!("{read:?}")
    };
    assert_eq!(
        (read.description, read.topics, read.default_branch),
        (
            Some("Widgets, synced.".to_string()),
            vec!["rust".to_string(), "sync".to_string()],
            Some("trunk".to_string())
        )
    );

    // A field in the mask with no value is cleared; one outside it is left alone.
    connector
        .write(vec![update(&widgets, fields("widgets"), &["description"])])
        .await
        .remove(0)
        .unwrap();
    let stored = world.forge.get("acme", "widgets").unwrap();
    assert_eq!(stored.description, None);
    assert_eq!(stored.topics, ["rust", "sync"]);
}

#[tokio::test]
async fn an_archived_repository_takes_nothing_but_its_unarchiving() {
    let world = World::new();
    let connector = world.connector(BOT_TOKEN);
    let widgets = world.replica("widgets");
    world
        .forge
        .update_repository("acme", "widgets", |widgets| widgets.archived = true);

    let issue = WriteItem {
        action: Action::Create,
        replica: Some(widgets.clone()),
        copy: None,
        parent: None,
        object: ReplicaObject::Issue(ReplicaIssue {
            title: "One".into(),
            body: "text".into(),
            state: strait_sdk::model::IssueState::Open,
            locked: false,
            lock_reason: None,
            labels: Vec::new(),
            milestone: None,
            number: None,
            created_at: None,
        }),
        mask: vec!["title".into(), "body".into(), "state".into()],
    };
    // An issue write is refused as Forgejo refuses it, `423`; a repository edit as GitLab
    // refuses one, `422`.
    let results = connector
        .write(vec![
            issue.clone(),
            update(&widgets, fields("sprockets"), &["name"]),
        ])
        .await;
    assert!(
        matches!(results[0], Err(Outcome::Refused { .. })),
        "{results:?}"
    );
    assert!(
        matches!(results[1], Err(Outcome::Validation { .. })),
        "{results:?}"
    );
    assert!(world.forge.issues("acme", "widgets").is_empty());
    assert!(world.forge.get("acme", "widgets").is_some());

    let unarchive = ReplicaRepository {
        archived: Some(false),
        ..fields("widgets")
    };
    let results = connector
        .write(vec![update(&widgets, unarchive, &["archived"]), issue])
        .await;
    assert!(results.iter().all(Result::is_ok), "{results:?}");
    assert_eq!(world.forge.issues("acme", "widgets").len(), 1);
}

#[tokio::test]
async fn derive_path_takes_a_name_the_forge_takes_and_derives_one_it_refuses() {
    let world = World::new();
    let connector = world.connector(BOT_TOKEN);
    let derive = async |name: &str| {
        connector
            .derive_path(DerivePath { name: name.into() })
            .await
    };
    let derived = |name: &str| Ok(DerivedPath { name: name.into() });
    assert_eq!(derive("widgets").await, derived("widgets"));
    assert_eq!(derive("x.git").await, derived("x-git"));
    assert!(matches!(
        derive("..").await,
        Err(Outcome::Validation { .. })
    ));
}
