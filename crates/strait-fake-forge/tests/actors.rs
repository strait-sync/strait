// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! `actors` through the example connector, in process: accounts renamed, deleted and suspended,
//! what the objects they wrote credit then, and a forge asked for one account at a time.

use std::sync::Arc;

use jiff::Timestamp;
use strait_fake_forge::{FakeForge, Forge};
use strait_sdk::model::{Actor, ActorKind, Issue, ObjectKind, Origin, Snapshot};
use strait_sdk::protocol::{
    Actors, ActorsFound, CheckedActor, Cursor, List, Outcome, Pass, RepositoryPath,
};
use strait_sdk::testing::start;
use strait_sdk::{Connector, ConnectorContext};

struct World {
    _dir: tempfile::TempDir,
    forge: Forge,
    connector: Arc<dyn Connector>,
    ada: u64,
    bob: u64,
}

impl World {
    /// Acme's `widgets`, with an issue by `ada` and one by `bob`.
    fn new() -> World {
        let now: Timestamp = "2026-12-01T10:00:00Z".parse().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let forge = Forge::new(dir.path(), move || now);
        let connector = start(
            FakeForge::new,
            ConnectorContext {
                instance: "fake".into(),
                url: forge.url().clone(),
                credential: "test".into(),
                credential_kind: "token".into(),
                engine: Default::default(),
                transport: forge.transport("fake-SENTINEL-ada-token"),
            },
        );
        forge.organization("acme");
        let ada = forge.user("ada", "fake-SENTINEL-ada-token");
        let bob = forge.user("bob", "fake-SENTINEL-bob-token");
        forge.repository("acme", "widgets");
        forge.open_issue("acme", "widgets", "ada", "By ada", None);
        forge.open_issue("acme", "widgets", "bob", "By bob", None);
        World {
            _dir: dir,
            forge,
            connector,
            ada,
            bob,
        }
    }

    async fn check(&self, ids: &[u64], cursor: Option<Cursor>) -> Result<ActorsFound, Outcome> {
        let (ids, afresh) = (ids.to_vec(), Vec::new());
        let asked = Actors {
            ids,
            afresh,
            cursor,
        };
        self.connector.actors(asked).await
    }

    async fn issues(&self) -> Vec<Issue> {
        let widgets = self.forge.get("acme", "widgets").unwrap().id;
        let listed = self
            .connector
            .list(List {
                kind: ObjectKind::Issue,
                repository: Origin {
                    instance: "fake".into(),
                    kind: ObjectKind::Repository,
                    key: widgets.to_string(),
                },
                path: RepositoryPath {
                    owner: "acme".into(),
                    name: "widgets".into(),
                },
                cursor: None,
                issues: Vec::new(),
            })
            .await
            .unwrap();
        let snapshots = listed.snapshots.into_iter();
        snapshots
            .filter_map(|snapshot| match snapshot {
                Snapshot::Issue(issue) => Some(issue),
                _ => None,
            })
            .collect()
    }

    /// Every API request made so far, by path.
    fn requests(&self) -> Vec<String> {
        let requests = self.forge.requests().into_iter();
        requests.map(|request| request.path).collect()
    }
}

/// Who a checked Actor is, or none for one that is gone.
fn told(found: &ActorsFound) -> Vec<(u64, Option<&str>)> {
    fn tell(checked: &CheckedActor) -> (u64, Option<&str>) {
        match checked {
            CheckedActor::Found { actor } => (actor.id, Some(actor.login.as_str())),
            CheckedActor::Deleted { id } => (*id, None),
            other => panic!("an account the forge has, or hasn't: {other:?}"),
        }
    }
    found.actors.iter().map(tell).collect()
}

#[tokio::test]
async fn a_renamed_account_and_a_deleted_one_are_found_by_their_ids() {
    let world = World::new();

    let before = world.check(&[world.ada, world.bob], None).await.unwrap();
    assert_eq!(
        told(&before),
        [(world.ada, Some("ada")), (world.bob, Some("bob"))]
    );
    assert_eq!((before.more, before.one_by_one), (None, None));

    world.forge.rename_user("ada", "ada-lovelace");
    world.forge.delete_user("bob");
    let after = world
        .check(&[world.ada, world.bob], Some(before.cursor))
        .await
        .unwrap();
    assert_eq!(
        told(&after),
        [(world.ada, Some("ada-lovelace")), (world.bob, None)]
    );

    // What they wrote says the same: the renamed account's new login, and the shared `ghost`.
    let authors: Vec<Actor> = world.issues().await.into_iter().map(|i| i.author).collect();
    assert_eq!(
        (authors[0].id, authors[0].login.as_str(), authors[0].kind),
        (world.ada, "ada-lovelace", ActorKind::User)
    );
    assert_eq!(
        (authors[1].login.as_str(), authors[1].kind),
        ("ghost", ActorKind::Ghost)
    );
    assert_ne!(authors[1].id, world.bob);
}

#[tokio::test]
async fn a_suspended_account_isnt_found_and_its_issues_still_credit_it() {
    let world = World::new();
    world.forge.suspend_user("bob");

    let found = world.check(&[world.bob], None).await.unwrap();

    assert_eq!(told(&found), [(world.bob, None)]);
    let issues = world.issues().await;
    assert_eq!(
        (issues[1].author.id, issues[1].author.login.as_str()),
        (world.bob, "bob")
    );
}

#[tokio::test]
async fn accounts_are_asked_for_a_hundred_at_a_time() {
    let world = World::new();
    let ids: Vec<u64> = (1001..=1101).collect();

    let first = world.check(&ids, None).await.unwrap();
    assert_eq!((first.actors.len(), first.more), (100, Some(true)));
    let second = world.check(&ids, Some(first.cursor)).await.unwrap();
    assert_eq!((told(&second), second.more), (vec![(1101, None)], None));
    assert_eq!(world.requests().len(), 2);

    // The next check starts over.
    let next = world.check(&ids, Some(second.cursor)).await.unwrap();
    assert_eq!((next.actors.len(), next.more), (100, Some(true)));
}

#[tokio::test]
async fn a_forge_that_lists_no_accounts_is_asked_for_each_one() {
    let world = World::new();
    world.forge.list_users(false);

    let found = world.check(&[world.ada, world.bob], None).await.unwrap();

    assert_eq!(
        told(&found),
        [(world.ada, Some("ada")), (world.bob, Some("bob"))]
    );
    assert_eq!((found.more, found.one_by_one), (None, Some(true)));
    let each = [world.ada, world.bob].map(|id| format!("/api/users/{id}"));
    assert_eq!(world.requests()[1..], each);

    // And no longer asked for its list, which its estimate knows.
    let again = world
        .check(&[world.ada, world.bob], Some(found.cursor.clone()))
        .await
        .unwrap();
    assert_eq!(again.one_by_one, Some(true));
    let since = each.map(|path| format!("{path}?since=2026-12-01T10%3A00%3A00Z"));
    assert_eq!(world.requests()[3..], since);
    // An account that didn't change since the last whole check is told so, unless it is asked
    // for afresh.
    let unchanged = |id| CheckedActor::Unchanged { id };
    assert_eq!(again.actors, [unchanged(world.ada), unchanged(world.bob)]);
    let afresh = Actors {
        ids: vec![world.ada, world.bob],
        afresh: vec![world.bob],
        cursor: Some(again.cursor),
    };
    let afresh = world.connector.actors(afresh).await.unwrap();
    assert_eq!(
        afresh.actors,
        [unchanged(world.ada), found.actors[1].clone()]
    );
    let estimate = |cursor| {
        world
            .connector
            .estimate(Pass::Actors { known: 101, cursor })
    };
    assert_eq!(estimate(None).await.unwrap().costs[0].cost, 1);
    assert_eq!(
        estimate(Some(found.cursor)).await.unwrap().costs[0].cost,
        100
    );
}

#[tokio::test]
async fn an_issue_credits_its_assignees_and_who_closed_it() {
    let world = World::new();
    let (ada, bob) = (world.forge.who("ada"), world.forge.who("bob"));
    world.forge.edit_issue("acme", "widgets", 1, |issue| {
        issue.assignees = vec![bob.clone(), ada];
        issue.closed_by = Some(bob);
    });
    world.forge.delete_user("bob");

    let issue = world.issues().await.remove(0);

    let assigned: Vec<_> = issue
        .assignees
        .iter()
        .map(|a| (&*a.login, a.kind))
        .collect();
    assert_eq!(
        assigned,
        [("ghost", ActorKind::Ghost), ("ada", ActorKind::User)]
    );
    // An open issue was closed by nobody, whatever the forge remembers.
    assert_eq!(issue.closed_by, None);
}
