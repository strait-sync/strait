// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Labels and milestones through the example connector, in process: detected by their
//! count and newest update, listed whole, written by their copies' ids, and carried
//! natively by issues.

use std::sync::{Arc, Mutex};

use jiff::Timestamp;
use jiff::civil::Date;
use strait_fake_forge::{FakeForge, Forge};
use strait_sdk::model::{MilestoneState, ObjectKind, Origin, Snapshot};
use strait_sdk::protocol::{
    Action, Carrier, CarrierKind, Carriers, CopyKey, Cursor, KindFields, Known, List, Namespace,
    NamespaceKind, Outcome, ReadCopy, ReplicaIssue, ReplicaKey, ReplicaLabel, ReplicaMilestone,
    ReplicaObject, RepositoryPath, WriteItem,
};
use strait_sdk::testing::start;
use strait_sdk::{Connector, ConnectorContext};

const ADA_TOKEN: &str = "fake-SENTINEL-ada-token";

struct World {
    _dir: tempfile::TempDir,
    forge: Forge,
    time: Arc<Mutex<Timestamp>>,
}

impl World {
    /// A forge with the organization `acme`, the user `ada` and acme's `widgets`.
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let time = Arc::new(Mutex::new(Timestamp::UNIX_EPOCH));
        let clock = time.clone();
        let forge = Forge::new(dir.path(), move || *clock.lock().unwrap());
        forge.organization("acme");
        forge.user("ada", ADA_TOKEN);
        forge.repository("acme", "widgets");
        World {
            _dir: dir,
            forge,
            time,
        }
    }

    fn set_time(&self, to: &str) {
        *self.time.lock().unwrap() = to.parse().unwrap();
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
                transport: self.forge.transport(ADA_TOKEN),
            },
        )
    }

    fn widgets(&self) -> Origin {
        Origin {
            instance: "fake".into(),
            kind: ObjectKind::Repository,
            key: self.forge.get("acme", "widgets").unwrap().id.to_string(),
        }
    }

    fn list(&self, kind: ObjectKind) -> List {
        List {
            kind,
            repository: self.widgets(),
            path: path(),
            cursor: None,
            issues: Vec::new(),
        }
    }

    fn replica(&self) -> ReplicaKey {
        ReplicaKey {
            key: self.forge.get("acme", "widgets").unwrap().id.to_string(),
            path: path(),
        }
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

fn mask(fields: &[&str]) -> Vec<String> {
    fields.iter().map(|field| field.to_string()).collect()
}

#[tokio::test]
async fn the_probe_declares_label_and_milestone_fields_and_closed_at_degraded() {
    let world = World::new();
    let probe = world.connector().probe(&acme()).await.unwrap();
    let fields = |kind| {
        probe
            .readable
            .iter()
            .find(|readable| readable.kind == kind)
            .map(|readable| readable.fields.clone())
            .unwrap()
    };
    assert_eq!(fields(ObjectKind::Label), ["name", "color", "description"]);
    assert!(fields(ObjectKind::Milestone).contains(&"due".to_string()));
    assert!(fields(ObjectKind::Issue).contains(&"labels".to_string()));
    assert!(probe.degraded.contains(&KindFields {
        kind: ObjectKind::Milestone,
        fields: vec!["closed_at".into()],
    }));
}

#[tokio::test]
async fn labels_and_milestones_are_flagged_by_their_count_and_newest_update() {
    let world = World::new();
    let connector = world.connector();
    let flagged = |detection: &strait_sdk::protocol::Detection| -> Vec<ObjectKind> {
        detection
            .changed
            .iter()
            .map(|changed| changed.kind)
            .collect()
    };
    world.set_time("2026-12-01T10:00:00Z");
    let first = connector
        .detect(&acme(), None, &Known::default())
        .await
        .unwrap();
    assert!(first.changed.is_empty());

    world.set_time("2026-12-01T11:00:00Z");
    let bug = world
        .forge
        .create_label("acme", "widgets", "bug", "#d73a4a");
    let v1 = world.forge.create_milestone("acme", "widgets", "v1.0");
    world.set_time("2026-12-01T12:00:00Z");
    let created = connector
        .detect(&acme(), Some(&first.cursor), &Known::default())
        .await
        .unwrap();
    assert_eq!(
        flagged(&created),
        [ObjectKind::Label, ObjectKind::Milestone]
    );

    world.set_time("2026-12-01T13:00:00Z");
    let quiet = connector
        .detect(&acme(), Some(&created.cursor), &Known::default())
        .await
        .unwrap();
    assert!(quiet.changed.is_empty(), "{:?}", quiet.changed);

    world.set_time("2026-12-01T14:00:00Z");
    world.forge.edit_label("acme", "widgets", bug, |label| {
        label.color = "#000000".into()
    });
    world.forge.delete_milestone("acme", "widgets", v1);
    world.set_time("2026-12-01T15:00:00Z");
    let changed = connector
        .detect(&acme(), Some(&quiet.cursor), &Known::default())
        .await
        .unwrap();
    assert_eq!(
        flagged(&changed),
        [ObjectKind::Label, ObjectKind::Milestone]
    );
}

/// As on GitHub, an edit to a label past a repository's first 100 is flagged by the collection
/// listing alone, when the engine has one due: one made in the second of the last listing is
/// flagged by the next.
#[tokio::test]
async fn a_label_past_the_first_100_is_flagged_by_the_listing_alone() {
    let world = World::new();
    let connector = world.connector();
    let labels: Vec<u64> = (1..=101)
        .map(|n| {
            let name = format!("label-{n:03}");
            world
                .forge
                .create_label("acme", "widgets", &name, "#d73a4a")
        })
        .collect();
    let recolour = |label: u64, color: &str| {
        world
            .forge
            .edit_label("acme", "widgets", label, |label| label.color = color.into())
    };
    let detect = async |cursor: Option<&Cursor>, listing: bool| {
        let known = Known {
            collections_due: Some(listing),
            ..Known::default()
        };
        let found = connector.detect(&acme(), cursor, &known).await.unwrap();
        let kinds: Vec<ObjectKind> = found.changed.iter().map(|changed| changed.kind).collect();
        (kinds, found.cursor)
    };
    world.set_time("2026-12-01T10:00:00Z");
    let (flagged, cursor) = detect(None, true).await;
    assert_eq!(flagged, [ObjectKind::Label]);

    recolour(labels[100], "#000000");
    world.set_time("2026-12-01T10:05:00Z");
    let (flagged, cursor) = detect(Some(&cursor), false).await;
    assert_eq!(flagged, []);
    world.set_time("2026-12-01T11:00:00Z");
    let (flagged, cursor) = detect(Some(&cursor), true).await;
    assert_eq!(flagged, [ObjectKind::Label]);

    world.set_time("2026-12-01T12:00:00Z");
    let (flagged, cursor) = detect(Some(&cursor), true).await;
    assert_eq!(flagged, []);

    world.set_time("2026-12-01T12:01:00Z");
    recolour(labels[99], "#000000");
    world.set_time("2026-12-01T12:05:00Z");
    let (flagged, _) = detect(Some(&cursor), false).await;
    assert_eq!(flagged, [ObjectKind::Label]);
}

#[tokio::test]
async fn labels_and_milestones_are_listed_whole_and_issues_carry_them() {
    let world = World::new();
    world.set_time("2026-12-01T10:00:00Z");
    let bug = world
        .forge
        .create_label("acme", "widgets", "bug", "#d73a4a");
    let v1 = world.forge.create_milestone("acme", "widgets", "v1.0");
    world
        .forge
        .edit_milestone("acme", "widgets", v1, |milestone| {
            milestone.due = Some(Date::constant(2026, 12, 24));
        });
    let number = world
        .forge
        .open_issue("acme", "widgets", "ada", "Widgets break", None);
    world.forge.edit_issue("acme", "widgets", number, |issue| {
        issue.labels = vec![bug];
        issue.milestone = Some(v1);
    });
    let connector = world.connector();

    let labels = connector.list(world.list(ObjectKind::Label)).await.unwrap();
    let [Snapshot::Label(label)] = &labels.snapshots[..] else {
        panic!("{:?}", labels.snapshots);
    };
    assert_eq!(
        (label.name.as_str(), label.color.as_str()),
        ("bug", "#d73a4a")
    );
    assert_eq!(label.origin.key, bug.to_string());

    let milestones = connector
        .list(world.list(ObjectKind::Milestone))
        .await
        .unwrap();
    let [Snapshot::Milestone(milestone)] = &milestones.snapshots[..] else {
        panic!("{:?}", milestones.snapshots);
    };
    assert_eq!(milestone.number, 1);
    assert_eq!(milestone.due, Some(Date::constant(2026, 12, 24)));

    let issues = connector.list(world.list(ObjectKind::Issue)).await.unwrap();
    let Snapshot::Issue(issue) = &issues.snapshots[0] else {
        panic!("an issue first");
    };
    assert_eq!(issue.labels, std::slice::from_ref(&label.origin));
    let reference = issue.milestone.as_ref().unwrap();
    assert_eq!(reference.origin, milestone.origin);
    assert_eq!(reference.title, "v1.0");
}

#[tokio::test]
async fn labels_and_milestones_are_written_by_id_and_issues_carry_them_natively() {
    let world = World::new();
    world.set_time("2026-12-01T10:00:00Z");
    let connector = world.connector();
    let write = |object, copy: Option<CopyKey>, mask| WriteItem {
        action: if copy.is_some() {
            Action::Update
        } else {
            Action::Create
        },
        replica: Some(world.replica()),
        copy,
        parent: None,
        object,
        mask,
    };
    let label = ReplicaLabel {
        name: "area/ui".into(),
        color: "#c5def5".into(),
        description: String::new(),
    };
    let label_written = connector
        .write(vec![write(
            ReplicaObject::Label(label.clone()),
            None,
            mask(&["name", "color", "description"]),
        )])
        .await
        .remove(0)
        .unwrap();
    let label_copy = label_written.copy.unwrap();
    assert!(label_written.degraded.is_empty());

    let milestone = ReplicaMilestone {
        title: "v1.0".into(),
        description: String::new(),
        state: MilestoneState::Closed,
        due: Some(Date::constant(2026, 12, 24)),
    };
    let milestone_mask = mask(&["title", "description", "state", "due"]);
    let milestone_written = connector
        .write(vec![write(
            ReplicaObject::Milestone(milestone.clone()),
            None,
            milestone_mask.clone(),
        )])
        .await
        .remove(0)
        .unwrap();
    let milestone_copy = milestone_written.copy.unwrap();
    // Closed by the forge's clock, never a date Strait gave.
    let stored = &world.forge.milestones("acme", "widgets")[0];
    assert_eq!(
        stored.closed_at,
        Some("2026-12-01T10:00:00Z".parse().unwrap())
    );

    // A cleared due date clears it.
    let cleared = ReplicaMilestone {
        due: None,
        ..milestone.clone()
    };
    connector
        .write(vec![write(
            ReplicaObject::Milestone(cleared.clone()),
            Some(milestone_copy.clone()),
            milestone_mask,
        )])
        .await
        .remove(0)
        .unwrap();
    let read = connector
        .read_copy(ReadCopy {
            kind: ObjectKind::Milestone,
            replica: world.replica(),
            copy: Some(milestone_copy.clone()),
            parent: None,
        })
        .await;
    assert_eq!(read, Ok(ReplicaObject::Milestone(cleared)));

    let issue = ReplicaIssue {
        labels: vec![label_copy.key.clone()],
        milestone: Some(milestone_copy.key.clone()),
        title: "Widgets break".into(),
        body: String::new(),
        state: strait_sdk::model::IssueState::Open,
        locked: false,
        lock_reason: None,
        number: None,
        created_at: None,
    };
    let issue_mask = mask(&["title", "body", "state", "labels", "milestone"]);
    let written = connector
        .write(vec![write(
            ReplicaObject::Issue(issue.clone()),
            None,
            issue_mask.clone(),
        )])
        .await
        .remove(0)
        .unwrap();
    assert!(written.degraded.is_empty(), "{:?}", written.degraded);
    let stored = &world.forge.issues("acme", "widgets")[0];
    assert_eq!(stored.labels, [label_copy.key.parse::<u64>().unwrap()]);
    assert_eq!(stored.milestone, Some(milestone_copy.key.parse().unwrap()));

    // Cleared by an update: no labels, no milestone.
    let bare = ReplicaIssue {
        labels: Vec::new(),
        milestone: None,
        ..issue
    };
    connector
        .write(vec![write(
            ReplicaObject::Issue(bare),
            written.copy,
            issue_mask,
        )])
        .await
        .remove(0)
        .unwrap();
    let stored = &world.forge.issues("acme", "widgets")[0];
    assert!(stored.labels.is_empty());
    assert_eq!(stored.milestone, None);
}

/// What carries a label or a milestone is listed whatever its state, the change requests with
/// the issues, and nothing else of the repository.
#[tokio::test]
async fn what_carries_a_label_or_a_milestone_is_listed_in_every_state() {
    let world = World::new();
    let forge = &world.forge;
    let bug = forge.create_label("acme", "widgets", "bug", "#d73a4a");
    let v1 = forge.create_milestone("acme", "widgets", "v1.0");
    let open = |title| forge.open_issue("acme", "widgets", "ada", title, None);
    let (bare, labelled, closed) = (open("Bare"), open("Labelled"), open("Closed"));
    forge.edit_issue("acme", "widgets", labelled, |issue| {
        issue.labels = vec![bug]
    });
    forge.edit_issue("acme", "widgets", closed, |issue| {
        issue.state = strait_sdk::model::IssueState::Closed;
        (issue.labels, issue.milestone) = (vec![bug], Some(v1));
    });
    let merged = forge.open_change_request("acme", "widgets", |change| {
        (change.labels, change.milestone) = (vec![bug], Some(v1));
        change.open = false;
    });
    forge.open_change_request("acme", "widgets", |_| {});

    let connector = world.connector();
    let carriers = async |kind, key: u64| {
        let copy = CopyKey {
            key: key.to_string(),
            number: None,
        };
        let replica = world.replica();
        let asked = Carriers {
            kind,
            replica,
            copy,
        };
        let found = connector.carriers(asked).await?;
        let mut found: Vec<_> = found.carriers.into_iter().map(numbered).collect();
        found.sort();
        Ok(found)
    };
    let (issue, change) = (CarrierKind::Issue, CarrierKind::ChangeRequest);
    assert_eq!(
        carriers(ObjectKind::Label, bug).await,
        Ok(vec![(issue, labelled), (issue, closed), (change, merged)])
    );
    assert_eq!(
        carriers(ObjectKind::Milestone, v1).await,
        Ok(vec![(issue, closed), (change, merged)])
    );
    assert!(bare < labelled);
    assert_eq!(
        carriers(ObjectKind::Label, 9999).await,
        Err(Outcome::NotFound)
    );
    let issues = carriers(ObjectKind::Issue, 1).await;
    assert!(issues.is_err_and(|outcome| outcome != Outcome::NotFound));
}

fn numbered(carrier: Carrier) -> (CarrierKind, u64) {
    (carrier.kind, carrier.object.number.unwrap())
}

/// A label or a milestone deleted by its copy's key leaves what carried it without it, and one
/// already gone is `not_found`.
#[tokio::test]
async fn a_label_or_a_milestone_deleted_leaves_what_carried_it() {
    let world = World::new();
    let forge = &world.forge;
    let bug = forge.create_label("acme", "widgets", "bug", "#d73a4a");
    let v1 = forge.create_milestone("acme", "widgets", "v1.0");
    let number = forge.open_issue("acme", "widgets", "ada", "Labelled", None);
    forge.edit_issue("acme", "widgets", number, |issue| {
        (issue.labels, issue.milestone) = (vec![bug], Some(v1));
    });
    let connector = world.connector();
    let label = ReplicaObject::Label(ReplicaLabel {
        name: String::new(),
        color: String::new(),
        description: String::new(),
    });
    let milestone = ReplicaObject::Milestone(ReplicaMilestone {
        title: String::new(),
        description: String::new(),
        state: MilestoneState::Open,
        due: None,
    });
    for (object, key) in [(label, bug), (milestone, v1)] {
        let delete = WriteItem {
            action: Action::Delete,
            replica: Some(world.replica()),
            copy: Some(CopyKey {
                key: key.to_string(),
                number: None,
            }),
            parent: None,
            object,
            mask: Vec::new(),
        };
        let deleted = connector.write(vec![delete.clone()]).await.remove(0);
        assert_eq!(deleted.unwrap().copy, None);
        let again = connector.write(vec![delete]).await.remove(0);
        assert_eq!(again, Err(Outcome::NotFound));
    }
    assert!(forge.labels("acme", "widgets").is_empty());
    assert!(forge.milestones("acme", "widgets").is_empty());
    let issue = &forge.issues("acme", "widgets")[0];
    assert_eq!((issue.labels.len(), issue.milestone), (0, None));
}
