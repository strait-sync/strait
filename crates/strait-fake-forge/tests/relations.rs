// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Relations through the example connector, in process: read with their issue, on their own
//! for the issues a detection names, and detected at the cadence the engine keeps.

use std::sync::Arc;

use jiff::Timestamp;
use strait_fake_forge::{FakeForge, Forge};
use strait_sdk::model::{ObjectKind, Origin, RelationKind};
use strait_sdk::protocol::{
    Cursor, Detection, IssueRelations, Known, List, Namespace, NamespaceKind, RepositoryPath,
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

    fn issue(&self, name: &str, number: u64) -> Origin {
        let issues = self.forge.issues("acme", name);
        let issue = issues.iter().find(|issue| issue.number == number).unwrap();
        Origin {
            instance: "fake".into(),
            kind: ObjectKind::Issue,
            key: issue.id.to_string(),
        }
    }

    fn list(&self, kind: ObjectKind, issues: Vec<String>) -> List {
        List {
            kind,
            repository: Origin {
                instance: "fake".into(),
                kind: ObjectKind::Repository,
                key: self.forge.get("acme", "widgets").unwrap().id.to_string(),
            },
            path: RepositoryPath {
                owner: "acme".into(),
                name: "widgets".into(),
            },
            cursor: None,
            issues,
        }
    }

    async fn detect(&self, cursor: Option<&Cursor>, due: bool) -> Detection {
        let acme = Namespace {
            kind: NamespaceKind::Organization,
            login: "acme".into(),
        };
        let known = Known {
            relations_due: Some(due),
            ..Known::default()
        };
        self.connector.detect(&acme, cursor, &known).await.unwrap()
    }
}

/// The issues a detection named for their relations, by repository.
fn named(detection: &Detection) -> Vec<(String, Vec<String>)> {
    detection
        .changed
        .iter()
        .filter(|changed| changed.kind == ObjectKind::Relation)
        .map(|changed| (changed.repository.clone(), changed.issues.clone()))
        .collect()
}

fn read(relations: &IssueRelations) -> Vec<(RelationKind, Origin, Origin)> {
    relations
        .relations
        .iter()
        .map(|relation| (relation.kind, relation.from.clone(), relation.to.clone()))
        .collect()
}

#[tokio::test]
async fn an_issue_is_listed_with_its_relations_from_its_side() {
    let world = World::new();
    let widgets = |number| ("acme", "widgets", number);
    world
        .forge
        .relate(RelationKind::Parent, widgets(2), widgets(1));
    world
        .forge
        .relate(RelationKind::Blocks, ("acme", "gadgets", 1), widgets(2));

    let listed = world
        .connector
        .list(world.list(ObjectKind::Issue, vec![]))
        .await
        .unwrap();
    let [one, two, three] = listed.relations.as_slice() else {
        panic!("{:?}", listed.relations);
    };
    // The parent's sub-issues are read from the sub-issues.
    assert_eq!(one.issue, world.issue("widgets", 1));
    assert!(one.relations.is_empty() && three.relations.is_empty());
    let (first, second) = (world.issue("widgets", 1), world.issue("widgets", 2));
    let blocker = world.issue("gadgets", 1);
    assert_eq!(
        read(two),
        [
            (RelationKind::Parent, second.clone(), first),
            (RelationKind::Blocks, blocker.clone(), second),
        ]
    );
    let end = two.ends.iter().find(|end| end.origin == blocker).unwrap();
    assert_eq!((end.path.name.as_str(), end.number), ("gadgets", 1));
}

#[tokio::test]
async fn a_relation_change_is_named_once_the_cadence_is_due() {
    let world = World::new();
    let first = world.detect(None, true).await;
    assert!(named(&first).is_empty());

    let (one, two) = (("acme", "widgets", 1), ("acme", "widgets", 2));
    world.forge.relate(RelationKind::RelatesTo, one, two);
    let early = world.detect(Some(&first.cursor), false).await;
    assert!(named(&early).is_empty());

    let due = world.detect(Some(&early.cursor), true).await;
    let widgets = world.forge.get("acme", "widgets").unwrap().id.to_string();
    let issues = vec![world.issue("widgets", 1).key, world.issue("widgets", 2).key];
    assert_eq!(named(&due), [(widgets, issues.clone())]);
    let after = world.detect(Some(&due.cursor), true).await;
    assert!(named(&after).is_empty());

    // Either end reads the one relation.
    let listed = world
        .connector
        .list(world.list(ObjectKind::Relation, issues))
        .await
        .unwrap();
    assert!(listed.snapshots.is_empty());
    let [from_one, from_two] = listed.relations.as_slice() else {
        panic!("{:?}", listed.relations);
    };
    assert_eq!(from_one.relations, from_two.relations);
    assert_eq!(from_one.relations.len(), 1);

    // An issue deleted takes its relations with it, and nothing says so.
    world.forge.delete_issue("acme", "widgets", 2);
    let listed = world
        .connector
        .list(world.list(
            ObjectKind::Relation,
            vec![from_one.issue.key.clone(), from_two.issue.key.clone()],
        ))
        .await
        .unwrap();
    assert_eq!(listed.relations.len(), 1);
    assert!(listed.relations[0].relations.is_empty());
    assert!(named(&world.detect(Some(&after.cursor), true).await).is_empty());
}
