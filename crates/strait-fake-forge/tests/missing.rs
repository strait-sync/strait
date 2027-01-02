// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Issues their repository no longer lists, through the example connector: the listing of
//! keys that shows them missing, what each one's read answers, and the comments deleted from a
//! copy.

use std::sync::Arc;

use jiff::Timestamp;
use strait_fake_forge::{FakeForge, Forge};
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{
    Action, CopyKey, Keys, Known, Namespace, NamespaceKind, Outcome, Read, ReplicaComment,
    ReplicaKey, ReplicaObject, RepositoryPath, Successor, WriteItem,
};
use strait_sdk::testing::start;
use strait_sdk::{Connector, ConnectorContext};

const TOKEN: &str = "fake-SENTINEL-ada-token";

struct World {
    _dir: tempfile::TempDir,
    forge: Forge,
    connector: Arc<dyn Connector>,
}

impl World {
    /// Acme's `widgets` with three issues and `gadgets` with one.
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let now: Timestamp = "2026-12-01T10:00:00Z".parse().unwrap();
        let forge = Forge::new(dir.path(), move || now);
        forge.organization("acme");
        forge.user("ada", TOKEN);
        for (name, issues) in [("widgets", 3), ("gadgets", 1)] {
            forge.repository("acme", name);
            for number in 1..=issues {
                forge.open_issue("acme", name, "ada", &format!("Issue {number}"), None);
            }
        }
        let connector = start(
            FakeForge::new,
            ConnectorContext {
                instance: "fake".into(),
                url: forge.url().clone(),
                credential: "test".into(),
                credential_kind: "token".into(),
                engine: Default::default(),
                transport: forge.transport(TOKEN),
            },
        );
        World {
            _dir: dir,
            forge,
            connector,
        }
    }

    fn id(&self, name: &str) -> String {
        self.forge.get("acme", name).unwrap().id.to_string()
    }

    fn issue_ids(&self, name: &str) -> Vec<String> {
        let issues = self.forge.issues("acme", name);
        issues.iter().map(|issue| issue.id.to_string()).collect()
    }

    fn read(&self, id: &str, number: u64) -> Read {
        let origin = |kind, key: String| Origin {
            instance: "fake".into(),
            kind,
            key,
        };
        Read {
            comments: None,
            origin: origin(ObjectKind::Issue, id.into()),
            repository: Some(origin(ObjectKind::Repository, self.id("widgets"))),
            path: path("widgets"),
            number: Some(number),
            parent: None,
        }
    }
}

fn path(name: &str) -> RepositoryPath {
    RepositoryPath {
        owner: "acme".into(),
        name: name.into(),
    }
}

#[tokio::test]
async fn a_repositorys_issues_are_counted_and_listed_by_key() {
    let world = World::new();
    let before = world.issue_ids("widgets");
    world.forge.delete_issue("acme", "widgets", 2);
    let keys = Keys {
        kind: ObjectKind::Issue,
        repository: world.read("0", 1).repository.unwrap(),
        path: path("widgets"),
        reconciling: None,
    };
    let found = world.connector.keys(keys).await.unwrap().keys;
    let found: Vec<_> = found.into_iter().map(|key| key.key).collect();
    assert_eq!(found, [before[0].clone(), before[2].clone()]);

    let acme = Namespace {
        kind: NamespaceKind::Organization,
        login: "acme".into(),
    };
    let detection = world.connector.detect(&acme, None, &Known::default()).await;
    let repositories = detection.unwrap().repositories;
    let counts: Vec<_> = repositories
        .iter()
        .map(|swept| (swept.repository.name.as_str(), swept.issue_count))
        .collect();
    assert_eq!(counts, [("gadgets", Some(1)), ("widgets", Some(2))]);
}

#[tokio::test]
async fn a_transferred_issue_names_its_successor_and_a_deleted_one_is_not_found() {
    let world = World::new();
    let before = world.issue_ids("widgets");
    world
        .forge
        .comment("acme", "widgets", 1, "ada", "Said here");
    let number = world.forge.transfer_issue("acme", "widgets", 1, "gadgets");
    assert_eq!(number, 2, "the next number there");
    world.forge.delete_issue("acme", "widgets", 2);

    let moved = world.connector.read(world.read(&before[0], 1)).await;
    let successor = Box::new(Successor {
        key: world.issue_ids("gadgets")[1].clone(),
        repository: world.id("gadgets"),
        path: path("gadgets"),
        number: 2,
    });
    assert_ne!(successor.key, before[0], "a new object");
    assert_eq!(moved, Err(Outcome::Moved { successor }));
    let comments = world.forge.comments("acme", "gadgets", 2);
    assert_eq!(comments[0].body.as_deref(), Some("Said here"));
    assert!(world.forge.comments("acme", "widgets", 1).is_empty());

    let deleted = world.connector.read(world.read(&before[1], 2)).await;
    assert_eq!(deleted, Err(Outcome::NotFound));
}

#[tokio::test]
async fn a_comment_is_deleted_by_its_copys_key() {
    let world = World::new();
    let gone = world.forge.comment("acme", "widgets", 1, "ada", "Gone");
    let kept = world.forge.comment("acme", "widgets", 1, "ada", "Kept");
    let delete = || WriteItem {
        action: Action::Delete,
        object: ReplicaObject::Comment(ReplicaComment {
            body: String::new(),
            created_at: None,
        }),
        replica: Some(ReplicaKey {
            key: world.id("widgets"),
            path: path("widgets"),
        }),
        copy: Some(CopyKey {
            key: gone.to_string(),
            number: None,
        }),
        parent: None,
        mask: Vec::new(),
    };
    let written = world.connector.write(vec![delete()]).await;
    assert!(written[0].is_ok(), "{written:?}");
    let left = world.forge.comments("acme", "widgets", 1);
    assert_eq!(left.iter().map(|left| left.id).collect::<Vec<_>>(), [kept]);
    let written = world.connector.write(vec![delete()]).await;
    assert_eq!(written, [Err(Outcome::NotFound)], "already gone");
}
