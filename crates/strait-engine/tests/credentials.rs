// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The account behind a credential against the example connector: recorded at first use, and
//! another one stops `run` until `strait credential accept` (CLI-14, CLI-22, ST-17, ST-A6,
//! CLI-A3).

#[allow(dead_code)]
mod support;

use strait_engine::budget::Account;
use strait_engine::config::Config;
use strait_engine::{Daemon, Error, Stop, credential, run_once};
use support::{DESTINATION_TOKEN, SOURCE_TOKEN, TO_VERSION_32, World, refs};

/// Another user's token, on either forge.
const OTHER_TOKEN: &str = "fake-SENTINEL-other-token";

async fn run(world: &World) -> Result<(), Error> {
    let registry = (world.connectors)();
    run_once(&world.config, &world.data, &registry, &world.pacing)
        .await
        .map(|report| assert_eq!(report.failures, 0, "{report:?}"))
}

fn accept(world: &World, key: &str) -> Result<credential::Accepted, Error> {
    credential::accept(&world.config, &world.data, key)
}

/// Puts `token` in the file of the `source` or `destination` credential.
fn rotate(world: &World, side: &str, token: &str) {
    std::fs::write(world.dir.join(format!("{side}-token")), token).unwrap();
}

/// The writes the destination received since `seen` requests.
fn writes(world: &World, seen: usize) -> Vec<String> {
    world.destination.requests()[seen..]
        .iter()
        .filter(|request| {
            request.method != http::Method::GET && !request.path.contains("git-upload-pack")
        })
        .map(|request| format!("{} {}", request.method, request.path))
        .collect()
}

/// The accounts the state says Strait wrote as, by instance.
fn written_as(world: &World) -> Vec<(String, u64)> {
    let state = rusqlite::Connection::open(world.dir.join("data/state.sqlite")).unwrap();
    let mut rows = state
        .prepare("SELECT instance, account FROM written_as ORDER BY instance, account")
        .unwrap();
    let rows = rows
        .query_map([], |row| Ok((row.get(0)?, row.get::<_, i64>(1)? as u64)))
        .unwrap();
    rows.map(Result::unwrap).collect()
}

fn id_of(account: Account) -> u64 {
    match account {
        Account::User(id) | Account::Installation(id) => id,
    }
}

/// ST-A6, CLI-A3: whichever credential changed account, `run` stops before it writes
/// anything, and goes on once the new account is accepted.
#[tokio::test(flavor = "multi_thread")]
async fn another_account_stops_the_run_until_it_is_accepted() {
    for (side, key) in [("source", "ada"), ("destination", "bot")] {
        let world = World::new().await;
        run(&world).await.unwrap();
        let forge = match side {
            "source" => &world.source,
            _ => &world.destination,
        };
        let other = forge.user("eve", OTHER_TOKEN);
        world.destination.set_owner("replicas", "eve", true);
        rotate(&world, side, OTHER_TOKEN);
        let before = refs(&world.replica());
        world.commit_on_source("later");
        let seen = world.destination.requests().len();

        for _ in 0..2 {
            let stopped = run(&world).await.unwrap_err();
            let Error::AccountChanged {
                credential, found, ..
            } = &stopped
            else {
                panic!("{stopped}");
            };
            assert_eq!((credential.as_str(), found), (key, &Account::User(other)));
            let shown = stopped.to_string();
            assert!(
                shown.contains(&format!("strait credential accept {key}")),
                "{shown}"
            );
            assert!(!shown.contains("eve") && !shown.contains("SENTINEL"));
        }
        assert_eq!(writes(&world, seen), [] as [String; 0], "{side}");
        assert_eq!(refs(&world.replica()), before);

        // It asks no forge, and needs no secret: a service manager may have taken it away.
        let asked = || world.source.requests().len() + world.destination.requests().len();
        let before_accept = asked();
        std::fs::remove_file(world.dir.join(format!("{side}-token"))).unwrap();
        let accepted = accept(&world, key).unwrap();
        assert_eq!(asked(), before_accept);
        rotate(&world, side, OTHER_TOKEN);
        assert_eq!(accepted.now, Account::User(other));
        assert_eq!(
            writes(&world, seen),
            [] as [String; 0],
            "accepting writes nothing"
        );
        run(&world).await.unwrap();
        assert_ne!(refs(&world.replica()), before, "the push arrived");

        // Strait's accounts there are both, the former one too (ST-17).
        if side == "destination" {
            let mut both = vec![
                ("beta".to_string(), id_of(accepted.before)),
                ("beta".to_string(), other),
            ];
            both.sort();
            assert_eq!(written_as(&world), both);
        }
    }
}

/// CLI-14: a state from before the accounts were recorded knows them from its budgets, so that
/// a token replaced along with the upgrade is checked like any other.
#[tokio::test(flavor = "multi_thread")]
async fn a_token_replaced_along_with_an_upgrade_stops_the_run() {
    let world = World::new().await;
    run(&world).await.unwrap();
    let state = rusqlite::Connection::open(world.dir.join("data/state.sqlite")).unwrap();
    state
        .execute_batch(&format!(
            "{TO_VERSION_32}
             DROP TABLE credential_accounts; DROP TABLE written_as;
             DROP INDEX render_dependencies_milestone;
             ALTER TABLE copies DROP COLUMN closed;
             PRAGMA user_version = 29;"
        ))
        .unwrap();
    drop(state);
    let other = world.source.user("eve", OTHER_TOKEN);
    rotate(&world, "source", OTHER_TOKEN);
    let stopped = run(&world).await.unwrap_err();
    assert!(matches!(stopped, Error::AccountChanged { .. }), "{stopped}");
    let accepted = accept(&world, "ada").unwrap();
    assert_eq!(accepted.now, Account::User(other));
    run(&world).await.unwrap();
}

/// A token rotated for another of the same account's is the same credential.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_token_of_the_same_account_changes_nothing() {
    let world = World::new().await;
    run(&world).await.unwrap();
    world.source.token("ada", OTHER_TOKEN);
    rotate(&world, "source", OTHER_TOKEN);
    run(&world).await.unwrap();
}

/// CLI-22: a decision nobody waits for is refused, saying so.
#[tokio::test(flavor = "multi_thread")]
async fn accepting_what_nothing_waits_for_is_refused() {
    let world = World::new().await;
    let refused = |key| {
        let error = accept(&world, key).unwrap_err();
        assert!(matches!(error, Error::Usage(_)), "{error}");
        error.to_string()
    };
    let nothing = "found no other account behind credentials.ada: nothing waits";
    assert!(refused("ada").contains(nothing), "not used yet");
    assert!(refused("nobody").contains("no credential \"nobody\""));
    run(&world).await.unwrap();
    assert!(
        refused("ada").contains(nothing),
        "its account hasn't changed"
    );

    // Nor once the former account's token is back, and `run` has seen it.
    world.source.user("eve", OTHER_TOKEN);
    rotate(&world, "source", OTHER_TOKEN);
    run(&world).await.unwrap_err();
    rotate(&world, "source", SOURCE_TOKEN);
    run(&world).await.unwrap();
    assert!(refused("ada").contains(nothing));
}

/// ST-17: an account whose role a destination refuses writes nothing there. It isn't one of
/// Strait's, nor the one the right token is held to.
#[tokio::test(flavor = "multi_thread")]
async fn an_account_refused_for_its_role_is_not_recorded() {
    let world = World::new().await;
    world.destination.user("eve", OTHER_TOKEN);
    world.destination.set_can_create("replicas", "eve", false);
    rotate(&world, "destination", OTHER_TOKEN);
    assert_eq!(world.run_once().await.failures, 1);
    assert_eq!(written_as(&world), []);
    rotate(&world, "destination", DESTINATION_TOKEN);
    run(&world).await.unwrap();
    assert_eq!(written_as(&world).len(), 1);
}

/// A personal source takes its own user's credential alone (ADR 0017): another account is
/// neither recorded at first use nor accepted after.
#[tokio::test(flavor = "multi_thread")]
async fn an_account_a_personal_namespace_refuses_is_never_the_credentials() {
    let mut world = World::new().await;
    world.config = Config::parse(&format!(
        r#"
        [instances.alpha]
        kind = "fake-forge"
        url = "{source}"

        [instances.beta]
        kind = "fake-forge"
        url = "{destination}"

        [credentials.ada]
        instance = "alpha"
        kind = "token"
        token_file = "{dir}/source-token"

        [credentials.bot]
        instance = "beta"
        kind = "token"
        token_file = "{dir}/destination-token"

        [syncs.main]
        source = {{ credential = "ada", user = "ada" }}

        [syncs.main.destinations.home]
        credential = "bot"
        org = "replicas"
        "#,
        source = world.source.url(),
        destination = world.destination.url(),
        dir = world.dir.display(),
    ))
    .unwrap();
    world.source.user("eve", OTHER_TOKEN);

    // At first use, someone else's token fails the sync, and isn't what the next is held to.
    rotate(&world, "source", OTHER_TOKEN);
    assert_eq!(world.run_once().await.failures, 1);
    rotate(&world, "source", SOURCE_TOKEN);
    run(&world).await.unwrap();

    rotate(&world, "source", OTHER_TOKEN);
    let stopped = run(&world).await.unwrap_err();
    assert!(matches!(stopped, Error::AccountChanged { .. }), "{stopped}");
    let shown = stopped.to_string();
    assert!(
        shown.contains("read only with that user's own credential")
            && !shown.contains("credential accept"),
        "{shown}"
    );
    let refused = accept(&world, "ada").unwrap_err();
    assert!(matches!(refused, Error::Usage(_)), "{refused}");
    rotate(&world, "source", SOURCE_TOKEN);
    run(&world).await.unwrap();
}

/// The daemon stops as `run --once` does, and the token's former account starts it again
/// without a decision.
#[tokio::test(flavor = "multi_thread")]
async fn the_daemon_stops_on_another_account() {
    let world = World::new().await;
    let registry = (world.connectors)();
    let stop = Stop::default();
    let open = || Daemon::open(&world.config, &world.data, &registry, &world.pacing, &stop);
    let mut daemon = open().await.unwrap();
    daemon.next_cycle().await.unwrap();

    world.destination.user("eve", OTHER_TOKEN);
    world.destination.set_owner("replicas", "eve", true);
    rotate(&world, "destination", OTHER_TOKEN);
    let seen = world.destination.requests().len();
    let running = tokio::time::timeout(std::time::Duration::from_secs(30), daemon.run());
    let stopped = running.await.expect("the daemon went on").unwrap_err();
    assert!(matches!(stopped, Error::AccountChanged { .. }), "{stopped}");
    assert_eq!(writes(&world, seen), [] as [String; 0]);

    rotate(&world, "destination", DESTINATION_TOKEN);
    run(&world).await.unwrap();
}
