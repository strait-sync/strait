// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `strait config check` against the example connector: it finds what a run would refuse, all
//! of it at once, and changes nothing on any side (CLI-3, CLI-11, CLI-12, ST-4).

#[allow(dead_code)]
mod support;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use strait_engine::check::{Checked, Mounts, check};
use strait_engine::config::Config;
use strait_engine::pacing::Pacing;
use strait_engine::{Daemon, Error, Stop, run_once};
use strait_fake_forge::Answer;
use strait_sdk::model::Visibility;
use support::{TO_VERSION_32, World, main_sync, sh};

/// Another user's token, on either forge.
const OTHER_TOKEN: &str = "fake-SENTINEL-other-token";

/// No mount but local ones.
fn local() -> Mounts {
    Mounts::listed("21 1 0:19 / / rw,relatime - btrfs /dev/sda1 rw\n")
}

async fn check_in(world: &World, data_dir: &Path, mounts: &Mounts) -> Result<Checked, Error> {
    let registry = (world.connectors)();
    check(&world.config, data_dir, &registry, &world.pacing, mounts).await
}

/// What the check refuses of the world's configuration, having changed nothing: no file of the
/// data directory, and nothing on either forge.
async fn refusals(world: &World) -> Vec<String> {
    let data_dir = world.dir.join("data");
    let (files, seen) = (files(&data_dir), world.destination.requests().len());
    let source_seen = world.source.requests().len();
    let checked = check_in(world, &data_dir, &local()).await.unwrap();
    assert_eq!(files_changed(&files, &data_dir), [] as [String; 0]);
    let requests = (
        world.source.requests().split_off(source_seen),
        world.destination.requests().split_off(seen),
    );
    for request in requests.0.iter().chain(&requests.1) {
        assert_eq!(request.method, http::Method::GET, "{}", request.path);
        assert!(!request.path.starts_with("/git/"), "{}", request.path);
    }
    assert!(checked.warnings.is_empty());
    checked.refusals.iter().map(ToString::to_string).collect()
}

/// Every file under `dir` with its bytes, but SQLite's index of a log in use, where whoever
/// reads marks how far.
fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    sh(dir, "find . -type f ! -name '*-shm'")
        .lines()
        .map(|name| (name.to_string(), std::fs::read(dir.join(name)).unwrap()))
        .collect()
}

fn files_changed(before: &BTreeMap<String, Vec<u8>>, dir: &Path) -> Vec<String> {
    let now = files(dir);
    let names = before.keys().chain(now.keys());
    names
        .filter(|name| before.get(*name) != now.get(*name))
        .cloned()
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_a_run_takes_is_accepted_before_and_after_it() {
    let world = World::new().await;
    assert_eq!(refusals(&world).await, [] as [String; 0]);
    let registry = (world.connectors)();
    run_once(&world.config, &world.data, &registry, &world.pacing)
        .await
        .unwrap();
    assert_eq!(refusals(&world).await, [] as [String; 0]);
}

/// A data directory that isn't there yet isn't made.
#[tokio::test(flavor = "multi_thread")]
async fn a_missing_data_directory_stays_missing() {
    let world = World::new().await;
    let nowhere = world.dir.join("nested/data");
    let checked = check_in(&world, &nowhere, &local()).await.unwrap();
    assert!(checked.refusals.is_empty(), "{:?}", checked.refusals);
    assert!(!world.dir.join("nested").exists());
}

/// CLI-A14 (part), CLI-11: what a probe says of a namespace, for each side, all in one check.
#[tokio::test(flavor = "multi_thread")]
async fn a_namespace_a_run_would_refuse_is_refused_without_one() {
    let mut world = World::new().await;
    let main = main_sync(&mut world.config);
    // `ada` is a user, and `replicas` an organization.
    main.source.org = Some("ada".into());
    let home = main.destinations.get_mut("home").unwrap();
    (home.org, home.user) = (None, Some("replicas".into()));
    let mut gone = home.clone();
    (gone.org, gone.user) = (Some("nowhere".into()), None);
    main.destinations.insert("gone".into(), gone);
    assert_eq!(
        refusals(&world).await,
        [
            "syncs.main.source: org names a user, not an organization: name it with user",
            "syncs.main.destinations.gone (org \"nowhere\") doesn't resolve; nothing was changed",
            "syncs.main.destinations.home: user names an organization, not a user: name it with \
             org",
        ]
    );
}

/// CLI-A14 (part): the other way round, a `user` source that is an organization.
#[tokio::test(flavor = "multi_thread")]
async fn a_user_source_that_is_an_organization_is_refused() {
    let mut world = World::new().await;
    let source = &mut main_sync(&mut world.config).source;
    (source.org, source.user) = (None, Some("acme".into()));
    assert_eq!(
        refusals(&world).await,
        ["syncs.main.source: user names an organization, not a user: name it with org"]
    );
}

/// CLI-14, ADR 0010 "Keys the state knows": a credential that is another account now, as when
/// an instance's `url` leads to another forge, stops a run. The check says so, and that only a
/// run has it wait to be accepted.
#[tokio::test(flavor = "multi_thread")]
async fn a_credential_that_is_another_account_now_is_refused() {
    let world = World::new().await;
    world.source.user("eve", OTHER_TOKEN);
    let registry = (world.connectors)();
    run_once(&world.config, &world.data, &registry, &world.pacing)
        .await
        .unwrap();
    std::fs::write(world.dir.join("source-token"), OTHER_TOKEN).unwrap();
    let changed = "credentials.ada now resolves to another account";
    let refused = refusals(&world).await;
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(
        refused[0].starts_with(changed) && refused[0].contains("once `strait run` stopped for it"),
        "{refused:?}"
    );

    let stopped = run_once(&world.config, &world.data, &registry, &world.pacing).await;
    let stopped = stopped.unwrap_err().to_string();
    assert!(stopped.starts_with(changed) && !stopped.contains("once `strait run`"));
    assert_eq!(refusals(&world).await, [stopped]);
}

/// CLI-A14 (part), GH-9, FJ-6: a personal namespace is its own user's to read and to write.
#[tokio::test(flavor = "multi_thread")]
async fn a_personal_namespace_takes_only_its_own_users_credential() {
    let mut world = World::new().await;
    world.source.user("eve", OTHER_TOKEN);
    world.destination.user("eve", OTHER_TOKEN);
    let main = main_sync(&mut world.config);
    (main.source.org, main.source.user) = (None, Some("ada".into()));
    let home = main.destinations.get_mut("home").unwrap();
    (home.org, home.user) = (None, Some("strait-bot".into()));
    assert_eq!(refusals(&world).await, [] as [String; 0]);

    for side in ["source", "destination"] {
        std::fs::write(world.dir.join(format!("{side}-token")), OTHER_TOKEN).unwrap();
    }
    let refused = refusals(&world).await;
    assert_eq!(refused.len(), 2, "{refused:?}");
    assert!(
        refused[0].starts_with("syncs.main.source (user) is read only with that user's own")
            && refused[0].contains("credentials.ada is another account"),
        "{refused:?}"
    );
    assert!(
        refused[1].starts_with("syncs.main.destinations.home (user) is written only with its")
            && refused[1].contains("credentials.bot is another account"),
        "{refused:?}"
    );
    let shown = refused.concat();
    assert!(
        !shown.contains("eve") && !shown.contains("SENTINEL"),
        "{shown}"
    );
}

/// CLI-11, GL-7: a role that can't change a visibility is enough under a private ceiling
/// alone; one that can create nothing is never enough.
#[tokio::test(flavor = "multi_thread")]
async fn a_role_is_checked_against_the_ceiling() {
    let mut world = World::new().await;
    let forge = world.destination.clone();
    forge.set_owner("replicas", "strait-bot", false);
    forge.set_visibility_for_owners(true);
    assert_eq!(refusals(&world).await, [] as [String; 0]);

    for ceiling in [Visibility::Internal, Visibility::Public] {
        let home = main_sync(&mut world.config).destinations.get_mut("home");
        home.unwrap().ceiling = Some(ceiling);
        let refused = refusals(&world).await;
        assert_eq!(refused.len(), 1, "{refused:?}");
        let expected = format!("ceiling = \"{ceiling}\" needs an account that can change");
        assert!(refused[0].contains(&expected), "{refused:?}");
    }

    let home = main_sync(&mut world.config).destinations.get_mut("home");
    home.unwrap().ceiling = None;
    forge.set_can_create("replicas", "strait-bot", false);
    let refused = refusals(&world).await;
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(
        refused[0].contains("may create no repository in it"),
        "{refused:?}"
    );
}

/// CLI-A2 (part), ST-A6 (part): the keys a daemon's state knows, read while it holds the lock
/// and before its log is in the file, are checked with the rest.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_the_state_knows_is_checked_beside_the_daemon_that_writes_it() {
    let world = World::new().await;
    world.source.organization("initech");
    let registry = (world.connectors)();
    let stop = Stop::default();
    let mut daemon = Daemon::open(&world.config, &world.data, &registry, &world.pacing, &stop)
        .await
        .unwrap();
    daemon.next_cycle().await.unwrap();
    assert!(world.dir.join("data/state.sqlite-wal").exists());

    let mut config = world.config.clone();
    let main = main_sync(&mut config);
    let home = main.destinations.remove("home").unwrap();
    main.destinations.insert("forgejo".into(), home);
    main.source.org = Some("initech".into());
    let data_dir = world.dir.join("data");
    let before = files(&data_dir);
    let checked = |config: Config| {
        let (registry, pacing, data_dir) = (&registry, &world.pacing, &data_dir);
        async move {
            let checked = check(&config, data_dir, registry, pacing, &local()).await;
            let refusals = checked.unwrap().refusals;
            refusals.iter().map(ToString::to_string).collect::<Vec<_>>()
        }
    };
    let refused = checked(config.clone()).await;
    assert_eq!(refused.len(), 2, "{refused:?}");
    assert!(
        refused[0].contains("syncs.main.destinations.home: the state knows it by this key"),
        "{refused:?}"
    );
    let source = "syncs.main.source (org \"initech\") isn't the namespace the state knows by \
                  this key, org \"acme\" on instances.alpha";
    assert!(refused[1].starts_with(source), "{refused:?}");

    // What may change does: an instance's address, and a destination that goes.
    let mut config = world.config.clone();
    let beta = config.instances.get_mut("beta").unwrap();
    beta.url = beta
        .url
        .as_str()
        .replace("127.0.0.1", "localhost")
        .parse()
        .unwrap();
    assert_eq!(checked(config.clone()).await, [] as [String; 0]);
    main_sync(&mut config).destinations.clear();
    assert_eq!(checked(config.clone()).await, [] as [String; 0]);
    world.source.rename_organization("acme", "acme-inc");
    main_sync(&mut config).source.org = Some("acme-inc".into());
    assert_eq!(checked(config.clone()).await, [] as [String; 0]);
    assert_eq!(files_changed(&before, &data_dir), [] as [String; 0]);
}

/// ENG-5: a forge that told a run to wait isn't asked by the check either, which says so
/// rather than wait an hour.
#[tokio::test(flavor = "multi_thread")]
async fn a_forge_that_said_to_wait_is_left_alone() {
    let world = World::new().await;
    let registry = (world.connectors)();
    world
        .destination
        .answer_api([Answer::RateLimited { retry_after: 3_600 }]);
    run_once(&world.config, &world.data, &registry, &world.pacing)
        .await
        .unwrap();
    let asked = world.destination.requests().len();
    let data_dir = world.dir.join("data");
    for upgraded in [false, true] {
        if upgraded {
            at_version_30(&world, "");
        }
        // Another process, which knows only what the state says.
        let clock = Arc::new(world.clock.clone());
        let pacing = Pacing::with_jitter(clock, Arc::new(|ceiling| ceiling));
        let checked = check(&world.config, &data_dir, &registry, &pacing, &local())
            .await
            .unwrap();
        let refused: Vec<_> = checked.refusals.iter().map(ToString::to_string).collect();
        assert_eq!(refused.len(), 1, "{refused:?}");
        let unasked = "syncs.main.destinations.home (org \"replicas\") wasn't probed";
        assert!(refused[0].starts_with(unasked), "{refused:?}");
        assert_eq!(world.destination.requests().len(), asked);
    }
}

/// Takes the state back to the version an earlier release left it at, with what `sql` puts in
/// it. Version 31 only forgets rows; of what version 32 adds, version 30 has nothing.
fn at_version_30(world: &World, sql: &str) {
    let state = rusqlite::Connection::open(world.dir.join("data/state.sqlite")).unwrap();
    state
        .execute_batch(&format!(
            "{sql};
             {TO_VERSION_32}
             DROP INDEX render_dependencies_milestone;
             ALTER TABLE copies DROP COLUMN closed;
             PRAGMA user_version = 30;"
        ))
        .unwrap();
}

/// ST-20: after an upgrade, the check says what the next run will, from what that run will
/// make of the state, and leaves the state as it is.
#[tokio::test(flavor = "multi_thread")]
async fn an_earlier_releases_state_is_read_as_the_next_run_will() {
    let world = World::new().await;
    world.source.user("eve", OTHER_TOKEN);
    let registry = (world.connectors)();
    let run = || run_once(&world.config, &world.data, &registry, &world.pacing);
    run().await.unwrap();

    // The instance an earlier release kept once the file was corrected (CLI-12).
    let stale = "UPDATE config_destinations SET instance = 'alpha'";
    at_version_30(&world, stale);
    assert_eq!(refusals(&world).await, [] as [String; 0]);
    assert_eq!(run().await.unwrap().failures, 0);

    // The accounts it recorded (CLI-14).
    at_version_30(&world, "");
    std::fs::write(world.dir.join("source-token"), OTHER_TOKEN).unwrap();
    let refused = refusals(&world).await;
    assert_eq!(refused.len(), 1, "{refused:?}");
    let changed = "credentials.ada now resolves to another account";
    assert!(refused[0].starts_with(changed), "{refused:?}");
    let stopped = run().await.unwrap_err().to_string();
    assert!(stopped.starts_with(changed), "{stopped}");
}

/// A credential that can't be used is said once, though both sides need theirs.
#[tokio::test(flavor = "multi_thread")]
async fn a_secret_that_cant_be_read_is_refused_once() {
    let mut world = World::new().await;
    let main = main_sync(&mut world.config);
    let mut other = main.destinations["home"].clone();
    other.org = Some("elsewhere".into());
    main.destinations.insert("other".into(), other);
    std::fs::remove_file(world.dir.join("destination-token")).unwrap();
    let refused = refusals(&world).await;
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(refused[0].contains("credentials.bot"), "{refused:?}");
}

/// ST-A1 (part), CLI-A1 (part): a data directory on NFS is warned of, not refused, whether or
/// not it was made yet.
#[tokio::test(flavor = "multi_thread")]
async fn a_data_directory_on_a_network_filesystem_is_warned_of() {
    let world = World::new().await;
    let device = rustix::fs::stat(&world.dir).unwrap().st_dev;
    let (major, minor) = (rustix::fs::major(device), rustix::fs::minor(device));
    let mounted = Mounts::listed(&format!(
        "21 1 0:1 / / rw - ext4 /dev/sda1 rw\n\
         88 21 {major}:{minor} / /srv rw,relatime shared:44 - nfs4 nas:/export rw,vers=4.2\n"
    ));
    for data_dir in [world.dir.join("data"), world.dir.join("later/data")] {
        let checked = check_in(&world, &data_dir, &mounted).await.unwrap();
        let warnings: Vec<_> = checked.warnings.iter().map(ToString::to_string).collect();
        assert_eq!(
            warnings,
            [
                "the data directory is on a network filesystem (nfs4), where the state can be \
                 corrupted: move it to a local one"
            ]
        );
        assert!(checked.refusals.is_empty(), "{:?}", checked.refusals);
    }
}
