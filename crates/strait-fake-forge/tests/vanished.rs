// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! A repository the sweep no longer finds, read where it is now (ENG-63), and a replica's
//! delete, which only an owner of its namespace may ask for (CLI-22).

use std::sync::Arc;

use strait_fake_forge::{FakeForge, Forge};
use strait_sdk::model::{ObjectKind, Origin, Snapshot, Visibility};
use strait_sdk::protocol::{
    Action, Outcome, Read, ReadObject, ReplicaKey, ReplicaObject, ReplicaRepository,
    RepositoryPath, WriteItem,
};
use strait_sdk::testing::start;
use strait_sdk::{Connector, ConnectorContext};

const ADA_TOKEN: &str = "fake-SENTINEL-ada-token";
const BOT_TOKEN: &str = "fake-SENTINEL-bot-token";

/// A forge with the organizations `acme`, owned by `strait-bot`, and `elsewhere`, the user
/// `ada`, a member of neither, and acme's `widgets`.
struct World {
    _dir: tempfile::TempDir,
    forge: Forge,
}

impl World {
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let forge = Forge::new(dir.path(), || jiff::Timestamp::UNIX_EPOCH);
        forge.organization("acme");
        forge.organization("elsewhere");
        forge.user("ada", ADA_TOKEN);
        forge.user("strait-bot", BOT_TOKEN);
        forge.set_owner("acme", "strait-bot", true);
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

    fn id(&self, owner: &str, name: &str) -> String {
        self.forge.get(owner, name).unwrap().id.to_string()
    }
}

/// The source read of a repository by its id and the path the state last knew.
fn read(key: &str, owner: &str, name: &str) -> Read {
    Read {
        comments: None,
        origin: Origin {
            instance: "fake".into(),
            kind: ObjectKind::Repository,
            key: key.into(),
        },
        repository: None,
        path: RepositoryPath {
            owner: owner.into(),
            name: name.into(),
        },
        number: None,
        parent: None,
    }
}

/// Where a read found the repository, by owner and name.
fn found(read: Result<ReadObject, Outcome>) -> Result<(String, String), Outcome> {
    match read?.snapshot {
        Snapshot::Repository(repository) => Ok((repository.owner, repository.name)),
        other => panic!("a repository read answered {other:?}"),
    }
}

#[tokio::test]
async fn a_transferred_repository_is_read_at_its_new_owner_through_the_redirect() {
    let world = World::new();
    let id = world.id("acme", "widgets");
    world.forge.transfer("acme", "widgets", "elsewhere");
    let connector = world.connector(ADA_TOKEN);
    assert_eq!(
        found(connector.read(read(&id, "acme", "widgets")).await),
        Ok(("elsewhere".into(), "widgets".into()))
    );
    // The old path answered a redirect to the repository's id, which was followed.
    let paths: Vec<String> = world
        .forge
        .requests()
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert_eq!(
        paths,
        [
            "/api/repositories/acme/widgets".to_string(),
            format!("/api/repository-ids/{id}"),
        ]
    );
}

#[tokio::test]
async fn a_path_another_repository_took_is_looked_past_by_id() {
    let world = World::new();
    let id = world.id("acme", "widgets");
    world.forge.transfer("acme", "widgets", "elsewhere");
    // A repository created at the old path ends its redirect.
    world.forge.repository("acme", "widgets");
    let connector = world.connector(ADA_TOKEN);
    assert_eq!(
        found(connector.read(read(&id, "acme", "widgets")).await),
        Ok(("elsewhere".into(), "widgets".into()))
    );
}

#[tokio::test]
async fn a_deleted_repository_is_not_found_and_a_restored_one_keeps_its_id() {
    let world = World::new();
    let id = world.id("acme", "widgets");
    world.forge.delete("acme", "widgets");
    let connector = world.connector(ADA_TOKEN);
    // Its namespace reads: the repository is gone, or out of the token's reach.
    assert_eq!(
        found(connector.read(read(&id, "acme", "widgets")).await),
        Err(Outcome::NotFound)
    );
    world.forge.restore("acme", "widgets");
    assert_eq!(world.id("acme", "widgets"), id);
    assert_eq!(
        found(connector.read(read(&id, "acme", "widgets")).await),
        Ok(("acme".into(), "widgets".into()))
    );
}

#[tokio::test]
async fn a_repository_whose_namespace_cant_be_read_either_has_no_access() {
    let world = World::new();
    let id = world.id("acme", "widgets");
    world.forge.set_access("acme", "widgets", false);
    let connector = world.connector(ADA_TOKEN);
    assert_eq!(
        found(connector.read(read(&id, "acme", "widgets")).await),
        Err(Outcome::NoAccess)
    );
    // A namespace that doesn't read is no deletion either.
    world.forge.set_access("acme", "widgets", true);
    world.forge.delete("acme", "widgets");
    assert_eq!(
        found(connector.read(read(&id, "gone", "widgets")).await),
        Err(Outcome::NoAccess)
    );
}

/// The delete of the replica `key`, last known at `acme/widgets`.
fn delete(key: &str) -> WriteItem {
    WriteItem {
        action: Action::Delete,
        replica: Some(ReplicaKey {
            key: key.into(),
            path: RepositoryPath {
                owner: "acme".into(),
                name: "widgets".into(),
            },
        }),
        copy: None,
        parent: None,
        object: ReplicaObject::Repository(ReplicaRepository {
            path: None,
            namespace: None,
            name: "widgets".into(),
            visibility: Visibility::Private,
            archived: None,
            object_format: None,
            default_branch: None,
            features_off: None,
            description: None,
            topics: Vec::new(),
        }),
        mask: Vec::new(),
    }
}

#[tokio::test]
async fn a_replica_is_deleted_by_its_key_and_only_by_an_owner() {
    let world = World::new();
    let key = world.id("acme", "widgets");
    // Renamed since: the delete finds it by its key.
    world.forge.rename("acme", "widgets", "gizmos");
    let refused = world.connector(ADA_TOKEN).write(vec![delete(&key)]).await;
    assert!(
        matches!(refused[..], [Err(Outcome::Refused { .. })]),
        "{refused:?}"
    );
    assert!(world.forge.get("acme", "gizmos").is_some());

    let owner = world.connector(BOT_TOKEN);
    let deleted = owner.write(vec![delete(&key)]).await;
    let [Ok(written)] = &deleted[..] else {
        panic!("{deleted:?}");
    };
    assert_eq!(written.key.path.name, "gizmos");
    assert!(world.forge.get("acme", "gizmos").is_none());
    // Gone already.
    let again = owner.write(vec![delete(&key)]).await;
    assert!(matches!(again[..], [Err(Outcome::NotFound)]), "{again:?}");
}
