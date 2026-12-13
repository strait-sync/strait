// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The engine against the example connector: a fake-forge organization replicated to
//! another fake forge, on the loopback interface, with time read from a fake clock only
//! (PROTO-34, ticket #10).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use strait_engine::clock::{Clock, FakeClock};
use strait_engine::config::Config;
use strait_engine::sync_log::{Kind, Logged, SyncLog};
use strait_engine::{DataDir, Registry, Report, run_once};
use strait_fake_forge::{FakeForge, Forge};
use strait_sdk::model::{ObjectKind, Origin};

const SOURCE_TOKEN: &str = "fake-SENTINEL-source-token";
const DESTINATION_TOKEN: &str = "fake-SENTINEL-destination-token";

/// The engine's clock at the first run.
const T0: Timestamp = Timestamp::constant(1_780_000_000, 0);

struct World {
    _dir: tempfile::TempDir,
    dir: PathBuf,
    source: Forge,
    destination: Forge,
    clock: FakeClock,
    config: Config,
}

impl World {
    /// The source forge holds the organization `acme`, whose `widgets` has two branches and
    /// two tags, and `ada`'s own repository. The destination holds the organization
    /// `replicas`.
    async fn new() -> World {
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
            [instances.alpha]
            kind = "fake-forge"
            url = "{source_url}"

            [instances.beta]
            kind = "fake-forge"
            url = "{destination_url}"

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
            "#,
            source_url = source.url(),
            destination_url = destination.url(),
            source_token = root.join("source-token").display(),
            destination_token = root.join("destination-token").display(),
        ))
        .unwrap();

        World {
            _dir: dir,
            dir: root,
            source,
            destination,
            clock,
            config,
        }
    }

    async fn run_once(&self) -> Report {
        let data = DataDir::open(&self.dir.join("data")).unwrap();
        let registry = Registry::new().with(strait_fake_forge::manifest, |context| {
            Arc::new(FakeForge::new(context))
        });
        run_once(&self.config, &data, &registry, &self.clock)
            .await
            .unwrap()
    }

    fn work(&self, script: &str) {
        sh(&self.dir.join("work"), script);
    }

    /// A push to acme's widgets a minute later, which the source forge dates on the clock.
    fn push(&self, script: &str) {
        self.clock.advance(SignedDuration::from_mins(1));
        self.work(script);
        self.source.pushed("acme", "widgets");
    }

    /// Every entry of the sync log.
    fn log(&self) -> Vec<Logged> {
        SyncLog::open(&self.dir.join("data/log.sqlite"))
            .unwrap()
            .entries()
            .unwrap()
    }

    /// The origin of the source repository `acme/<name>`.
    fn origin(&self, name: &str) -> Origin {
        Origin {
            instance: "alpha".into(),
            kind: ObjectKind::Repository,
            key: self.source.get("acme", name).unwrap().id.to_string(),
        }
    }

    /// The Git requests the source forge received since the last call.
    fn source_git_requests(&self, seen: &mut usize) -> usize {
        let requests = self.source.requests();
        let git = requests[*seen..]
            .iter()
            .filter(|request| request.path.starts_with("/git/"))
            .count();
        *seen = requests.len();
        git
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_organizations_repositories_and_refs_are_replicated_to_another_fake_forge() {
    let world = World::new().await;

    let report = world.run_once().await;
    assert_eq!(
        report,
        Report {
            repositories: 1,
            provisioned: 1,
            refs_pushed: 4,
            ..Report::default()
        }
    );

    // The replica: private, every feature off, the source's page as its website...
    let replica = world.destination.get("replicas", "widgets").unwrap();
    assert_eq!(replica.visibility, strait_sdk::model::Visibility::Private);
    assert!(replica.features_off);
    assert_eq!(
        replica.website,
        Some(format!("{}acme/widgets", world.source.url()))
    );
    // ...with the source's branches and tags, and Strait's repository marker.
    let source = refs(&world.source.path("acme", "widgets"));
    let mut replicated = refs(&world.destination.path("replicas", "widgets"));
    assert!(replicated.remove("refs/strait/replica").is_some());
    assert_eq!(replicated, source);
    // Only what acme owns: ada's repository stays on the source.
    assert!(world.destination.get("replicas", "dotfiles").is_none());

    // Each forge saw only its own token, and the engine's User-Agent.
    for (forge, token) in [
        (&world.source, SOURCE_TOKEN),
        (&world.destination, DESTINATION_TOKEN),
    ] {
        for request in forge.requests() {
            assert_eq!(request.token.as_deref(), Some(token), "{}", request.path);
            assert!(
                request
                    .user_agent
                    .as_deref()
                    .is_some_and(|agent| agent.starts_with("strait/") || agent.starts_with("git/")),
                "{:?}",
                request.user_agent
            );
        }
    }

    // A push moves and deletes refs, and the next run follows.
    world.push(&format!(
        "git checkout -q main && echo three > f && git commit -qam three
         git push -q {widgets} main :feature",
        widgets = world.source.path("acme", "widgets").display()
    ));
    let report = world.run_once().await;
    assert_eq!((report.refs_pushed, report.refs_deleted), (1, 1));
    let mut replicated = refs(&world.destination.path("replicas", "widgets"));
    replicated.remove("refs/strait/replica");
    assert_eq!(replicated, refs(&world.source.path("acme", "widgets")));
}

/// A ref change the source's last push doesn't show is caught by the daily listing of the
/// refs (GIT-6), on the engine's clock alone.
#[tokio::test(flavor = "multi_thread")]
async fn refs_a_push_date_misses_are_listed_again_after_a_day_on_the_clock() {
    let world = World::new().await;
    world.run_once().await;
    let mut seen = 0;
    world.source_git_requests(&mut seen);

    // The branch moves on the source, and the forge's last push stays where it was.
    world.work(&format!(
        "git checkout -q main && echo missed > f && git commit -qam missed
         git push -q {widgets} main",
        widgets = world.source.path("acme", "widgets").display()
    ));
    let source = refs(&world.source.path("acme", "widgets"));

    world.clock.advance(SignedDuration::from_hours(23));
    let report = world.run_once().await;
    assert_eq!(report.refs_pushed, 0);
    assert_eq!(world.source_git_requests(&mut seen), 0, "not listed yet");

    world.clock.advance(SignedDuration::from_hours(1));
    let report = world.run_once().await;
    assert_eq!(report.refs_pushed, 1);
    assert!(world.source_git_requests(&mut seen) > 0);
    let mut replicated = refs(&world.destination.path("replicas", "widgets"));
    replicated.remove("refs/strait/replica");
    assert_eq!(replicated, source);
}

/// A loss that depends on the object's value is one `degraded` entry for that object, and
/// none for the others (ENG-39, ENG-A11).
#[tokio::test(flavor = "multi_thread")]
async fn a_value_dependent_loss_logs_one_degraded_entry_for_its_object() {
    let world = World::new().await;
    // Its source URL is longer than the website the fake forge keeps.
    let long = "a-repository-whose-name-makes-its-url-too-long";
    world.source.repository("acme", long);

    let report = world.run_once().await;
    assert_eq!((report.provisioned, report.failures), (2, 0));
    assert_eq!(
        world.destination.get("replicas", long).unwrap().website,
        None
    );

    let log = world.log();
    assert_eq!(log.len(), 1, "{log:#?}");
    let entry = &log[0].entry;
    assert_eq!(entry.kind, Kind::Degraded);
    assert_eq!(entry.origin, Some(world.origin(long)));
    assert_eq!(entry.field.as_deref(), Some("signpost"));
    let copy = entry.copy.as_ref().unwrap();
    assert_eq!(
        (copy.sync.as_str(), copy.destination.as_str()),
        ("main", "home")
    );
    assert_eq!(
        copy.key,
        world
            .destination
            .get("replicas", long)
            .unwrap()
            .id
            .to_string()
    );
    assert_eq!(entry.at, T0);
}

/// Runs a shell script in `dir` with a clean Git configuration, and returns its stdout.
fn sh(dir: &Path, script: &str) -> String {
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
fn refs(repository: &Path) -> BTreeMap<String, String> {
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
