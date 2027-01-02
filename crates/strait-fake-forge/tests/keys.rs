// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! `keys` through the example connector, in process: what the reconciliation pass lists of a
//! source, what a replica holds, and what a forge does whose sweep shows no change.

use std::sync::{Arc, Mutex};

use jiff::{SignedDuration, Timestamp};
use strait_fake_forge::{FakeForge, Forge};
use strait_sdk::model::{ObjectKind, Origin, RelationKind};
use strait_sdk::protocol::{
    Keys, KeysFound, KeysIn, Known, KnownCount, Namespace, NamespaceKind, ObjectKey, Outcome,
    ReplicaKey, RepositoryPath,
};
use strait_sdk::testing::start;
use strait_sdk::{Connector, ConnectorContext};

const TOKEN: &str = "fake-SENTINEL-ada-token";

struct World {
    _dir: tempfile::TempDir,
    forge: Forge,
    connector: Arc<dyn Connector>,
    clock: Arc<Mutex<Timestamp>>,
}

impl World {
    /// Acme's `widgets` with three issues, opened a minute apart.
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(Mutex::new("2026-12-01T10:00:00Z".parse().unwrap()));
        let time = clock.clone();
        let forge = Forge::new(dir.path(), move || *time.lock().unwrap());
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
        let world = World {
            _dir: dir,
            forge,
            connector,
            clock,
        };
        world.forge.organization("acme");
        world.forge.user("ada", TOKEN);
        world.forge.repository("acme", "widgets");
        for number in 1..=3 {
            world.minute();
            let title = format!("Issue {number}");
            world
                .forge
                .open_issue("acme", "widgets", "ada", &title, Some("SENTINEL-BODY"));
        }
        world
    }

    /// A minute passes on the forge's clock.
    fn minute(&self) {
        *self.clock.lock().unwrap() += SignedDuration::from_mins(1);
    }

    fn origin(&self, kind: ObjectKind, key: u64) -> Origin {
        Origin {
            instance: "fake".into(),
            kind,
            key: key.to_string(),
        }
    }

    fn issue_ids(&self) -> Vec<u64> {
        let issues = self.forge.issues("acme", "widgets");
        issues.iter().map(|issue| issue.id).collect()
    }

    async fn reconciling(&self) -> KeysFound {
        let widgets = self.forge.get("acme", "widgets").unwrap().id;
        let keys = Keys {
            kind: ObjectKind::Issue,
            repository: self.origin(ObjectKind::Repository, widgets),
            path: path(),
            reconciling: Some(true),
        };
        self.connector.keys(keys).await.unwrap()
    }

    async fn held(&self, kind: ObjectKind) -> Result<Vec<ObjectKey>, Outcome> {
        let widgets = self.forge.get("acme", "widgets").unwrap().id;
        let replica = ReplicaKey {
            key: widgets.to_string(),
            path: path(),
        };
        let found = self.connector.keys_in(KeysIn { kind, replica }).await?;
        assert_eq!((found.relations, found.incomplete), (vec![], vec![]));
        Ok(found.keys)
    }
}

fn path() -> RepositoryPath {
    RepositoryPath {
        owner: "acme".into(),
        name: "widgets".into(),
    }
}

fn acme() -> Namespace {
    Namespace {
        kind: NamespaceKind::Organization,
        login: "acme".into(),
    }
}

fn key(id: u64, updated_at: &str) -> ObjectKey {
    ObjectKey {
        key: id.to_string(),
        updated_at: Some(updated_at.parse().unwrap()),
        number: None,
    }
}

fn numbered(number: u64, key: ObjectKey) -> ObjectKey {
    ObjectKey {
        number: Some(number),
        ..key
    }
}

#[tokio::test]
async fn the_reconciliation_pass_lists_each_issue_with_its_stamp_its_number_and_its_relations() {
    let world = World::new();
    let ids = world.issue_ids();
    let at = |number| ("acme", "widgets", number);
    world.forge.relate(RelationKind::Blocks, at(1), at(2));
    world.forge.set_issue_unreadable("acme", "widgets", 3, true);

    let found = world.reconciling().await;
    assert_eq!(
        found.keys,
        [
            numbered(1, key(ids[0], "2026-12-01T10:01:00Z")),
            numbered(2, key(ids[1], "2026-12-01T10:02:00Z")),
            numbered(3, key(ids[2], "2026-12-01T10:03:00Z")),
        ]
    );
    let issue = |index: usize| world.origin(ObjectKind::Issue, ids[index]);
    let related: Vec<_> = found
        .relations
        .iter()
        .map(|read| (read.issue.clone(), read.relations.len()))
        .collect();
    assert_eq!(related, [(issue(0), 0), (issue(1), 1)]);
    let blocks = &found.relations[1].relations[0];
    assert_eq!(
        (blocks.kind, &blocks.from, &blocks.to),
        (RelationKind::Blocks, &issue(0), &issue(1))
    );
    assert_eq!(found.incomplete.len(), 1);
    assert_eq!(found.incomplete[0].origin, issue(2));
    assert_eq!(found.incomplete[0].fields, ["relations"]);
}

#[tokio::test]
async fn a_replica_s_objects_are_listed_by_key_with_their_stamps() {
    let world = World::new();
    let ids = world.issue_ids();
    world.minute();
    let label = world
        .forge
        .create_label("acme", "widgets", "bug", "#d73a4a");
    let milestone = world.forge.create_milestone("acme", "widgets", "v1.0");
    let comment = world
        .forge
        .comment("acme", "widgets", 1, "ada", "SENTINEL-COMMENT");
    let stamp = "2026-12-01T10:04:00Z";
    for (kind, id) in [
        (ObjectKind::Label, label),
        (ObjectKind::Milestone, milestone),
        (ObjectKind::Comment, comment),
    ] {
        assert_eq!(world.held(kind).await, Ok(vec![key(id, stamp)]), "{kind}");
    }
    assert_eq!(world.held(ObjectKind::Release).await, Ok(vec![]));
    let issues = world.held(ObjectKind::Issue).await.unwrap();
    let issues: Vec<_> = issues.into_iter().map(|issue| issue.key).collect();
    let ids: Vec<_> = ids.iter().map(u64::to_string).collect();
    assert_eq!(issues, ids);
    let assets = world.held(ObjectKind::Asset).await;
    assert!(matches!(assets, Err(Outcome::Refused { .. })), "{assets:?}");
}

/// A forge whose listing of repositories lags shows no change of their issues: nothing but the
/// reconciliation pass finds it.
#[tokio::test]
async fn hidden_changes_of_issues_are_reported_by_no_sweep() {
    let world = World::new();
    let count = |count| Known {
        counts: vec![KnownCount {
            repository: world.forge.get("acme", "widgets").unwrap().id.to_string(),
            kind: ObjectKind::Issue,
            count,
        }],
        relations_due: Some(true),
        ..Known::default()
    };
    world.minute();
    let first = world.connector.detect(&acme(), None, &count(3)).await;
    let first = first.unwrap();
    world.minute();
    world.forge.hide_issue_changes("acme", "widgets", true);
    let at = |number| ("acme", "widgets", number);
    world.forge.relate(RelationKind::RelatesTo, at(1), at(2));
    world.forge.edit_issue("acme", "widgets", 1, |issue| {
        issue.title = "Renamed".into();
    });
    world.forge.delete_issue("acme", "widgets", 3);

    let detect = |known: Known| {
        let (connector, cursor) = (&world.connector, &first.cursor);
        async move {
            connector
                .detect(&acme(), Some(cursor), &known)
                .await
                .unwrap()
        }
    };
    let hidden = detect(count(3)).await;
    assert_eq!(hidden.changed, []);
    assert_eq!(hidden.repositories[0].issue_count, Some(3));
    assert_eq!(world.reconciling().await.keys.len(), 2);

    world.forge.hide_issue_changes("acme", "widgets", false);
    let shown = detect(count(3)).await;
    let mut kinds: Vec<_> = shown.changed.iter().map(|changed| changed.kind).collect();
    kinds.sort();
    assert_eq!(kinds, [ObjectKind::Issue, ObjectKind::Relation]);
}

/// Like Forgejo, the forge lists full objects unless a test says it lists keys only, like
/// GitHub.
#[tokio::test]
async fn the_probe_says_whether_keys_are_listed_alone() {
    let world = World::new();
    for keys_only in [false, true] {
        world.forge.set_keys_only(keys_only);
        let probe = world.connector.probe(&acme()).await.unwrap();
        assert_eq!(probe.keys_only, Some(keys_only));
    }
}
