// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The keys the state knows, against the example connector (CLI-12, ST-20, ST-A6): a load
//! refuses a file that renames one or points it elsewhere, before it records or stops
//! anything, and takes what a person may change.

#[allow(dead_code)]
mod support;

use strait_engine::config::Config;
use strait_engine::{Error, Report, credential, run_once};
use support::{World, main_sync, refs};

async fn run(world: &World) -> Result<Report, Error> {
    let registry = (world.connectors)();
    run_once(&world.config, &world.data, &registry, &world.pacing).await
}

/// The refusal of the configuration `edit` makes of a world that ran once. Nothing is written
/// anywhere, and the file as it was still loads.
async fn refused(edit: impl FnOnce(&mut Config)) -> String {
    let mut world = World::new().await;
    // A second organization on each side, for a key to be pointed at.
    world.source.organization("initech");
    world.destination.organization("elsewhere");
    world.destination.set_owner("elsewhere", "strait-bot", true);
    assert_eq!(run(&world).await.unwrap().failures, 0);
    let as_it_was = world.config.clone();
    let asked = || world.source.requests().len() + world.destination.requests().len();
    let before = (refs(&world.replica()), world.log().len(), asked());

    edit(&mut world.config);
    // Twice: a refused load records none of the new keys.
    let error = run(&world).await.unwrap_err();
    assert!(matches!(error, Error::Config(_)), "{error}");
    let error = error.to_string();
    assert_eq!(run(&world).await.unwrap_err().to_string(), error);
    let accepting = credential::accept(&world.config, &world.data, "bot").unwrap_err();
    assert_eq!(accepting.to_string(), error, "every command loads the file");
    let asked = || world.source.requests().len() + world.destination.requests().len();
    assert_eq!((refs(&world.replica()), world.log().len(), asked()), before);

    world.config = as_it_was;
    let report = run(&world).await.unwrap();
    assert_eq!((report.failures, report.resumed), (0, 0), "nothing stopped");
    error
}

/// Gives `from` the id `to`, wherever the file names it.
fn rename_instance(config: &mut Config, from: &str, to: &str) {
    let instance = config.instances.remove(from).unwrap();
    config.instances.insert(to.into(), instance);
    for credential in config.credentials.values_mut() {
        if credential.instance == from {
            credential.instance = to.into();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_known_instance_is_neither_renamed_nor_removed() {
    for id in ["alpha", "beta"] {
        let error = refused(|config| rename_instance(config, id, "gamma")).await;
        assert!(
            error.starts_with(&format!("configuration: instances.{id}: the state knows")),
            "{error}"
        );
    }
    let error = refused(|config| {
        config.syncs.clear();
        config.credentials.remove("ada");
        config.instances.remove("alpha");
    });
    let error = error.await;
    assert!(
        error.contains("instances.alpha: the state knows"),
        "{error}"
    );
}

/// A forge that moved: the same accounts and the same objects at another address.
#[tokio::test(flavor = "multi_thread")]
async fn a_known_instance_changes_its_url() {
    let mut world = World::new().await;
    run(&world).await.unwrap();
    for instance in world.config.instances.values_mut() {
        let moved = instance.url.as_str().replace("127.0.0.1", "localhost");
        assert_ne!(moved, instance.url.as_str());
        instance.url = moved.parse().unwrap();
    }
    let tip = world.commit_on_source("moved");
    let report = run(&world).await.unwrap();
    assert_eq!((report.failures, report.provisioned), (0, 0), "{report:?}");
    assert_eq!(refs(&world.replica())["refs/heads/main"], tip);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_known_destination_keeps_its_key_and_its_namespace() {
    let renamed = refused(|config| {
        let destinations = &mut main_sync(config).destinations;
        let home = destinations.remove("home").unwrap();
        destinations.insert("forgejo".into(), home);
    });
    let renamed = renamed.await;
    assert!(
        renamed.starts_with("configuration: syncs.main.destinations.home: the state knows")
            && renamed.contains("syncs.main.destinations.forgejo"),
        "{renamed}"
    );

    // The same login on another instance is another namespace.
    let moved = refused(|config| {
        let home = main_sync(config).destinations.get_mut("home").unwrap();
        home.credential = "ada".into();
    });
    let moved = moved.await;
    assert!(
        moved.starts_with("configuration: syncs.main.destinations.home: the state knows")
            && moved.contains("org \"replicas\" on instances.beta"),
        "{moved}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_known_sync_keeps_its_key_and_its_source() {
    let renamed = refused(|config| {
        let main = config.syncs.remove("main").unwrap();
        config.syncs.insert("acme".into(), main);
    });
    let renamed = renamed.await;
    assert!(
        renamed.starts_with("configuration: syncs.main: the state knows")
            && renamed.contains("syncs.acme"),
        "{renamed}"
    );

    // A person's login identifies them: no error quotes it (ADR 0016).
    let personal = refused(|config| {
        let source = &mut main_sync(config).source;
        (source.org, source.user) = (None, Some("ada".into()));
    });
    let personal = personal.await;
    assert!(
        personal.starts_with("configuration: syncs.main.source: the state knows")
            && personal.contains("org \"acme\" on instances.alpha"),
        "{personal}"
    );
    assert!(!personal.contains("\"ada\""), "{personal}");
}

/// CLI-12, ENG-91: another login is another namespace unless it resolves to the id the state
/// recorded, which only its forge can say. Nothing is read or written there before it does.
#[tokio::test(flavor = "multi_thread")]
async fn a_known_key_isnt_pointed_at_another_namespace_of_the_same_forge() {
    let mut world = World::new().await;
    world.source.organization("initech");
    world.source.repository("initech", "printers");
    world.destination.organization("elsewhere");
    world.destination.set_owner("elsewhere", "strait-bot", true);
    run(&world).await.unwrap();
    let as_it_was = world.config.clone();
    let tip = world.commit_on_source("later");
    let replica = refs(&world.replica());

    main_sync(&mut world.config).source.org = Some("initech".into());
    for _ in 0..2 {
        let report = run(&world).await.unwrap();
        assert_eq!((report.failures, report.provisioned), (1, 0), "{report:?}");
    }
    world.config = as_it_was.clone();
    let destinations = &mut main_sync(&mut world.config).destinations;
    destinations.get_mut("home").unwrap().org = Some("elsewhere".into());
    for _ in 0..2 {
        let report = run(&world).await.unwrap();
        assert_eq!((report.failures, report.provisioned), (1, 0), "{report:?}");
    }
    assert_eq!(refs(&world.replica()), replica);

    world.config = as_it_was;
    let report = run(&world).await.unwrap();
    assert_eq!((report.failures, report.resumed), (0, 0), "nothing stopped");
    assert_eq!(refs(&world.replica())["refs/heads/main"], tip);
}

/// CLI-12, ENG-91: a namespace renamed on its forge is still the one its id names. The file
/// follows its new login, under the same key, and the key stays known by it.
#[tokio::test(flavor = "multi_thread")]
async fn a_namespace_renamed_on_its_forge_keeps_its_key() {
    let mut world = World::new().await;
    run(&world).await.unwrap();
    let tip = world.commit_on_source("renamed");
    world.source.rename_organization("acme", "acme-inc");
    main_sync(&mut world.config).source.org = Some("acme-inc".into());
    for _ in 0..2 {
        let report = run(&world).await.unwrap();
        assert_eq!((report.failures, report.provisioned), (0, 0), "{report:?}");
    }
    assert_eq!(refs(&world.replica())["refs/heads/main"], tip);

    // On a destination too, where each replica is found by its id at the next Git command to it.
    world.destination.rename_organization("replicas", "mirror");
    let home = main_sync(&mut world.config).destinations.get_mut("home");
    home.unwrap().org = Some("mirror".into());
    let report = run(&world).await.unwrap();
    assert_eq!((report.failures, report.provisioned), (0, 0), "{report:?}");

    let sync = world.config.syncs.remove("main").unwrap();
    world.config.syncs.insert("acme".into(), sync);
    let renamed = run(&world).await.unwrap_err().to_string();
    assert!(
        renamed.starts_with("configuration: syncs.main: the state knows"),
        "{renamed}"
    );
}

/// Case doesn't tell one login from another on any forge.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_written_in_another_case_is_the_same_namespace() {
    let mut world = World::new().await;
    run(&world).await.unwrap();
    main_sync(&mut world.config).source.org = Some("ACME".into());
    let refused = run(&world).await.err().map(|error| error.to_string());
    assert!(
        refused
            .as_ref()
            .is_none_or(|error| !error.contains("the state knows")),
        "{refused:?}"
    );
}

/// ENG-59, CLI-A2 (part): what is removed stops, and what is added beside it starts, as long
/// as it doesn't take up what was removed.
#[tokio::test(flavor = "multi_thread")]
async fn a_known_destination_is_removed_and_another_namespace_added() {
    let mut world = World::new().await;
    world.destination.organization("elsewhere");
    world.destination.set_owner("elsewhere", "strait-bot", true);
    run(&world).await.unwrap();
    let destinations = &mut main_sync(&mut world.config).destinations;
    let mut other = destinations.remove("home").unwrap();
    other.org = Some("elsewhere".into());
    destinations.insert("other".into(), other);
    let report = run(&world).await.unwrap();
    assert_eq!((report.failures, report.provisioned), (0, 1), "{report:?}");
    let state = rusqlite::Connection::open(world.dir.join("data/state.sqlite")).unwrap();
    let states = |destination: &str| -> String {
        let query = "SELECT state FROM authority WHERE destination = ?1";
        state
            .query_row(query, [destination], |row| row.get(0))
            .unwrap()
    };
    assert_eq!(states("home"), "stopped");
    assert_eq!(states("other"), "replicating");
}

/// A sync that reads the same source into other namespaces is another sync, not a new name of
/// one that was removed.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_sync_of_a_removed_ones_source_goes_elsewhere() {
    let mut world = World::new().await;
    world.destination.organization("elsewhere");
    world.destination.set_owner("elsewhere", "strait-bot", true);
    run(&world).await.unwrap();
    let mut sync = world.config.syncs.remove("main").unwrap();
    sync.destinations.get_mut("home").unwrap().org = Some("elsewhere".into());
    world.config.syncs.insert("other".into(), sync);
    let report = run(&world).await.unwrap();
    assert_eq!((report.failures, report.provisioned), (0, 1), "{report:?}");
}

/// A key no probe ever accepted a namespace for holds nothing: a typo in a first file isn't
/// there for good.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_nothing_was_accepted_under_isnt_known() {
    let mut world = World::new().await;
    let meant = world.config.clone();
    // Neither login resolves, and the destination is on the wrong instance.
    let main = main_sync(&mut world.config);
    main.source.org = Some("acmee".into());
    let home = main.destinations.get_mut("home").unwrap();
    home.org = Some("replica".into());
    home.credential = "ada".into();
    rename_instance(&mut world.config, "beta", "betta");
    assert!(run(&world).await.unwrap().failures > 0);

    world.config = meant;
    for _ in 0..2 {
        let report = run(&world).await.unwrap();
        assert_eq!(report.failures, 0, "{report:?}");
    }
    assert!(refs(&world.replica()).contains_key("refs/heads/main"));
}
