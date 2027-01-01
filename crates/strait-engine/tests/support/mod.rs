// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The engine's test world: a fake-forge organization and a fake-forge destination on the
//! loopback interface, the engine's data directory, and one fake clock that the engine and
//! both forges read.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use strait_engine::clock::{Clock, FakeClock};
use strait_engine::config::{Config, Sync};
use strait_engine::pacing::Pacing;
use strait_engine::retry::{Retried, Within};
use strait_engine::sync_log::{Logged, SyncLog};
use strait_engine::{DataDir, Registry, Report, purge, replica, run_once};
use strait_fake_forge::{FakeForge, Forge};
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::{Connector, testing};

pub const SOURCE_TOKEN: &str = "fake-SENTINEL-source-token";
pub const DESTINATION_TOKEN: &str = "fake-SENTINEL-destination-token";

/// Takes a state back to version 32, whose syncs shared their namespace's detection cursor,
/// its relation probe and its collection listing.
pub const TO_VERSION_32: &str = "
    INSERT OR REPLACE INTO cursors (instance, scope, kind, blob)
    SELECT instance, login, 'repository', blob FROM detection_cursors;
    DROP TABLE detection_cursors;
    UPDATE OR REPLACE schedule SET scope = substr(scope, instr(scope, '/') + 1)
     WHERE slot IN ('relation_probe', 'collection_listing');
    PRAGMA user_version = 32;";

/// The engine's clock at the first run.
pub const T0: Timestamp = Timestamp::constant(1_780_000_000, 0);

pub struct World {
    _dir: tempfile::TempDir,
    pub dir: PathBuf,
    pub source: Forge,
    pub destination: Forge,
    pub clock: FakeClock,
    /// What paces the engine's requests, held across runs as a daemon holds it, its
    /// backoffs at their ceiling.
    pub pacing: Pacing,
    pub config: Config,
    /// The connectors its runs use: [`registry`], unless a test sets another.
    pub connectors: fn() -> Registry,
    /// The data directory, open for the world's life: its writer lock is taken once. A lock
    /// released and taken again at once may still be held by a child process another test
    /// thread forked meanwhile, until that child runs its program.
    pub data: DataDir,
}

impl World {
    /// The source forge holds the organization `acme`, whose `widgets` has two branches and
    /// two tags, and `ada`'s own repository. The destination holds the organization
    /// `replicas`, which Strait's account `strait-bot` is an owner of.
    pub async fn new() -> World {
        World::with("").await
    }

    /// The same world, with `extra` added to the destination's table of the configuration.
    pub async fn with(extra: &str) -> World {
        World::configured("", "", extra).await
    }

    /// The same world, with `top` added to the top level of the configuration, `source`
    /// to the source instance's table and `extra` to the destination's.
    pub async fn configured(top: &str, source_keys: &str, extra: &str) -> World {
        World::between(top, (source_keys, ""), extra).await
    }

    /// The same world, with the keys of both instances: the source's, then the destination's.
    pub async fn between(
        top: &str,
        (source_keys, destination_keys): (&str, &str),
        extra: &str,
    ) -> World {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        // One clock: the engine's, which both forges read.
        let clock = FakeClock::at(T0);
        let forge_clock = || {
            let clock = clock.clone();
            move || clock.now()
        };
        let source = Forge::serve(root.join("source"), forge_clock()).await;
        source.organization("acme");
        source.user("ada", SOURCE_TOKEN);
        let widgets = source.repository("acme", "widgets");
        source.repository("ada", "dotfiles");
        let destination = Forge::serve(root.join("destination"), forge_clock()).await;
        destination.organization("replicas");
        destination.user("strait-bot", DESTINATION_TOKEN);
        destination.set_owner("replicas", "strait-bot", true);

        sh(
            &root,
            &format!(
                "git init -q -b main work
                 cd work
                 echo one > f && git add f && git commit -qm one
                 git tag v1
                 git checkout -qb feature && echo two > f && git commit -qam two
                 git tag -a v2 -m 'release two'
                 git push -q {widgets} main feature v1 v2",
                widgets = widgets.display()
            ),
        );
        source.pushed("acme", "widgets");

        for (name, token) in [("source", SOURCE_TOKEN), ("destination", DESTINATION_TOKEN)] {
            std::fs::write(root.join(format!("{name}-token")), format!("{token}\n")).unwrap();
        }
        let config = Config::parse(&format!(
            r#"
            {top}

            [instances.alpha]
            kind = "fake-forge"
            url = "{source_url}"
            {source_keys}

            [instances.beta]
            kind = "fake-forge"
            url = "{destination_url}"
            {destination_keys}

            [credentials.ada]
            instance = "alpha"
            kind = "token"
            token_file = "{source_token}"

            [credentials.bot]
            instance = "beta"
            kind = "token"
            token_file = "{destination_token}"

            [syncs.main]
            source = {{ credential = "ada", org = "acme" }}

            [syncs.main.destinations.home]
            credential = "bot"
            org = "replicas"
            {extra}
            "#,
            source_url = source.url(),
            destination_url = destination.url(),
            source_token = root.join("source-token").display(),
            destination_token = root.join("destination-token").display(),
        ))
        .unwrap();

        World {
            data: DataDir::open(&root.join("data")).unwrap(),
            _dir: dir,
            dir: root,
            source,
            destination,
            pacing: Pacing::with_jitter(Arc::new(clock.clone()), Arc::new(|ceiling| ceiling)),
            clock,
            config,
            connectors: registry,
        }
    }

    pub async fn run_once(&self) -> Report {
        run_once(&self.config, &self.data, &(self.connectors)(), &self.pacing)
            .await
            .unwrap()
    }

    /// What `strait refs purge <address>` would delete.
    pub async fn plan_purge(
        &self,
        address: &str,
        selector: &purge::Selector,
    ) -> Result<purge::Plan, strait_engine::Error> {
        purge::plan(
            &self.config,
            &self.data,
            &(self.connectors)(),
            &self.pacing,
            address,
            selector,
        )
        .await
    }

    /// Deletes what a plan lists.
    pub async fn purge(&self, plan: &purge::Plan) -> purge::Purged {
        purge::purge(
            &self.config,
            &self.data,
            &(self.connectors)(),
            &self.pacing,
            plan,
        )
        .await
        .unwrap()
    }

    /// `strait replica keep <address> --destination <destination>`.
    pub async fn keep(
        &self,
        address: &str,
        destination: &str,
    ) -> Result<replica::Decided, strait_engine::Error> {
        replica::keep(
            &self.config,
            &self.data,
            &(self.connectors)(),
            &self.pacing,
            address,
            destination,
        )
        .await
    }

    /// What `strait replica delete <address> --destination <destination>` would delete.
    pub async fn plan_delete(
        &self,
        address: &str,
        destination: &str,
    ) -> Result<replica::Deletion, strait_engine::Error> {
        replica::plan_delete(
            &self.config,
            &self.data,
            &(self.connectors)(),
            &self.pacing,
            address,
            destination,
        )
        .await
    }

    /// Deletes the replica a plan names.
    pub async fn delete(&self, plan: &replica::Deletion) -> Result<(), strait_engine::Error> {
        replica::delete(
            &self.config,
            &self.data,
            &(self.connectors)(),
            &self.pacing,
            plan,
        )
        .await
    }

    /// `strait retry [<address>] [--destination <destination>]`: the downgrades it lifted.
    pub async fn retry(
        &self,
        address: Option<&str>,
        destination: Option<&str>,
    ) -> Result<Vec<strait_engine::retry::Lifted>, strait_engine::Error> {
        let within = Within {
            repository: address,
            destination,
            object: None,
        };
        Ok(self.retry_within(within).await?.lifted)
    }

    /// `strait retry` within any scope: everything it lifted, cleared and freed.
    pub async fn retry_within(&self, within: Within<'_>) -> Result<Retried, strait_engine::Error> {
        strait_engine::retry::retry(
            &self.config,
            &self.data,
            &(self.connectors)(),
            &self.pacing,
            within,
        )
        .await
    }

    /// The bare cache of acme's `widgets`.
    pub fn cache(&self) -> PathBuf {
        self.dir
            .join("data/git/alpha")
            .join(format!("{}.git", self.origin("widgets").key))
    }

    pub fn work(&self, script: &str) {
        sh(&self.dir.join("work"), script);
    }

    /// A push to acme's widgets a minute later, which the source forge dates on the clock.
    pub fn push(&self, script: &str) {
        self.clock.advance(SignedDuration::from_mins(1));
        self.work(script);
        self.source.pushed("acme", "widgets");
    }

    /// The time on the clock.
    pub fn now(&self) -> Timestamp {
        self.clock.now()
    }

    /// The bare repository of the replica of acme's `widgets`.
    pub fn replica(&self) -> PathBuf {
        self.destination.path("replicas", "widgets")
    }

    /// A commit on the source's `main` and its push, a minute later. Returns the new tip.
    pub fn commit_on_source(&self, what: &str) -> String {
        self.push(&format!(
            "git checkout -q main && echo {what} >> f && git commit -qam {what}
             git push -q {widgets} main",
            widgets = self.source.path("acme", "widgets").display()
        ));
        sh(&self.dir.join("work"), "git rev-parse main")
            .trim()
            .to_string()
    }

    /// Someone other than Strait moves `branch` on the replica to a commit of their own,
    /// straight into the replica's bare repository. Returns that commit.
    pub fn drift(&self, branch: &str, what: &str) -> String {
        self.work(&format!(
            "git checkout -q --detach {branch} && echo {what} >> f && git commit -qam {what}
             git push -q -f {replica} HEAD:refs/heads/{branch}",
            replica = self.replica().display()
        ));
        let commit = sh(&self.dir.join("work"), "git rev-parse HEAD")
            .trim()
            .to_string();
        self.work("git checkout -q main");
        commit
    }

    /// The destination answers `503` to every create at a path ending in `kind` whose body
    /// holds `text`, until it takes writes again.
    pub fn break_creates(&self, kind: &'static str, text: &'static str) {
        self.destination
            .refuse_writes(503, move |method, path, body| {
                method == http::Method::POST && path.ends_with(kind) && body.contains(text)
            });
    }

    /// Every entry of the sync log.
    pub fn log(&self) -> Vec<Logged> {
        SyncLog::open(&self.dir.join("data/log.sqlite"))
            .unwrap()
            .entries()
            .unwrap()
    }

    /// The status of each copy of an object of `kind` in the sync state, in the order of their
    /// objects' keys.
    pub fn statuses(&self, kind: &str) -> Vec<String> {
        let state = rusqlite::Connection::open(self.dir.join("data/state.sqlite")).unwrap();
        let mut statuses = state
            .prepare("SELECT status FROM copies WHERE kind = ?1 ORDER BY CAST(key AS INTEGER)")
            .unwrap();
        let statuses = statuses.query_map([kind], |row| row.get(0)).unwrap();
        statuses.map(Result::unwrap).collect()
    }

    /// The detection cursor of the sync `main` as the state holds it.
    pub fn detection_cursor(&self) -> Option<Vec<u8>> {
        rusqlite::Connection::open(self.dir.join("data/state.sqlite"))
            .unwrap()
            .query_row(
                "SELECT blob FROM detection_cursors WHERE sync = 'main' AND login = 'acme'",
                [],
                |row| row.get(0),
            )
            .ok()
    }

    /// The origin of the source repository `acme/<name>`.
    pub fn origin(&self, name: &str) -> Origin {
        Origin {
            instance: "alpha".into(),
            kind: ObjectKind::Repository,
            key: self.source.get("acme", name).unwrap().id.to_string(),
        }
    }

    /// The Git requests the source forge received since the last call.
    pub fn source_git_requests(&self, seen: &mut usize) -> usize {
        let requests = self.source.requests();
        let git = requests[*seen..]
            .iter()
            .filter(|request| request.path.starts_with("/git/"))
            .count();
        *seen = requests.len();
        git
    }
}

/// The connectors the engine runs: the example connector only, which [`testing::SERVED_BY`]'s
/// binary serves over the wire when it is set.
pub fn registry() -> Registry {
    match testing::served(strait_fake_forge::KIND) {
        Some(session) => Registry::new().with_session(session),
        None => Registry::new().with(strait_fake_forge::manifest, |context| {
            Arc::new(FakeForge::new(context))
        }),
    }
}

/// The connectors for forges whose copies take their source's numbers and dates from an owner
/// of the organization alone, as GitLab's do. No binary serves it: over the wire, it is behind
/// the harness in this process.
pub fn numbering_registry() -> Registry {
    if std::env::var_os(testing::SERVED_BY).is_none() {
        return Registry::new().with(strait_fake_forge::numbering_manifest, |context| {
            Arc::new(FakeForge::numbering(context))
        });
    }
    let start = |context| -> Arc<dyn Connector> { Arc::new(FakeForge::numbering(context)) };
    let session = testing::looped(strait_fake_forge::numbering_manifest(), start);
    Registry::new().with_session(session)
}

/// The sync `main` of a world's configuration.
pub fn main_sync(config: &mut Config) -> &mut Sync {
    config.syncs.get_mut("main").unwrap()
}

/// Runs a shell script in `dir` with a clean Git configuration, and returns its stdout.
pub fn sh(dir: &Path, script: &str) -> String {
    let output = std::process::Command::new("sh")
        .arg("-ec")
        .arg(script)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Ada")
        .env("GIT_AUTHOR_EMAIL", "ada@example.com")
        .env("GIT_COMMITTER_NAME", "Ada")
        .env("GIT_COMMITTER_EMAIL", "ada@example.com")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{script}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// `ref → id` for a repository's refs, all of them.
pub fn refs(repository: &Path) -> BTreeMap<String, String> {
    sh(
        repository,
        "git for-each-ref --format='%(refname) %(objectname)'",
    )
    .lines()
    .map(|line| {
        let (name, id) = line.split_once(' ').unwrap();
        (name.to_string(), id.to_string())
    })
    .collect()
}
