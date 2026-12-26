// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Actor check, 100 Actors a query by the node ids derived from their numeric ids, and one
//! by one once GitHub disagrees with those (GH-25, GH-26, GH-A9), against answers recorded for
//! a user, an organization, a bot and a deleted account.

use serde_json::{Value, json};
use strait_sdk::model::{Actor, ActorKind, Origin};
use strait_sdk::protocol::{Actors, ActorsFound, CheckedActor, List, Pass};

use super::*;

const ACTORS: &str = include_str!("../../tests/fixtures/actors.json");
const OCTOCAT: &str = include_str!("../../tests/fixtures/user-octocat.json");
const ORGANIZATION: &str = include_str!("../../tests/fixtures/user-github.json");
const BOT: &str = include_str!("../../tests/fixtures/user-dependabot.json");
const GHOST: &str = include_str!("../../tests/fixtures/user-ghost.json");
const NO_USER: &str = include_str!("../../tests/fixtures/user-not-found.json");
const RELEASES: &str = include_str!("../../tests/fixtures/releases-page.json");

/// The recorded accounts' ids, and one no account has.
const RECORDED: [u64; 4] = [9919, 583231, 49699333, 3999999999];

fn found(id: u64, login: &str, page: &str, kind: ActorKind) -> CheckedActor {
    CheckedActor::Found {
        actor: Actor {
            instance: "gh".into(),
            id,
            login: login.into(),
            url: format!("https://github.com/{page}"),
            kind,
        },
    }
}

/// The recorded query's Actors: `octocat` goes by `login` now.
fn all_found(login: &str) -> [CheckedActor; 4] {
    [
        found(9919, "github", "github", ActorKind::User),
        found(583231, login, "octocat", ActorKind::User),
        found(
            49699333,
            "dependabot[bot]",
            "apps/dependabot",
            ActorKind::Bot,
        ),
        CheckedActor::Deleted { id: 3999999999 },
    ]
}

fn of(ids: &[u64], cursor: Option<Cursor>) -> Actors {
    Actors {
        ids: ids.to_vec(),
        afresh: Vec::new(),
        cursor,
    }
}

fn no_user() -> Response<Bytes> {
    let mut response = ok(NO_USER);
    *response.status_mut() = StatusCode::NOT_FOUND;
    response
}

/// GitHub's answer to a conditional request for an account that didn't change.
fn unchanged() -> Response<Bytes> {
    let mut response = ok("");
    *response.status_mut() = StatusCode::NOT_MODIFIED;
    response
}

/// The variables each request sent, or its path for one of REST's.
fn asked(replay: &Replay) -> Vec<Value> {
    let requests = replay.requests.lock().unwrap();
    let asked = requests.iter().map(|(request, bucket)| match bucket {
        Some(GRAPHQL) => {
            let body: Value = serde_json::from_slice(request.body()).unwrap();
            body["variables"]["ids"].clone()
        }
        _ => json!(request.uri().path()),
    });
    asked.collect()
}

async fn checked(replay: &Replay, arguments: Actors) -> ActorsFound {
    let github = connector(replay, "https://github.com");
    github.actors(arguments).await.unwrap()
}

/// GH-25, GH-A9: the ids derived are those GitHub gave a user, an organization and a bot, and
/// a deleted account hides none of the others.
#[tokio::test]
async fn a_batch_answers_every_actor_with_a_deleted_one_among_them() {
    let replay = Replay::new([ok(ACTORS), ok(BOT), no_user()]);
    let answer = checked(&replay, of(&RECORDED, None)).await;
    assert_eq!(answer.actors, all_found("octocat"));
    assert_eq!((answer.more, answer.one_by_one), (None, None));
    assert_eq!(
        asked(&replay),
        [
            // `U_` stands for any of them, so what follows it is what GitHub's own ids hold.
            json!(["U_kgDNJr8", "U_kgDOAAjmPw", "U_kgDOAvZaBQ", "U_kgDO7msn_w"]),
            // GraphQL gives a bot another name than the one its objects carry.
            json!("/user/49699333"),
            // No node: whether the account is gone is for the account itself to say.
            json!("/user/3999999999"),
        ]
    );
    for (_, _, _, headers) in replay.requests() {
        assert_eq!(headers["x-github-next-global-id"], "1");
    }
}

/// ENG-6: a check waits for every bucket it may spend, those of a bot and of an account that is
/// gone included, so its estimate names them all.
#[tokio::test]
async fn a_check_spends_no_bucket_its_estimate_leaves_out() {
    let replay = Replay::new([ok(ACTORS), ok(BOT), no_user()]);
    let pass = Pass::Actors {
        known: RECORDED.len() as u64,
        cursor: None,
    };
    let github = connector(&replay, "https://github.com");
    let estimate = github.estimate(pass).await.unwrap();
    github.actors(of(&RECORDED, None)).await.unwrap();

    let requests = replay.requests();
    let sent = |bucket: Bucket| {
        requests
            .iter()
            .filter(|sent| sent.2 == Some(bucket))
            .count()
    };
    assert_eq!((sent(GRAPHQL), sent(REST)), (1, 2));
    for bucket in [GRAPHQL, REST] {
        let mut costs = estimate.costs.iter();
        let cost = costs.find(|cost| cost.bucket == bucket.0);
        assert!(
            cost.is_some_and(|cost| cost.cost >= sent(bucket) as u64),
            "{estimate:?}"
        );
    }
}

/// GH-26: compared whenever an Actor is read, so on each recorded account.
#[tokio::test]
async fn the_id_derived_for_each_recorded_account_is_the_one_github_returned() {
    for (id, user) in [
        (583231, OCTOCAT),
        (9919, ORGANIZATION),
        (49699333, BOT),
        (10137, GHOST),
    ] {
        // Not answered by the query, each is read by itself, with the `node_id` GitHub gives it.
        let none = json!({ "data": { "nodes": [null] } }).to_string();
        let replay = Replay::new([ok(&none), ok(user)]);
        let answer = checked(&replay, of(&[id], None)).await;
        assert_eq!(answer.one_by_one, None, "{id}");
        assert_eq!(answer.actors.len(), 1, "{id}");
        let returned: Value = serde_json::from_str(user).unwrap();
        let returned = returned["node_id"].as_str().unwrap().split_once('_');
        let derived = asked(&replay)[0][0].as_str().unwrap().to_string();
        assert_eq!(derived.strip_prefix("U_"), Some(returned.unwrap().1));
    }
}

#[tokio::test]
async fn a_changed_login_is_reported_with_the_actor() {
    let renamed = ACTORS.replace(r#""login": "octocat""#, r#""login": "monalisa""#);
    let replay = Replay::new([ok(&renamed), ok(BOT), no_user()]);
    let answer = checked(&replay, of(&RECORDED, None)).await;
    assert_eq!(answer.actors, all_found("monalisa"));
    assert!(!answer.cursor.0.contains("monalisa"), "no login (GH-41)");
}

/// GitHub answers a condition on a bot for free while it didn't change.
#[tokio::test]
async fn a_bot_is_read_again_only_once_it_changed_since_the_last_whole_check() {
    let replay = Replay::new([ok(ACTORS), ok(BOT), no_user()]);
    let first = checked(&replay, of(&RECORDED, None)).await;
    assert!(!replay.requests()[1].3.contains_key("if-modified-since"));

    let replay = Replay::new([ok(ACTORS), unchanged(), no_user()]);
    let second = checked(&replay, of(&RECORDED, Some(first.cursor))).await;
    assert_eq!(second.actors[2], CheckedActor::Unchanged { id: 49699333 });
    // From a minute before the last check started, by GitHub's clock.
    let condition = &replay.requests()[1].3["if-modified-since"];
    assert_eq!(condition, "Tue, 01 Dec 2026 07:59:00 GMT");
}

/// The last whole check didn't ask for them: what became of them before it counts too.
#[tokio::test]
async fn an_actor_asked_for_afresh_is_read_whatever_the_last_check_saw() {
    let replay = Replay::new([ok(ACTORS), ok(BOT), no_user()]);
    let first = checked(&replay, of(&RECORDED, None)).await;

    let replay = Replay::new([ok(ACTORS), ok(BOT), no_user()]);
    let afresh = Actors {
        afresh: vec![49699333],
        ..of(&RECORDED, Some(first.cursor))
    };
    let second = checked(&replay, afresh).await;
    assert_eq!(second.actors, all_found("octocat"));
    let requests = replay.requests();
    assert!(!requests[1].3.contains_key("if-modified-since"));
    assert!(requests[2].3.contains_key("if-modified-since"));
}

/// An answer about one account that can't be read keeps no other Actor from being checked.
#[tokio::test]
async fn an_account_that_cannot_be_read_hides_none_of_the_others() {
    for unreadable in [r#"{"id":49699333}"#, OCTOCAT, "<html>"] {
        let replay = Replay::new([ok(ACTORS), ok(unreadable), no_user()]);
        let answer = checked(&replay, of(&RECORDED, None)).await;
        let mut expected = all_found("octocat");
        expected[2] = CheckedActor::Unread { id: 49699333 };
        assert_eq!(answer.actors, expected, "{unreadable}");
        assert_eq!(answer.more, None);
    }
}

/// `count` Actors by the ids from 1000 on.
fn many(count: u64) -> Vec<u64> {
    (1000..1000 + count).collect()
}

/// The answer to a query for the Actors `ids`, each a user named after its id.
fn users(ids: &[u64]) -> Response<Bytes> {
    let nodes: Vec<_> = ids.iter().map(|id| user_node(*id, *id)).collect();
    ok(&json!({ "data": { "nodes": nodes } }).to_string())
}

/// A node for the user `id`, with the node id of `named`.
fn user_node(id: u64, named: u64) -> Value {
    json!({
        "__typename": "User",
        "id": crate::actor::node_id(named),
        "databaseId": id,
        "login": format!("user-{id}"),
        "url": format!("https://github.com/user-{id}"),
    })
}

#[tokio::test]
async fn actors_are_asked_for_100_at_a_time_and_a_check_cut_short_goes_on_from_there() {
    let ids = many(150);
    let replay = Replay::new([users(&ids[..100])]);
    let first = checked(&replay, of(&ids, None)).await;
    assert_eq!((first.actors.len(), first.more), (100, Some(true)));

    // With another connector, as in a later cycle.
    let replay = Replay::new([users(&ids[100..])]);
    let second = checked(&replay, of(&ids, Some(first.cursor))).await;
    assert_eq!((second.actors.len(), second.more), (50, None));
    assert_eq!(asked(&replay)[0].as_array().unwrap().len(), 50);

    // Once through them all, the next check starts over.
    let replay = Replay::new([users(&ids[..100])]);
    let next = checked(&replay, of(&ids, Some(second.cursor))).await;
    assert_eq!((next.actors.len(), next.more), (100, Some(true)));
    assert_eq!(asked(&replay)[0][0], crate::actor::node_id(1000));
}

#[tokio::test]
async fn no_actor_to_check_takes_no_request() {
    let replay = Replay::new([]);
    let answer = checked(&replay, of(&[], None)).await;
    assert!(answer.actors.is_empty() && answer.more.is_none());
    assert!(replay.requests().is_empty());
}

/// The account `id`'s own answer, with a node id in no form known.
fn user(id: u64) -> Response<Bytes> {
    ok(&json!({
        "login": format!("user-{id}"),
        "id": id,
        "node_id": "N_new",
        "html_url": format!("https://github.com/user-{id}"),
        "type": "User",
    })
    .to_string())
}

/// GH-26, GH-A9: whether GitHub answers another id than the one derived, or another account.
#[tokio::test]
async fn one_id_that_disagrees_has_every_actor_checked_by_itself() {
    let other_id = user_node(1001, 7);
    let other_account = user_node(7, 1001);
    for disagrees in [other_id, other_account] {
        let nodes = json!([user_node(1000, 1000), disagrees]);
        let answer = json!({ "data": { "nodes": nodes } }).to_string();
        let replay = Replay::new([ok(&answer)]);
        let first = checked(&replay, of(&[1000, 1001], None)).await;
        // Nothing of what the ids that can't be trusted found is taken.
        assert_eq!(first.actors, []);
        assert_eq!((first.more, first.one_by_one), (Some(true), Some(true)));

        let replay = Replay::new([user(1000), user(1001)]);
        let second = checked(&replay, of(&[1000, 1001], Some(first.cursor))).await;
        assert_eq!((second.more, second.one_by_one), (None, Some(true)));
        assert_eq!(second.actors.len(), 2);
        assert_eq!(asked(&replay), ["/user/1000", "/user/1001"]);

        // From then on each check does, with a condition on each.
        let replay = Replay::new([unchanged(), no_user()]);
        let third = checked(&replay, of(&[1000, 1001], Some(second.cursor))).await;
        assert_eq!(third.one_by_one, Some(true));
        assert_eq!(
            third.actors,
            [
                CheckedActor::Unchanged { id: 1000 },
                CheckedActor::Deleted { id: 1001 }
            ]
        );
        for (_, _, _, headers) in replay.requests() {
            assert!(headers.contains_key("if-modified-since"));
        }
    }
}

/// GH-26: whichever read shows it, here a listing of releases.
#[tokio::test]
async fn an_account_read_with_an_object_is_compared_too() {
    let before = "MDQ6VXNlcjU4MzIzMQ==";
    // An id in the form GitHub gave before says nothing of the one derived.
    for (node_id, checked, one_by_one) in [
        ("U_kgDOAAjmPw", users(&[1000]), None),
        (before, users(&[1000]), None),
        ("U_new", user(1000), Some(true)),
    ] {
        let releases = RELEASES.replace(before, node_id);
        let replay = Replay::new([ok(&releases), ok(r#"{"id":1}"#), checked]);
        let github = connector(&replay, "https://github.com");
        let listing = List {
            kind: ObjectKind::Release,
            repository: Origin {
                instance: "gh".into(),
                kind: ObjectKind::Repository,
                key: "4242".into(),
            },
            path: RepositoryPath {
                owner: "acme".into(),
                name: "widgets".into(),
            },
            cursor: None,
            issues: Vec::new(),
        };
        github.list(listing).await.unwrap();
        let answer = github.actors(of(&[1000], None)).await.unwrap();
        assert_eq!(answer.one_by_one, one_by_one, "{node_id}");
    }
}

/// What was found before a request failed is kept, and the check goes on from there.
#[tokio::test]
async fn a_check_that_fails_midway_keeps_what_it_found() {
    let replay = Replay::new([ok(ACTORS), status(StatusCode::BAD_GATEWAY)]);
    let first = checked(&replay, of(&RECORDED, None)).await;
    assert_eq!(first.actors, all_found("octocat")[..2]);
    assert_eq!(first.more, Some(true));

    let replay = Replay::new([status(StatusCode::BAD_GATEWAY)]);
    let github = connector(&replay, "https://github.com");
    let failed = github
        .actors(of(&RECORDED, Some(first.cursor.clone())))
        .await;
    assert_eq!(failed, Err(Outcome::Unavailable));

    let left = json!({ "data": { "nodes": [
        {
            "__typename": "Bot",
            "id": "BOT_kgDOAvZaBQ",
            "databaseId": 49699333,
            "login": "dependabot",
            "url": "https://github.com/apps/dependabot",
        },
        null,
    ] } });
    let replay = Replay::new([ok(&left.to_string()), ok(BOT), no_user()]);
    let second = checked(&replay, of(&RECORDED, Some(first.cursor))).await;
    assert_eq!(second.actors, all_found("octocat")[2..]);
    assert_eq!(second.more, None);
}

#[tokio::test]
async fn a_cursor_of_an_unknown_version_is_unusable() {
    let replay = Replay::new([]);
    let cursor = Cursor(r#"{"version":99}"#.into());
    let answer = connector(&replay, "https://github.com")
        .actors(of(&[1000], Some(cursor)))
        .await;
    assert_eq!(answer, Err(Outcome::CursorUnusable));
}
