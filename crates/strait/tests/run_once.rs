// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `strait run --once` end to end, offline: a GitHub organization's branches and tags
//! replicated to a Forgejo organization (ticket #8).

mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Output;

use support::{FORGEJO_TOKEN, GITHUB_TOKEN, Mock, refs, sh};

const SWEEP: &str = include_str!("fixtures/github-sweep.json");
const USER_AGENT: &str = concat!(
    "strait/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/strait-sync/strait)"
);
/// The origin marker of repository 4242 on the instance `github` (ENG-50).
const MARKER: &str = "strait origin m5uxi2dvmi repository gqzdimq";

struct World {
    _dir: tempfile::TempDir,
    dir: PathBuf,
    github: std::sync::Arc<Mock>,
    forgejo: std::sync::Arc<Mock>,
    github_url: String,
}

impl World {
    async fn new() -> World {
        World::with_destination("").await
    }

    /// A world whose destination section ends with `extra` TOML.
    async fn with_destination(extra: &str) -> World {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        for sub in ["github/acme", "forgejo/replicas", "data"] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
        }
        let events = root.join("events");
        std::fs::write(&events, "").unwrap();

        // The source: branches, an annotated and a lightweight tag, and 1,000 pull refs.
        sh(
            &root,
            "git init -q -b main work
             cd work
             echo one > f && git add f && git commit -qm one
             git tag v0
             echo two > f && git commit -qam two
             git tag -a v1 -m 'release one'
             git checkout -qb feature && echo three > f && git commit -qam three
             git checkout -q main
             git clone -q --bare . ../github/acme/widgets.git
             cd ../github/acme/widgets.git
             feature=$(git rev-parse feature)
             for n in $(seq 1 1000); do echo \"create refs/pull/$n/head $feature\"; done | git update-ref --stdin",
        );

        let sweep: serde_json::Value = serde_json::from_str(SWEEP).unwrap();
        let (github_url, github) =
            support::github(root.join("github"), events.clone(), sweep).await;
        let (forgejo_url, forgejo) = support::forgejo(root.join("forgejo"), events).await;

        std::fs::write(root.join("gh-token"), format!("{GITHUB_TOKEN}\n")).unwrap();
        std::fs::write(
            root.join("strait.toml"),
            format!(
                r#"
                [instances.github]
                kind = "github"
                url = "{github_url}"

                [instances.home]
                kind = "forgejo"
                url = "{forgejo_url}"

                [credentials.gh]
                instance = "github"
                kind = "github-pat"
                token_file = "{token_file}"

                [credentials.fj]
                instance = "home"
                kind = "token"
                token_env = "STRAIT_TEST_FORGEJO_TOKEN"

                [syncs.main]
                source = {{ credential = "gh", org = "acme" }}

                [syncs.main.destinations.home]
                credential = "fj"
                org = "replicas"
                {extra}
                "#,
                token_file = root.join("gh-token").display(),
            ),
        )
        .unwrap();

        World {
            _dir: dir,
            dir: root,
            github,
            forgejo,
            github_url,
        }
    }

    async fn run_once(&self) -> Output {
        tokio::process::Command::new(env!("CARGO_BIN_EXE_strait"))
            .args(["run", "--once", "--config"])
            .arg(self.dir.join("strait.toml"))
            .arg("--data-dir")
            .arg(self.dir.join("data"))
            .env("STRAIT_TEST_FORGEJO_TOKEN", FORGEJO_TOKEN)
            .env("RUST_LOG", "trace")
            .output()
            .await
            .unwrap()
    }

    fn source(&self) -> PathBuf {
        self.dir.join("github/acme/widgets.git")
    }

    fn replica(&self) -> PathBuf {
        self.dir.join("forgejo/replicas/widgets.git")
    }

    fn cache(&self) -> PathBuf {
        self.dir.join("data/git/github/4242.git")
    }

    fn events(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("events"))
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn move_pushed_at(&self, to: &str) {
        let mut sweep = self.github.sweep.lock().unwrap();
        sweep["data"]["organization"]["repositories"]["nodes"][0]["pushedAt"] = to.into();
    }
}

/// The source's branches and tags, without its pull refs.
fn branches_and_tags(repository: &Path) -> BTreeMap<String, String> {
    refs(repository)
        .into_iter()
        .filter(|(name, _)| name.starts_with("refs/heads/") || name.starts_with("refs/tags/"))
        .collect()
}

fn logs(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn assert_success(output: &Output) {
    assert!(output.status.success(), "strait failed:\n{}", logs(output));
}

/// Every request carries Strait's User-Agent, and each forge sees only its own token.
fn assert_requests_clean(world: &World) {
    for (mock, own, other) in [
        (&world.github, GITHUB_TOKEN, FORGEJO_TOKEN),
        (&world.forgejo, FORGEJO_TOKEN, GITHUB_TOKEN),
    ] {
        for request in mock.requests() {
            assert_eq!(
                request
                    .headers
                    .get("user-agent")
                    .map(|v| v.to_str().unwrap()),
                Some(USER_AGENT),
                "{} {}",
                request.method,
                request.path
            );
            assert_eq!(request.token().as_deref(), Some(own), "{}", request.path);
            let everything = format!("{:?} {:?}", request.headers, request.body);
            assert!(!everything.contains(other), "{}", request.path);
        }
    }
}

fn assert_no_token_logged(output: &Output) {
    let logs = logs(output);
    for token in [GITHUB_TOKEN, FORGEJO_TOKEN] {
        assert!(!logs.contains(token), "a log line holds a token");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn run_once_replicates_an_organizations_branches_and_tags() {
    let world = World::new().await;

    // First run: provisioning.
    let output = world.run_once().await;
    assert_success(&output);
    assert_no_token_logged(&output);
    assert_requests_clean(&world);

    // The replica was created private, empty, in the source's object format...
    let creates: Vec<_> = world
        .forgejo
        .requests()
        .into_iter()
        .filter(|r| r.path == "/api/v1/orgs/replicas/repos")
        .collect();
    assert_eq!(creates.len(), 1);
    let option: serde_json::Value = serde_json::from_slice(&creates[0].body).unwrap();
    assert_eq!(option["name"], "widgets");
    assert_eq!(option["private"], true);
    assert_eq!(option["auto_init"], false);
    assert_eq!(option["object_format_name"], "sha1");

    // ...then its settings: every feature off, the source as signposting.
    let edits: Vec<_> = world
        .forgejo
        .requests()
        .into_iter()
        .filter(|r| r.path == "/api/v1/repos/replicas/widgets")
        .collect();
    assert_eq!(edits.len(), 1);
    let option: serde_json::Value = serde_json::from_slice(&edits[0].body).unwrap();
    for feature in [
        "has_actions",
        "has_packages",
        "has_wiki",
        "has_pull_requests",
    ] {
        assert_eq!(option[feature], false, "{feature}");
    }
    assert_eq!(
        option["website"],
        format!("{}acme/widgets", world.github_url)
    );

    // Every GraphQL call carries the global-id header.
    let graphql: Vec<_> = world
        .github
        .requests()
        .into_iter()
        .filter(|r| r.path == "/api/graphql")
        .collect();
    assert_eq!(graphql.len(), 1);
    assert_eq!(graphql[0].headers["x-github-next-global-id"], "1");

    // The order: create, the marker first of all refs, the settings, then the refs.
    let events = world.events();
    assert_eq!(events[0], "api create replicas/widgets");
    assert!(
        events[1].starts_with("ref refs/strait/replica "),
        "{events:?}"
    );
    assert_eq!(events[2], "api edit replicas/widgets");
    let pushed: Vec<_> = events[3..]
        .iter()
        .map(|line| line.split(' ').nth(1).unwrap())
        .collect();
    assert_eq!(
        pushed.len(),
        4,
        "exactly the source's branches and tags: {events:?}"
    );

    // Two pushes in all: the marker alone, then every branch and tag in one (GIT-32).
    let pushes = std::fs::read_to_string(world.dir.join("events.pushes")).unwrap();
    assert_eq!(pushes.lines().count(), 2, "{pushes}");

    // The replica holds exactly the source's branches and tags, and the marker.
    let source = branches_and_tags(&world.source());
    assert_eq!(source.len(), 4);
    let mut expected = source.clone();
    let replica = refs(&world.replica());
    let marker = replica["refs/strait/replica"].clone();
    expected.insert("refs/strait/replica".into(), marker.clone());
    assert_eq!(replica, expected);

    // The marker is an orphan commit whose message is the repository's origin.
    let commit = sh(&world.replica(), &format!("git cat-file -p {marker}"));
    assert!(!commit.contains("\nparent "), "{commit}");
    assert_eq!(commit.lines().last(), Some(MARKER));

    // The cache is bare, in the source's object format, with no pull refs.
    let cache = world.cache();
    assert_eq!(
        sh(&cache, "git rev-parse --is-bare-repository").trim(),
        "true"
    );
    assert_eq!(
        sh(&cache, "git rev-parse --show-object-format").trim(),
        "sha1"
    );
    let mut cached = refs(&cache);
    cached.remove("refs/strait/replica");
    assert_eq!(cached, source);

    // Second run, nothing changed at the source: nothing is pushed or written.
    world.github.clear();
    world.forgejo.clear();
    let before = world.events();
    let output = world.run_once().await;
    assert_success(&output);
    assert_no_token_logged(&output);
    assert_eq!(world.events(), before);
    assert!(
        world.forgejo.requests().is_empty(),
        "{:?}",
        world.forgejo.requests()
    );
    let github: Vec<_> = world
        .github
        .requests()
        .into_iter()
        .map(|r| r.path)
        .collect();
    assert_eq!(
        github,
        ["/api/graphql"],
        "no Git request without a pushedAt move"
    );

    // At the source: a force push, a branch deletion, a tag deletion, a new branch and
    // a branch the destination's hook refuses. On the replica: a branch of its own.
    sh(
        &world.dir,
        "cd work
         git reset -q --hard HEAD~1 && echo rewritten > f && git commit -qam rewritten
         git push -q --force ../github/acme/widgets.git main
         git branch new && git branch blocked
         git push -q ../github/acme/widgets.git new blocked
         git -C ../github/acme/widgets.git branch -D feature
         git -C ../github/acme/widgets.git tag -d v0
         git -C ../forgejo/replicas/widgets.git branch native refs/heads/main",
    );
    let native = refs(&world.replica())["refs/heads/native"].clone();
    world.move_pushed_at("2026-12-02T08:00:00Z");
    world.github.clear();
    world.forgejo.clear();

    let output = world.run_once().await;
    assert_success(&output);
    assert_no_token_logged(&output);
    assert_requests_clean(&world);
    let logged = logs(&output);
    assert!(
        logged.contains("a ref push was refused by the destination"),
        "{logged}"
    );
    // Only the refused ref is refused, though the destination's hook sees the whole push.
    assert!(
        logged.contains("refs_pushed=2 refs_deleted=2 refs_refused=1"),
        "{logged}"
    );
    assert!(
        logged.contains("ref=refs/heads/blocked"),
        "the refused ref is named: {logged}"
    );

    let source = branches_and_tags(&world.source());
    let replica = refs(&world.replica());
    assert_eq!(
        replica["refs/heads/main"], source["refs/heads/main"],
        "forced"
    );
    assert_eq!(replica["refs/heads/new"], source["refs/heads/new"]);
    assert_eq!(replica["refs/tags/v1"], source["refs/tags/v1"]);
    assert!(
        !replica.contains_key("refs/heads/feature"),
        "branch deleted"
    );
    assert!(!replica.contains_key("refs/tags/v0"), "tag deleted");
    assert!(
        !replica.contains_key("refs/heads/blocked"),
        "refused by the hook"
    );
    assert_eq!(replica["refs/heads/native"], native, "untouched");
    assert_eq!(replica["refs/strait/replica"], marker);
    assert!(
        world
            .forgejo
            .requests()
            .iter()
            .all(|r| !r.path.starts_with("/api/")),
        "no API write for a replica that exists"
    );

    // A second writer on the same data directory refuses to start.
    let lock = std::fs::File::options()
        .write(true)
        .open(world.dir.join("data/lock"))
        .unwrap();
    fs4::FileExt::try_lock(&lock).unwrap();
    world.github.clear();
    let output = world.run_once().await;
    assert!(!output.status.success());
    assert!(
        logs(&output).contains("another Strait process holds the data directory's lock"),
        "{}",
        logs(&output)
    );
    assert!(world.github.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_path_a_native_repository_holds_is_not_provisioned_and_left_alone() {
    let world = World::new().await;
    sh(
        &world.dir,
        "git init -q --bare forgejo/replicas/widgets.git
         git -C work push -q ../forgejo/replicas/widgets.git main:refs/heads/native",
    );
    let before = refs(&world.replica());

    let output = world.run_once().await;
    assert_success(&output);
    let logged = logs(&output);
    assert!(
        logged.contains("not provisioned: its path is taken"),
        "{logged}"
    );
    assert!(logged.contains("not_provisioned=1"), "{logged}");
    assert_eq!(
        refs(&world.replica()),
        before,
        "nothing pushed to a native repository"
    );
    assert!(
        world
            .forgejo
            .requests()
            .iter()
            .all(|r| r.method == "POST" && r.path == "/api/v1/orgs/replicas/repos"),
        "only the create was tried"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_destination_with_every_protection_off_gets_no_settings_write() {
    let world = World::with_destination(
        "[syncs.main.destinations.home.protections]
         signposting = false
         features_off = false",
    )
    .await;
    let output = world.run_once().await;
    assert_success(&output);
    let api: Vec<_> = world
        .forgejo
        .requests()
        .into_iter()
        .filter(|r| r.path.starts_with("/api/"))
        .map(|r| format!("{} {}", r.method, r.path))
        .collect();
    assert_eq!(api, ["POST /api/v1/orgs/replicas/repos"]);
    let source = branches_and_tags(&world.source());
    let mut replica = refs(&world.replica());
    assert!(replica.remove("refs/strait/replica").is_some());
    assert_eq!(replica, source);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_response_forgejo_cant_be_read_from_is_unavailable_until_one_reads() {
    let world = World::new().await;
    let state = world.dir.join("data/state.sqlite");
    let since = || -> Option<String> {
        let connection = rusqlite::Connection::open(&state).unwrap();
        connection
            .query_row(
                "SELECT since FROM unreadable_responses WHERE instance = 'home'",
                [],
                |row| row.get(0),
            )
            .ok()
    };

    world
        .forgejo
        .html_once
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let output = world.run_once().await;
    assert!(!output.status.success(), "the repository failed this run");
    let logged = logs(&output);
    assert!(
        logged.contains("a response the connector can't read, treated as unavailable"),
        "{logged}"
    );
    assert!(!logged.contains("forge words"), "no forge text in the log");
    assert!(
        since().is_some(),
        "the run of unreadable responses is recorded"
    );
    assert!(!world.replica().exists());

    let output = world.run_once().await;
    assert_success(&output);
    assert_eq!(since(), None, "a success ends the run");
    let mut replica = refs(&world.replica());
    replica.remove("refs/strait/replica");
    assert_eq!(replica, branches_and_tags(&world.source()));
}
