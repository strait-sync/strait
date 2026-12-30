// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `strait run --once` end to end, offline: a GitHub namespace's branches and tags
//! replicated to a Forgejo namespace, organizations and users alike (tickets #8, #64).

#[path = "run_once/configuration.rs"]
mod configuration;
#[path = "run_once/credentials.rs"]
mod credentials;
mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;

use strait_engine::sync_log::{Kind, SyncLog};
use support::gitlab::{GITLAB_TOKEN, GitLab, MAINTAINER, OWNER, REPORTER};
use support::{FORGEJO_TOKEN, GITHUB_TOKEN, Mock, Owner, refs, sh};

const REPOSITORIES: &str = include_str!("fixtures/github-repositories.json");
const USER_AGENT: &str = concat!(
    "strait/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/strait-sync/strait)"
);
/// The origin marker of repository 4242 on the instance `github` (ENG-50).
const MARKER: &str = "strait origin m5uxi2dvmi repository gqzdimq";

/// A namespace as the configuration names it: its key, `org` or `user`, and its login.
type Named<'a> = (&'a str, &'a str);

/// How a world is configured.
struct Setup<'a> {
    source: Named<'a>,
    destination: Named<'a>,
    /// The login of the account the GitHub PAT is.
    github_account: &'a str,
    /// The login of the account the Forgejo token is.
    forgejo_account: &'a str,
    /// TOML at the end of the destination's section.
    extra: &'a str,
    /// More syncs, appended to the file.
    syncs: &'a str,
}

impl Default for Setup<'_> {
    fn default() -> Self {
        Setup {
            source: ("org", "acme"),
            destination: ("org", "replicas"),
            github_account: "ada",
            forgejo_account: "strait-bot",
            extra: "",
            syncs: "",
        }
    }
}

struct World {
    _dir: tempfile::TempDir,
    dir: PathBuf,
    github: std::sync::Arc<Mock>,
    forgejo: std::sync::Arc<Mock>,
    github_url: String,
    forgejo_url: String,
}

impl World {
    async fn new() -> World {
        World::build(Setup::default()).await
    }

    /// A world whose destination section ends with `extra` TOML.
    async fn with_destination(extra: &str) -> World {
        World::build(Setup {
            extra,
            ..Setup::default()
        })
        .await
    }

    async fn build(setup: Setup<'_>) -> World {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        for sub in ["github/acme", "github/ada", "github/bob", "forgejo", "data"] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
        }
        let events = root.join("events");
        std::fs::write(&events, "").unwrap();

        // acme's widgets: branches, an annotated and a lightweight tag, and 1,000 pull refs.
        // Ada's dotfiles, and Bob's shared, which Ada only collaborates on.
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
             for n in $(seq 1 1000); do echo \"create refs/pull/$n/head $feature\"; done | git update-ref --stdin
             cd ../../..
             for repository in ada/dotfiles bob/shared; do
               git init -q -b main other
               (cd other && echo $repository > f && git add f && git commit -qm init && git tag v1 \
                 && git branch topic)
               git clone -q --bare other github/$repository.git
               rm -rf other
             done",
        );

        let (github_url, github) = support::github(root.join("github"), events.clone()).await;
        let (forgejo_url, forgejo) = support::forgejo(root.join("forgejo"), events).await;
        *github.owners.lock().unwrap() = BTreeMap::from([
            ("acme".into(), Owner::organization(1001, "O_kgDOAAAD6Q")),
            ("ada".into(), Owner::user(583231, "U_kgDOAAjmPw")),
            ("bob".into(), Owner::user(700001, "U_kgDOAAqtgQ")),
        ]);
        *github.repositories.lock().unwrap() = serde_json::from_str(REPOSITORIES).unwrap();
        github
            .tokens
            .lock()
            .unwrap()
            .insert(GITHUB_TOKEN.into(), setup.github_account.into());
        *forgejo.owners.lock().unwrap() = BTreeMap::from([
            ("replicas".into(), Owner::organization(3, "")),
            ("root".into(), Owner::user(1, "")),
            ("strait-bot".into(), Owner::user(4, "")),
            ("ada".into(), Owner::user(5, "")),
        ]);
        forgejo
            .tokens
            .lock()
            .unwrap()
            .insert(FORGEJO_TOKEN.into(), setup.forgejo_account.into());

        std::fs::write(root.join("gh-token"), format!("{GITHUB_TOKEN}\n")).unwrap();
        let (source_key, source_login) = setup.source;
        let (destination_key, destination_login) = setup.destination;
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
                source = {{ credential = "gh", {source_key} = "{source_login}" }}

                [syncs.main.destinations.home]
                credential = "fj"
                {destination_key} = "{destination_login}"
                {extra}

                {syncs}
                "#,
                token_file = root.join("gh-token").display(),
                extra = setup.extra,
                syncs = setup.syncs,
            ),
        )
        .unwrap();

        World {
            _dir: dir,
            dir: root,
            github,
            forgejo,
            github_url,
            forgejo_url,
        }
    }

    /// Runs `strait run --once`. Over every run, every Forgejo request is on the route
    /// list (FJ-A11).
    async fn run_once(&self) -> Output {
        self.strait(&["run", "--once"]).await
    }

    async fn strait(&self, arguments: &[&str]) -> Output {
        let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_strait"))
            .args(arguments)
            .arg("--config")
            .arg(self.dir.join("strait.toml"))
            .arg("--data-dir")
            .arg(self.dir.join("data"))
            .env("STRAIT_TEST_FORGEJO_TOKEN", FORGEJO_TOKEN)
            .env("RUST_LOG", "trace")
            .output()
            .await
            .unwrap();
        assert_on_the_route_list(self);
        output
    }

    /// Replaces `from` in the configuration.
    fn configure(&self, from: &str, to: &str) {
        let file = self.dir.join("strait.toml");
        let before = std::fs::read_to_string(&file).unwrap();
        let after = before.replace(from, to);
        assert_ne!(before, after, "{from}");
        std::fs::write(&file, after).unwrap();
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
        let mut repositories = self.github.repositories.lock().unwrap();
        repositories.get_mut("acme").unwrap()[0]["pushedAt"] = to.into();
    }

    /// The Forgejo API requests, as `METHOD /path` under the API root.
    fn forgejo_api(&self) -> Vec<String> {
        self.forgejo
            .requests()
            .into_iter()
            .filter_map(|r| {
                let path = r.path.split('?').next().unwrap().strip_prefix("/api/v1")?;
                Some(format!("{} {path}", r.method))
            })
            .collect()
    }

    /// The Forgejo requests that write: every API call but a `GET`, and every Git push.
    fn forgejo_writes(&self) -> Vec<String> {
        self.forgejo
            .requests()
            .into_iter()
            .filter(|r| {
                (r.path.starts_with("/api/") && r.method != "GET")
                    || r.path.contains("git-receive-pack")
            })
            .map(|r| format!("{} {}", r.method, r.path))
            .collect()
    }
}

impl World {
    /// Opens issue `number` on acme/widgets, by Ada, updated at `updated_at`.
    fn open_issue(&self, number: u64, title: &str, body: &str, updated_at: &str) {
        let mut issues = self.github.issues.lock().unwrap();
        issues
            .entry("acme/widgets".into())
            .or_default()
            .push(serde_json::json!({
                "id": 900_000 + number,
                "number": number,
                "title": title,
                "body": body,
                "user": {
                    "login": "ada",
                    "id": 583231,
                    "html_url": "https://github.com/ada",
                    "type": "User",
                },
                "state": "open",
                "state_reason": null,
                "locked": false,
                "active_lock_reason": null,
                "assignees": [],
                "labels": [],
                "milestone": null,
                "created_at": "2026-12-02T08:00:00Z",
                "updated_at": updated_at,
                "closed_at": null,
                "comments": 0,
                "reactions": {
                    "total_count": 0, "+1": 0, "-1": 0, "laugh": 0, "hooray": 0,
                    "confused": 0, "heart": 0, "rocket": 0, "eyes": 0,
                },
            }));
    }

    /// Changes acme/widgets' issue `number`.
    fn edit_issue(&self, number: u64, edit: impl FnOnce(&mut serde_json::Value)) {
        let mut issues = self.github.issues.lock().unwrap();
        let issue = issues
            .get_mut("acme/widgets")
            .unwrap()
            .iter_mut()
            .find(|issue| issue["number"] == number)
            .unwrap();
        edit(issue);
    }

    /// Adds the repository `name` to acme, a copy of its widgets with no issue.
    fn add_repository(&self, id: u64, name: &str) {
        sh(
            &self.dir.join("github/acme"),
            &format!("git clone -q --bare widgets.git {name}.git"),
        );
        let mut repositories = self.github.repositories.lock().unwrap();
        let acme = repositories.get_mut("acme").unwrap();
        let mut repository = acme[0].clone();
        repository["databaseId"] = id.into();
        repository["id"] = format!("R_kgDO{id}").into();
        repository["name"] = name.into();
        acme.push(repository);
    }

    /// Transfers acme/widgets' issue `number` to acme's `to`, where it is a new issue, the
    /// number `successor`, created when it was; its old URL redirects to it.
    fn transfer_issue(&self, number: u64, to: &str, successor: u64, at: &str) {
        let mut issues = self.github.issues.lock().unwrap();
        let widgets = issues.get_mut("acme/widgets").unwrap();
        let held = widgets.iter().position(|issue| issue["number"] == number);
        let mut issue = widgets.remove(held.unwrap());
        issue["id"] = (910_000 + successor).into();
        issue["number"] = successor.into();
        issue["updated_at"] = at.into();
        issue["repository_url"] = format!("{}api/v3/repos/acme/{to}", self.github_url).into();
        // Its comments are new ones there too.
        for comment in issue["listed_comments"]
            .as_array_mut()
            .into_iter()
            .flatten()
        {
            comment["id"] = (1_310_000 + successor).into();
            let url = format!("https://api.github.com/repos/acme/{to}/issues/{successor}");
            comment["issue_url"] = url.into();
        }
        issues.entry(format!("acme/{to}")).or_default().push(issue);
        self.github.transferred.lock().unwrap().insert(
            format!("acme/widgets/issues/{number}"),
            format!("acme/{to}/issues/{successor}"),
        );
    }

    /// Adds a comment to the source issue `number`, whose update date it moves.
    fn comment(&self, number: u64, body: &str, at: &str) {
        self.edit_issue(number, |issue| {
            let comment = serde_json::json!({
                "id": 1_300_000 + number,
                "body": body,
                "user": issue["user"],
                "created_at": at,
                "updated_at": at,
                "issue_url": format!("https://api.github.com/repos/acme/widgets/issues/{number}"),
                "reactions": issue["reactions"],
                "minimized": null,
            });
            issue["comments"] = 1.into();
            issue["listed_comments"] = vec![comment].into();
            issue["updated_at"] = at.into();
        });
    }

    /// The replica's issues: number, title, state and body.
    fn copies(&self) -> Vec<(u64, String, String, String)> {
        self.forgejo
            .issues
            .lock()
            .unwrap()
            .get("replicas/widgets")
            .into_iter()
            .flatten()
            .map(|copy| {
                (
                    copy["number"].as_u64().unwrap(),
                    copy["title"].as_str().unwrap().to_string(),
                    copy["state"].as_str().unwrap().to_string(),
                    copy["body"].as_str().unwrap().to_string(),
                )
            })
            .collect()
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

/// The fields an edit's body sets: Forgejo takes a `null` as a field left alone.
fn set_fields(body: &[u8]) -> serde_json::Value {
    let mut fields: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(body).unwrap();
    fields.retain(|_, value| !value.is_null());
    fields.into()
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
    // It says what it sweeps, and each fetch into the cache, which can take minutes on a
    // large repository: the guide's quick start quotes both lines (CLI-31).
    let logged = logs(&output);
    assert!(
        logged.contains("sweep started sync=main repositories=1"),
        "{logged}"
    );
    assert_eq!(
        logged
            .matches("fetching the source repository into the cache")
            .count(),
        1,
        "{logged}"
    );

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

    // ...then its settings: every feature off, the source as signposting; and once its
    // refs are pushed, the source's description and default branch (ENG-62, GIT-15).
    let edits: Vec<_> = world
        .forgejo
        .requests()
        .into_iter()
        .filter(|r| r.path == "/api/v1/repos/replicas/widgets")
        .collect();
    assert_eq!(edits.len(), 2);
    assert_eq!(
        set_fields(&edits[1].body),
        serde_json::json!({ "description": "Widgets for everyone", "default_branch": "main" })
    );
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

    // The probe, then the sweep; every GraphQL call carries the global-id header.
    let graphql: Vec<_> = world
        .github
        .requests()
        .into_iter()
        .filter(|r| r.path == "/api/graphql")
        .collect();
    let queries: Vec<_> = graphql
        .iter()
        .map(|r| {
            assert_eq!(r.headers["x-github-next-global-id"], "1");
            let body: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
            body["query"]
                .as_str()
                .unwrap()
                .split('(')
                .next()
                .unwrap()
                .to_string()
        })
        .collect();
    // The sweep, then the collection listing of what it swept (GH-15).
    assert_eq!(queries, ["query Probe", "query Sweep", "query Collections"]);

    // The order: create, the marker first of all refs, the settings, the refs, then the
    // repository's fields, its default branch pushed by then (GIT-15).
    let events = world.events();
    assert_eq!(events[0], "api create replicas/widgets");
    assert!(
        events[1].starts_with("ref refs/strait/replica "),
        "{events:?}"
    );
    assert_eq!(events[2], "api edit replicas/widgets");
    let (pushed, fields) = events[3..].split_at(events.len() - 5);
    assert_eq!(
        fields,
        ["api edit replicas/widgets", "api topics replicas/widgets"]
    );
    let pushed: Vec<_> = pushed
        .iter()
        .map(|line| {
            line.strip_prefix("ref ")
                .unwrap()
                .split(' ')
                .next()
                .unwrap()
        })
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
    assert_eq!(world.forgejo_writes(), Vec::<String>::new());
    assert_eq!(
        world.forgejo_api(),
        [
            "GET /user",
            "GET /orgs/replicas",
            "GET /users/strait-bot/orgs/replicas/permissions",
            "GET /settings/repository",
            "GET /settings/attachment",
            "GET /version",
            // Each run is a start: the container probe reads the replica's permissions.
            "GET /repos/replicas/widgets"
        ],
        "the probes only"
    );
    let github: Vec<_> = world
        .github
        .requests()
        .into_iter()
        .map(|r| r.path)
        .collect();
    assert_eq!(
        github,
        ["/api/graphql", "/api/graphql", "/api/graphql"],
        "the probe, the sweep and the collection listing, and no Git request without a \
         pushedAt move"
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
        !logged.contains("fetching the source repository into the cache"),
        "a fetch into the cache that's there says nothing: {logged}"
    );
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
            .forgejo_writes()
            .iter()
            .all(|write| !write.contains(" /api/")),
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
    assert_eq!(
        world.forgejo_writes(),
        ["POST /api/v1/orgs/replicas/repos"],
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
        .forgejo_writes()
        .into_iter()
        .filter(|write| write.contains(" /api/"))
        .collect();
    // No settings: only the source's description and topics, which no protection covers.
    assert_eq!(
        api,
        [
            "POST /api/v1/orgs/replicas/repos",
            "PATCH /api/v1/repos/replicas/widgets",
            "PUT /api/v1/repos/replicas/widgets/topics",
        ]
    );
    let fields = world
        .forgejo
        .requests()
        .into_iter()
        .find(|r| r.method == "PATCH")
        .unwrap();
    assert_eq!(
        set_fields(&fields.body),
        serde_json::json!({ "description": "Widgets for everyone", "default_branch": "main" })
    );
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

/// ENG-83, FJ-38: a create Forgejo served and a proxy answered `504` is found by the account
/// that made it, and isn't sent again.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_created_with_no_answer_is_found_on_the_next_run() {
    let world = World::new().await;
    let lost = &world.forgejo.lost_once;
    lost.store(true, std::sync::atomic::Ordering::SeqCst);
    let output = world.run_once().await;
    assert!(!output.status.success(), "the repository failed this run");
    assert!(refs(&world.replica()).is_empty(), "it is there, and empty");

    world.forgejo.clear();
    let output = world.run_once().await;
    assert_success(&output);
    let logged = logs(&output);
    assert!(
        logged.contains("found the replica a create that got no answer made"),
        "{logged}"
    );
    let creates = |write: &String| write == "POST /api/v1/orgs/replicas/repos";
    assert_eq!(
        world
            .forgejo_writes()
            .iter()
            .filter(|it| creates(it))
            .count(),
        0
    );
    let mut replica = refs(&world.replica());
    assert!(replica.remove("refs/strait/replica").is_some());
    assert_eq!(replica, branches_and_tags(&world.source()));
}

/// Every Forgejo API request is on the connector's route list, and none under `/user/` but
/// `GET /user` and `POST /user/repos` (FJ-41).
fn assert_on_the_route_list(world: &World) {
    for request in world.forgejo_api() {
        let (method, path) = request.split_once(' ').unwrap();
        assert!(
            strait_forgejo::route_of(method, path).is_some(),
            "{request} is off the route list"
        );
        if path == "/user" || path.starts_with("/user/") {
            assert!(
                ["GET /user", "POST /user/repos"].contains(&request.as_str()),
                "{request}"
            );
        }
    }
}

/// A sync's or a destination's recorded kind, login and id.
fn recorded(world: &World, query: &str) -> (String, String, Option<i64>) {
    let connection = rusqlite::Connection::open(world.dir.join("data/state.sqlite")).unwrap();
    connection
        .query_row(query, [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
}

fn logged_requests(mock: &Mock) -> Vec<String> {
    mock.requests().into_iter().map(|r| r.path).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn each_pairing_replicates_what_the_source_namespace_owns() {
    // (source, destination, the Forgejo token's account, the source repository, the create)
    let pairings = [
        (
            ("user", "ada"),
            ("user", "ada"),
            "ada",
            "ada/dotfiles",
            "POST /user/repos",
        ),
        (
            ("user", "ada"),
            ("org", "replicas"),
            "strait-bot",
            "ada/dotfiles",
            "POST /orgs/replicas/repos",
        ),
        (
            ("org", "acme"),
            ("user", "ada"),
            "ada",
            "acme/widgets",
            "POST /user/repos",
        ),
    ];
    for (source, destination, forgejo_account, repository, create) in pairings {
        let pairing = format!("{source:?} to {destination:?}");
        let world = World::build(Setup {
            source,
            destination,
            forgejo_account,
            ..Setup::default()
        })
        .await;
        let output = world.run_once().await;
        assert_success(&output);
        assert_no_token_logged(&output);
        assert_requests_clean(&world);

        // One replica, created in the destination namespace, private and empty, with the
        // settings of #8, then its source's description and topics; nothing for the
        // repository the source only collaborates on.
        let name = repository.split_once('/').unwrap().1;
        let replica = world
            .dir
            .join(format!("forgejo/{}/{name}.git", destination.1));
        let writes: Vec<_> = world
            .forgejo_api()
            .into_iter()
            .filter(|request| !request.starts_with("GET "))
            .collect();
        assert_eq!(
            writes,
            [
                create.to_string(),
                format!("PATCH /repos/{}/{name}", destination.1),
                format!("PATCH /repos/{}/{name}", destination.1),
                format!("PUT /repos/{}/{name}/topics", destination.1),
            ],
            "{pairing}"
        );
        let requests = world.forgejo.requests();
        let created = requests.iter().find(|r| r.method == "POST").unwrap();
        let option: serde_json::Value = serde_json::from_slice(&created.body).unwrap();
        assert_eq!(option["name"], name, "{pairing}");
        assert_eq!(option["private"], true, "{pairing}");
        assert_eq!(option["auto_init"], false, "{pairing}");
        let edit = requests.iter().find(|r| r.method == "PATCH").unwrap();
        let option: serde_json::Value = serde_json::from_slice(&edit.body).unwrap();
        assert_eq!(option["has_actions"], false, "{pairing}");
        assert_eq!(
            option["website"],
            format!("{}{repository}", world.github_url),
            "{pairing}"
        );

        // Its branches and tags, and the marker.
        let source_repository = world.dir.join(format!("github/{repository}.git"));
        let mut replicated = refs(&replica);
        assert!(
            replicated.remove("refs/strait/replica").is_some(),
            "{pairing}"
        );
        assert_eq!(
            replicated,
            branches_and_tags(&source_repository),
            "{pairing}"
        );
        let everything: Vec<_> = walk(&world.dir.join("forgejo"));
        assert!(
            everything.iter().all(|path| !path.contains("shared")),
            "{pairing}: a repository the source only collaborates on: {everything:?}"
        );
        assert!(
            logged_requests(&world.github)
                .iter()
                .all(|path| !path.starts_with("/bob/")),
            "{pairing}: never read"
        );

        // The state holds each namespace's kind, login and id.
        let (kind, login) = (
            if source.0 == "org" {
                "organization"
            } else {
                "user"
            },
            source.1,
        );
        let id = if login == "acme" { 1001 } else { 583231 };
        assert_eq!(
            recorded(
                &world,
                "SELECT source_kind, source_login, source_id FROM config_syncs"
            ),
            (kind.to_string(), login.to_string(), Some(id)),
            "{pairing}"
        );
        let (kind, login) = (
            if destination.0 == "org" {
                "organization"
            } else {
                "user"
            },
            destination.1,
        );
        let id = if login == "replicas" { 3 } else { 5 };
        assert_eq!(
            recorded(
                &world,
                "SELECT kind, login, namespace_id FROM config_destinations"
            ),
            (kind.to_string(), login.to_string(), Some(id)),
            "{pairing}"
        );

        // A second run pushes nothing and writes nothing.
        let before = world.events();
        world.forgejo.clear();
        let output = world.run_once().await;
        assert_success(&output);
        assert_eq!(world.events(), before, "{pairing}");
        assert_eq!(world.forgejo_writes(), Vec::<String>::new(), "{pairing}");
    }
}

/// Every file and directory under `dir`, as text.
fn walk(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        found.push(path.display().to_string());
        if path.is_dir() && !path.to_string_lossy().ends_with(".git") {
            found.extend(walk(&path));
        }
    }
    found
}

/// A run whose sync was refused before anything was read: it fails, names why, and the
/// sweep never ran.
fn assert_refused_before_the_sweep(world: &World, output: &Output, why: &str) {
    assert!(!output.status.success());
    let logged = logs(output);
    assert!(logged.contains(why), "{why}\n{logged}");
    let queries: Vec<_> = world
        .github
        .requests()
        .into_iter()
        .filter(|r| r.path == "/api/graphql")
        .map(|r| {
            let body: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
            body["query"].as_str().unwrap().to_string()
        })
        .collect();
    assert_eq!(queries.len(), 1, "the probe only");
    assert!(queries[0].starts_with("query Probe"));
    assert_eq!(world.forgejo_writes(), Vec::<String>::new());
    assert!(walk(&world.dir.join("forgejo")).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_personal_source_is_read_only_with_its_own_users_credential() {
    let world = World::build(Setup {
        source: ("user", "ada"),
        github_account: "bob",
        ..Setup::default()
    })
    .await;
    let output = world.run_once().await;
    assert_refused_before_the_sweep(
        &world,
        &output,
        "syncs.main.source (user) is read only with that user's own credential, and \
         credentials.gh is another account (id 700001)",
    );
    assert!(
        world.forgejo.requests().is_empty(),
        "the source is probed first"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_org_key_naming_a_user_is_refused() {
    let world = World::build(Setup {
        source: ("org", "ada"),
        ..Setup::default()
    })
    .await;
    let output = world.run_once().await;
    assert_refused_before_the_sweep(
        &world,
        &output,
        "syncs.main.source: org names a user, not an organization: name it with user",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_personal_destination_is_written_only_with_its_owners_token() {
    // A site administrator could create there; Strait refuses its token all the same.
    let world = World::build(Setup {
        destination: ("user", "ada"),
        forgejo_account: "root",
        ..Setup::default()
    })
    .await;
    let output = world.run_once().await;
    assert_refused_before_the_sweep(
        &world,
        &output,
        "syncs.main.destinations.home (user) is written only with its owner's own credential, \
         and credentials.fj is another account (id 1)",
    );

    // The owner's token is accepted, with nothing degraded.
    world
        .forgejo
        .tokens
        .lock()
        .unwrap()
        .insert(FORGEJO_TOKEN.into(), "ada".into());
    let output = world.run_once().await;
    assert_success(&output);
    assert!(world.dir.join("forgejo/ada/widgets.git").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_login_that_no_longer_resolves_fails_its_sync_alone_and_changes_nothing() {
    let world = World::build(Setup {
        syncs: r#"
            [syncs.gone]
            source = { credential = "gh", org = "vanished" }
            [syncs.gone.destinations.home]
            credential = "fj"
            org = "replicas"

            [syncs.lost]
            source = { credential = "gh", user = "ada" }
            [syncs.lost.destinations.home]
            credential = "fj"
            org = "missing"
        "#,
        ..Setup::default()
    })
    .await;
    let output = world.run_once().await;
    assert!(!output.status.success());
    let logged = logs(&output);
    assert!(
        logged.contains(
            r#"the sync failed: syncs.gone.source (org "vanished") doesn't resolve; nothing was changed sync=gone"#
        ),
        "{logged}"
    );
    assert!(
        logged.contains(
            r#"the sync failed: syncs.lost.destinations.home (org "missing") doesn't resolve; nothing was changed sync=lost"#
        ),
        "{logged}"
    );
    // The other sync went on.
    assert!(logged.contains("failures=2"), "{logged}");
    let mut replica = refs(&world.replica());
    replica.remove("refs/strait/replica");
    assert_eq!(replica, branches_and_tags(&world.source()));
    assert_eq!(
        walk(&world.dir.join("forgejo")),
        [
            world.dir.join("forgejo/replicas").display().to_string(),
            world.replica().display().to_string()
        ],
        "nothing created for the failed syncs"
    );

    // The source of `main` no longer resolves: never every repository vanished. Nothing is
    // written, and the replica stays as it is.
    world.github.owners.lock().unwrap().remove("acme");
    let before = refs(&world.replica());
    world.forgejo.clear();
    let output = world.run_once().await;
    assert!(!output.status.success());
    let logged = logs(&output);
    assert!(
        logged.contains(
            r#"the sync failed: syncs.main.source (org "acme") doesn't resolve; nothing was changed sync=main"#
        ),
        "{logged}"
    );
    assert_eq!(world.forgejo_writes(), Vec::<String>::new());
    assert_eq!(refs(&world.replica()), before);

    // It resolves for the probe and is gone by the sweep: still never every repository
    // vanished.
    world
        .github
        .owners
        .lock()
        .unwrap()
        .insert("acme".into(), Owner::organization(1001, "O_kgDOAAAD6Q"));
    world
        .github
        .gone_by_the_sweep
        .lock()
        .unwrap()
        .insert("acme".into());
    world.forgejo.clear();
    let output = world.run_once().await;
    assert!(!output.status.success());
    let logged = logs(&output);
    assert!(
        logged.contains(
            r#"the sync failed: syncs.main.source (org "acme") no longer resolves; nothing was changed sync=main"#
        ),
        "{logged}"
    );
    assert_eq!(world.forgejo_writes(), Vec::<String>::new());
    assert_eq!(refs(&world.replica()), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_names_no_user_and_no_account_by_login() {
    // A user source read with another user's PAT, and a user destination written with a
    // site administrator's token: the errors name keys and ids only (ADR 0016).
    for setup in [
        Setup {
            source: ("user", "ada"),
            github_account: "bob",
            ..Setup::default()
        },
        Setup {
            destination: ("user", "ada"),
            forgejo_account: "root",
            ..Setup::default()
        },
    ] {
        let world = World::build(setup).await;
        let output = world.run_once().await;
        assert!(!output.status.success());
        let errors: Vec<_> = logs(&output)
            .lines()
            .filter(|line| line.contains("ERROR") || line.starts_with("strait:"))
            .map(str::to_string)
            .collect();
        assert!(!errors.is_empty());
        for line in errors {
            for login in ["\"ada\"", "\"bob\"", "\"root\""] {
                assert!(!line.contains(login), "{line}");
            }
        }
    }
}

/// Issues end to end, through the GitHub and Forgejo connectors (#20, #21): created in the
/// source's number order with the header block and locked, a pull request left out, a close
/// reason on the fields line, an edit carried with no lock again, and a run with nothing new
/// writes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn run_once_carries_issues_in_order_with_their_edits() {
    let world = World::new().await;
    world.open_issue(1, "First", "One's body", "2026-12-02T10:00:00Z");
    // Updated after the others: the delta read takes it last, and its copy is still second.
    world.open_issue(2, "Second", "Two's body", "2026-12-02T12:00:00Z");
    world.open_issue(3, "Third", "Three's body", "2026-12-02T11:00:00Z");
    world.edit_issue(3, |issue| {
        issue["state"] = "closed".into();
        issue["state_reason"] = "not_planned".into();
        issue["closed_at"] = "2026-12-02T11:00:00Z".into();
    });
    world.open_issue(4, "A pull request", "", "2026-12-02T11:30:00Z");
    world.edit_issue(4, |issue| issue["pull_request"] = serde_json::json!({}));

    let output = world.run_once().await;
    assert_success(&output);
    assert_no_token_logged(&output);
    assert_requests_clean(&world);
    let copies = world.copies();
    let summary: Vec<_> = copies
        .iter()
        .map(|(number, title, state, _)| (*number, title.as_str(), state.as_str()))
        .collect();
    assert_eq!(
        summary,
        [
            (1, "First", "open"),
            (2, "Second", "open"),
            (3, "Third", "closed")
        ]
    );
    let body = &copies[0].3;
    assert!(
        body.starts_with("<!-- strait:attribution -->\n<!-- strait origin m5uxi2dvmi issue "),
        "{body}"
    );
    assert!(
        body.contains(&format!(
            "\nada on GitHub · [source]({}acme/widgets/issues/1) · 2026-12-02\n",
            world.github_url
        )),
        "{body}"
    );
    assert!(body.ends_with("<!-- /strait -->\n\nOne's body"), "{body}");
    assert!(
        copies[2].3.contains("\nClosed as not planned"),
        "{}",
        copies[2].3
    );
    // Each copy is locked by a second call after its create, with the signposting reason
    // Forgejo requires (FJ-22).
    let locks: Vec<_> = world
        .events()
        .into_iter()
        .filter(|event| event.starts_with("api lock "))
        .collect();
    assert_eq!(
        locks,
        (1..=3)
            .map(|number| {
                format!("api lock replicas/widgets#{number} Replica: comment on the source")
            })
            .collect::<Vec<_>>()
    );

    // An edit on the source is carried to its copy, and nothing else is written.
    world.edit_issue(2, |issue| {
        issue["title"] = "Second, edited".into();
        issue["updated_at"] = "2026-12-03T09:00:00Z".into();
    });
    *world.github.date.lock().unwrap() = "Thu, 03 Dec 2026 10:00:00 GMT".into();
    world.forgejo.clear();
    let output = world.run_once().await;
    assert_success(&output);
    assert_eq!(
        world.forgejo_writes(),
        ["PATCH /api/v1/repos/replicas/widgets/issues/2"]
    );
    assert_eq!(world.copies()[1].1, "Second, edited");

    // Nothing new: nothing is written.
    world.forgejo.clear();
    *world.github.date.lock().unwrap() = "Thu, 03 Dec 2026 11:00:00 GMT".into();
    let output = world.run_once().await;
    assert_success(&output);
    assert_eq!(world.forgejo_writes(), Vec::<String>::new());
    // The next delta read starts when GitHub answered the last one, by its own clock, never
    // the local one (GH-41).
    let listings: Vec<String> = world
        .github
        .requests()
        .into_iter()
        .map(|request| request.path)
        .filter(|path| path.starts_with("/api/v3/repos/acme/widgets/issues?"))
        .collect();
    assert!(
        listings
            .last()
            .unwrap()
            .ends_with("&since=2026-12-02T13%3A00%3A00Z"),
        "{listings:?}"
    );
}

/// ENG-53, NEU-13: a title an earlier release wrote, whose wiki link still holds a reference
/// Forgejo links, is written again after the upgrade though its issue didn't change.
#[tokio::test(flavor = "multi_thread")]
async fn a_title_of_an_earlier_rendering_is_written_again() {
    let world = World::new().await;
    world.open_issue(1, "On [[Page !4 notes]]", "", "2026-12-02T10:00:00Z");
    assert_success(&world.run_once().await);
    let written = "On ［[Page ！4 notes]]";
    assert_eq!(world.copies()[0].1, written);

    // As the release of rendering 8 left it: no technique is recorded before the first probe.
    let earlier = "On ［[Page !4 notes]]";
    world
        .forgejo
        .issues
        .lock()
        .unwrap()
        .get_mut("replicas/widgets")
        .unwrap()[0]["title"] = earlier.into();
    rusqlite::Connection::open(world.dir.join("data/state.sqlite"))
        .unwrap()
        .execute_batch(
            "UPDATE copies SET rendering_version = 8, written_fingerprint = 'earlier'
              WHERE kind = 'issue';
             DELETE FROM capabilities WHERE capability GLOB 'neutralisation.*';",
        )
        .unwrap();
    assert_eq!(world.copies()[0].1, earlier);

    *world.github.date.lock().unwrap() = "Thu, 03 Dec 2026 10:00:00 GMT".into();
    assert_success(&world.run_once().await);
    assert_eq!(world.copies()[0].1, written);
    world.forgejo.clear();
    assert_success(&world.run_once().await);
    assert_eq!(world.forgejo_writes(), Vec::<String>::new());
}

/// Ticket #24 (FJ-A7, GH-A11, part): an issue carrying a label and a milestone shows both
/// natively on its Forgejo copy, the label written as it is, never `exclusive`, its colour
/// normalised, and the milestone's due date by the pinned rule; a cleared due date is
/// written as Forgejo's "no date".
#[tokio::test(flavor = "multi_thread")]
async fn an_issue_carrying_a_label_and_a_milestone_shows_both_natively_on_forgejo() {
    let world = World::new().await;
    world.github.labels.lock().unwrap().insert(
        "acme/widgets".into(),
        vec![serde_json::json!({
            "id": 208045947,
            "node_id": "LA_kwDOAAAQkc8AAAAMZbxPuw",
            "name": "area/ui",
            "color": "C5DEF5",
            "default": false,
            "description": null,
            "created_at": "2026-12-01T09:00:00Z",
            "updated_at": "2026-12-01T09:00:00Z",
        })],
    );
    world.github.milestones.lock().unwrap().insert(
        "acme/widgets".into(),
        vec![serde_json::json!({
            "id": 7001,
            "node_id": "MI_kwDOAAAQkc4AAAG9",
            "number": 1,
            "title": "v1.0",
            "description": "The first release",
            "state": "open",
            "created_at": "2026-12-01T09:00:00Z",
            "updated_at": "2026-12-01T09:00:00Z",
            "due_on": "2026-12-24T08:00:00Z",
            "closed_at": null,
        })],
    );
    world.open_issue(1, "Widgets break", "Steps", "2026-12-02T10:00:00Z");
    world.edit_issue(1, |issue| {
        issue["labels"] = world.github.labels.lock().unwrap()["acme/widgets"]
            .clone()
            .into();
        issue["milestone"] = serde_json::json!({ "id": 7001, "number": 1, "title": "v1.0" });
    });

    let output = world.run_once().await;
    assert_success(&output);
    assert_no_token_logged(&output);
    assert_requests_clean(&world);

    // The label and the milestone go before the issue (GIT-28).
    let creates: Vec<_> = world
        .forgejo_writes()
        .into_iter()
        .filter(|write| write.starts_with("POST /api/v1/repos/replicas/widgets/"))
        .collect();
    assert_eq!(
        creates,
        [
            "POST /api/v1/repos/replicas/widgets/labels",
            "POST /api/v1/repos/replicas/widgets/milestones",
            "POST /api/v1/repos/replicas/widgets/issues",
        ]
    );
    let label = world.forgejo.labels.lock().unwrap()["replicas/widgets"][0].clone();
    assert_eq!(label["name"], "area/ui");
    assert_eq!(label["color"], "#c5def5");
    assert!(label["exclusive"].is_null(), "{label}");
    let milestone = world.forgejo.milestones.lock().unwrap()["replicas/widgets"][0].clone();
    assert_eq!(milestone["title"], "v1.0");
    // 08:00 UTC is still the 24th: its last second in UTC.
    assert_eq!(milestone["due_on"], "2026-12-24T23:59:59Z");

    let copy = world.forgejo.issues.lock().unwrap()["replicas/widgets"][0].clone();
    assert_eq!(copy["labels"][0]["id"], label["id"]);
    assert_eq!(copy["milestone"]["id"], milestone["id"]);
    assert!(
        !copy["body"].as_str().unwrap().contains("Milestone:"),
        "{copy}"
    );

    // The due date cleared on GitHub is written as Forgejo's "no date".
    {
        let mut milestones = world.github.milestones.lock().unwrap();
        let milestone = &mut milestones.get_mut("acme/widgets").unwrap()[0];
        milestone["due_on"] = serde_json::Value::Null;
        milestone["updated_at"] = "2026-12-03T09:00:00Z".into();
    }
    *world.github.date.lock().unwrap() = "Thu, 03 Dec 2026 10:00:00 GMT".into();
    world.forgejo.clear();
    let output = world.run_once().await;
    assert_success(&output);
    let edit = world
        .forgejo
        .requests()
        .into_iter()
        .find(|request| request.method == "PATCH" && request.path.contains("/milestones/"))
        .expect("the milestone's copy is edited");
    let option: serde_json::Value = serde_json::from_slice(&edit.body).unwrap();
    assert_eq!(option["due_on"], "9999-12-31T23:59:59Z");
}

/// The issues of a GitLab replica: number, title, state, whether it is locked, and the day it
/// was created.
fn summary(lab: &GitLab) -> Vec<(u64, String, String, bool, String)> {
    lab.issues("widgets")
        .iter()
        .map(|issue| {
            let text = |field: &str| issue[field].as_str().unwrap().to_string();
            (
                issue["iid"].as_u64().unwrap(),
                text("title"),
                text("state"),
                issue["discussion_locked"] == true,
                text("created_at")[..10].to_string(),
            )
        })
        .collect()
}

/// GL-A4: with Owner, an issue keeps its source's number and date, a number someone else's
/// issue holds gives way to the next free one, and a reopen goes through GitLab's lock
/// (GL-21, GL-22, GL-24). A Maintainer's take GitLab's own numbers and dates.
#[tokio::test(flavor = "multi_thread")]
async fn issues_reach_gitlab_with_the_numbers_and_dates_its_role_allows() {
    let run = async |level: u64| {
        let lab = GitLab::serve().await;
        lab.set_level(level);
        let world = World::build(Setup {
            extra: r#"
                [syncs.main.destinations.lab]
                credential = "gl"
                org = "replicas"
                "#,
            syncs: &lab.instance(),
            ..Setup::default()
        })
        .await;
        // The second is a pull request, which leaves a gap.
        world.open_issue(1, "First", "One's body", "2026-12-02T10:00:00Z");
        world.open_issue(3, "Third", "Three's body", "2026-12-02T11:00:00Z");
        world.edit_issue(3, |issue| {
            issue["state"] = "closed".into();
            issue["state_reason"] = "not_planned".into();
            issue["closed_at"] = "2026-12-02T11:00:00Z".into();
        });
        let output = world.run_once().await;
        assert_success(&output);
        (lab, world)
    };
    let issue = |number: u64, title: &str, state: &str, created: &str| {
        (
            number,
            title.to_string(),
            state.to_string(),
            true,
            created.to_string(),
        )
    };
    let (source, today) = ("2026-12-02", "2026-12-23");

    let (lab, _world) = run(MAINTAINER).await;
    let expected = [
        issue(1, "First", "opened", today),
        issue(2, "Third", "closed", today),
    ];
    assert_eq!(summary(&lab), expected);

    let (lab, world) = run(OWNER).await;
    let expected = [
        issue(1, "First", "opened", source),
        issue(3, "Third", "closed", source),
    ];
    assert_eq!(summary(&lab), expected);
    let third = lab.issues("widgets")[1].clone();
    let body = third["description"].as_str().unwrap();
    assert!(body.contains("\nClosed as not planned"), "{body}");
    assert!(body.ends_with("<!-- /strait -->\n\nThree's body"), "{body}");

    lab.open_issue("widgets", "Theirs");
    world.open_issue(4, "Fourth", "Four's body", "2026-12-03T09:00:00Z");
    world.edit_issue(3, |issue| {
        issue["state"] = "open".into();
        issue["state_reason"] = "reopened".into();
        issue["closed_at"] = serde_json::Value::Null;
        issue["updated_at"] = "2026-12-03T09:00:00Z".into();
    });
    *world.github.date.lock().unwrap() = "Thu, 03 Dec 2026 10:00:00 GMT".into();
    lab.clear();
    let output = world.run_once().await;
    assert_success(&output);
    let copies = summary(&lab);
    assert_eq!(copies[1], issue(3, "Third", "opened", source));
    let theirs = &copies[2];
    assert_eq!(
        (theirs.0, theirs.1.as_str(), theirs.3),
        (4, "Theirs", false)
    );
    assert_eq!(copies[3], issue(5, "Fourth", "opened", source));
    assert!(logs(&output).contains("native objects hold issue numbers"));
    let reopen = ["PUT /api/v4/projects/71/issues/3"; 3];
    let create = ["POST /api/v4/projects/71/issues"; 2];
    let mut writes = lab.writes();
    writes.sort();
    assert_eq!(writes, [&create[..], &reopen[..]].concat());

    lab.clear();
    assert_success(&world.run_once().await);
    assert_eq!(lab.writes(), Vec::<String>::new());
}

/// A world that replicates to a GitLab group too.
async fn world_with(lab: &GitLab) -> World {
    World::build(Setup {
        extra: r#"
            [syncs.main.destinations.lab]
            credential = "gl"
            org = "replicas"
            "#,
        syncs: &lab.instance(),
        ..Setup::default()
    })
    .await
}

/// A milestone as GitHub answers it, due on 2026-12-24.
fn milestone(number: u64, title: &str, state: &str) -> serde_json::Value {
    serde_json::json!({
        "id": 7000 + number,
        "node_id": format!("MI_{number}"),
        "number": number,
        "title": title,
        "description": "A release",
        "state": state,
        "created_at": "2026-12-01T09:00:00Z",
        "updated_at": "2026-12-01T09:00:00Z",
        "due_on": "2026-12-24T08:00:00Z",
        "closed_at": (state == "closed").then_some("2026-12-01T09:00:00Z"),
    })
}

/// Each `degraded` and `rejected` entry about GitLab: its kind, what it is of, and its field.
fn told_of_lab(world: &World) -> Vec<(Kind, String, String)> {
    let log = SyncLog::open(&world.dir.join("data/log.sqlite")).unwrap();
    let entries = log
        .entries()
        .unwrap()
        .into_iter()
        .map(|logged| logged.entry);
    let told = entries.filter(|entry| {
        let copy = entry.copy.as_ref();
        matches!(entry.kind, Kind::Degraded | Kind::Rejected)
            && (entry.scope.as_deref() == Some("lab")
                || copy.is_some_and(|copy| copy.destination == "lab"))
    });
    told.map(|entry| {
        let origin = entry.origin.map(|of| format!("{} {}", of.kind, of.key));
        let of = origin.or(entry.scope).unwrap();
        (entry.kind, of, entry.field.unwrap_or_default())
    })
    .collect()
}

/// GL-A6 (part): labels and milestones reach GitLab as the project's own, and its issues carry
/// them. A name with `::` is written with a zero-width space, one `degraded` entry for the
/// label, and reads back as it was: the next run finds no drift. A title a milestone of the
/// group's holds is a `validation` rejection: the issue is written without it and names it in
/// its header, and what GitLab holds nothing of is recorded once for its instance (GL-37).
#[tokio::test(flavor = "multi_thread")]
async fn labels_and_milestones_reach_gitlab_as_the_projects_own() {
    let lab = GitLab::serve().await;
    lab.create_group_milestone("v2.0");
    let world = world_with(&lab).await;
    let label = |id: u64, name: &str, color: &str| {
        serde_json::json!({
            "id": id,
            "node_id": format!("LA_{id}"),
            "name": name,
            "color": color,
            "default": false,
            "description": null,
            "created_at": "2026-12-01T09:00:00Z",
            "updated_at": "2026-12-01T09:00:00Z",
        })
    };
    let labels = vec![
        label(41, "priority::high", "C5DEF5"),
        label(42, "bug", "D73A4A"),
    ];
    let milestones = vec![milestone(1, "v1.0", "closed"), milestone(2, "v2.0", "open")];
    let of_widgets = |objects| BTreeMap::from([("acme/widgets".to_string(), objects)]);
    *world.github.labels.lock().unwrap() = of_widgets(labels.clone());
    *world.github.milestones.lock().unwrap() = of_widgets(milestones.clone());
    world.open_issue(1, "First", "One's body", "2026-12-02T10:00:00Z");
    world.open_issue(2, "Second", "Two's body", "2026-12-02T11:00:00Z");
    for (number, milestone) in [(1, &milestones[0]), (2, &milestones[1])] {
        world.edit_issue(number, |issue| {
            issue["labels"] = labels.clone().into();
            issue["milestone"] = milestone.clone();
        });
    }

    let output = world.run_once().await;
    assert_success(&output);
    // Before the issues (GIT-28), and never on the group (GL-35). A closed milestone is closed
    // after them (GL-37).
    let writes = lab.writes();
    let first = writes.iter().position(|write| write.ends_with("/labels"));
    let expected = [
        "POST /api/v4/projects/71/labels",
        "POST /api/v4/projects/71/labels",
        "POST /api/v4/projects/71/milestones",
        "POST /api/v4/projects/71/milestones",
        "POST /api/v4/projects/71/issues",
        "POST /api/v4/projects/71/issues",
        "PUT /api/v4/projects/71/milestones/601",
        "PUT /api/v4/projects/71/milestones/601",
    ];
    assert_eq!(writes[first.unwrap()..][..expected.len()], expected);

    let copies = lab.labels("widgets");
    let mut names: Vec<_> = copies.iter().map(|copy| copy["name"].clone()).collect();
    names.sort_by_key(|name| name.to_string());
    assert_eq!(names, ["bug", "priority:\u{200B}:high"]);
    let [v1] = &lab.milestones("widgets")[..] else {
        panic!("one milestone is created");
    };
    let told = ["title", "state", "due_date"].map(|field| v1[field].as_str().unwrap());
    assert_eq!(told, ["v1.0", "closed", "2026-12-24"]);
    let issues = lab.issues("widgets");
    for issue in &issues {
        assert_eq!(issue["labels"].as_array().unwrap().len(), 2, "{issue}");
    }
    assert_eq!(issues[0]["milestone"]["id"], v1["id"]);
    assert!(issues[1]["milestone"].is_null(), "{}", issues[1]);
    let headers = [0, 1].map(|at: usize| {
        let body = issues[at]["description"].as_str().unwrap();
        body.contains("Milestone: v2.0") || body.contains("Milestone: v1.0")
    });
    assert_eq!(headers, [false, true]);

    let entry = |kind, of: &str, field: &str| (kind, of.to_string(), field.to_string());
    let expected = [
        entry(Kind::Degraded, "label 41", "name"),
        entry(Kind::Degraded, "lab", "milestone.number"),
        entry(Kind::Degraded, "lab", "milestone.created_at"),
        entry(Kind::Rejected, "milestone 7002", "title"),
        // Told as the milestone is closed.
        entry(Kind::Degraded, "lab", "milestone.closed_at"),
    ];
    assert_eq!(told_of_lab(&world), expected);

    // Nothing changed: nothing is written, or told again.
    lab.clear();
    assert_success(&world.run_once().await);
    assert_eq!(lab.writes(), Vec::<String>::new());
    assert_eq!(told_of_lab(&world), expected);

    // The milestone reopened with no due date, and the label's colour, reach their copies.
    {
        let mut labels = world.github.labels.lock().unwrap();
        let label = &mut labels.get_mut("acme/widgets").unwrap()[0];
        label["color"] = "000000".into();
        label["updated_at"] = "2026-12-03T09:00:00Z".into();
        let mut milestones = world.github.milestones.lock().unwrap();
        let milestone = &mut milestones.get_mut("acme/widgets").unwrap()[0];
        milestone["state"] = "open".into();
        milestone["closed_at"] = serde_json::Value::Null;
        milestone["due_on"] = serde_json::Value::Null;
        milestone["updated_at"] = "2026-12-03T09:00:00Z".into();
    }
    *world.github.date.lock().unwrap() = "Thu, 03 Dec 2026 10:00:00 GMT".into();
    assert_success(&world.run_once().await);
    let mut writes = lab.writes();
    writes.sort();
    let scoped = copies.iter().find(|copy| copy["name"] != "bug").unwrap();
    assert_eq!(
        writes,
        [
            format!("PUT /api/v4/projects/71/labels/{}", scoped["id"]),
            "PUT /api/v4/projects/71/milestones/601".to_string(),
            "PUT /api/v4/projects/71/milestones/601".to_string(),
        ]
    );
    let copies = lab.labels("widgets");
    let edited = copies.iter().find(|copy| copy["id"] == scoped["id"]);
    assert_eq!(edited.unwrap()["color"], "#000000");
    assert_eq!(edited.unwrap()["name"], scoped["name"]);
    let v1 = &lab.milestones("widgets")[0];
    assert_eq!(v1["state"], "active");
    assert!(v1["due_date"].is_null(), "{v1}");
    // The copy was found as Strait left it: its name was no drift, and its loss is told once.
    assert_eq!(told_of_lab(&world), expected);
}

/// ENG-55, ENG-56, GH-25: an account renamed on GitHub has the header of its copies written again
/// on a Forgejo and on a GitLab, and nothing else of them: neither forge is sent another field,
/// nor asked for the labels, and what each then holds is what Strait wrote.
#[tokio::test(flavor = "multi_thread")]
async fn a_renamed_account_has_its_copies_header_alone_written_on_a_forgejo_and_a_gitlab() {
    let lab = GitLab::serve().await;
    let world = world_with(&lab).await;
    // The accounts are checked at a quarter of it: at each run that starts that long after the
    // one before ended.
    let checked_every = Duration::from_millis(250);
    let config = world.dir.join("strait.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, format!("attribution_bound = \"1s\"\n{text}")).unwrap();
    let label = serde_json::json!({
        "id": 42,
        "node_id": "LA_42",
        "name": "bug",
        "color": "D73A4A",
        "default": false,
        "description": null,
        "created_at": "2026-12-01T09:00:00Z",
        "updated_at": "2026-12-01T09:00:00Z",
    });
    let labels = BTreeMap::from([("acme/widgets".to_string(), vec![label.clone()])]);
    *world.github.labels.lock().unwrap() = labels;
    world.open_issue(1, "First", "By ada, for @ada.", "2026-12-02T10:00:00Z");
    world.edit_issue(1, |issue| issue["labels"] = serde_json::json!([label]));
    world.comment(1, "Mine too.", "2026-12-02T10:30:00Z");
    assert_success(&world.run_once().await);

    let texts = || {
        let mut texts: Vec<String> = Vec::new();
        texts.extend(world.copies().into_iter().map(|(_, _, _, body)| body));
        texts.extend(
            world
                .forgejo
                .comments
                .lock()
                .unwrap()
                .iter()
                .map(|(_, _, comment)| comment["body"].as_str().unwrap().to_string()),
        );
        let issues = lab.issues("widgets");
        texts.extend(
            issues
                .iter()
                .map(|issue| issue["description"].as_str().unwrap().to_string()),
        );
        texts.extend(lab.notes("widgets", 1));
        texts
    };
    let before = texts();
    assert_eq!(before.len(), 4, "{before:#?}");

    let rename = async |login: &str| {
        world.edit_issue(1, |issue| {
            issue["user"]["login"] = login.into();
            issue["listed_comments"][0]["user"]["login"] = login.into();
        });
        lab.clear();
        world.github.clear();
        world.forgejo.clear();
        tokio::time::sleep(checked_every).await;
        assert_success(&world.run_once().await);
        let read = world.github.requests();
        assert!(
            !read.iter().any(|request| request.path.contains("/issues")),
            "{login}: no issue is read again"
        );
        let header = format!("\n{login} on GitHub");
        let expected = before
            .iter()
            .map(|text| text.replacen("\nada on GitHub", &header, 1));
        assert_eq!(texts(), expected.collect::<Vec<_>>());
    };
    rename("lovelace").await;

    let written = |requests: Vec<support::Recorded>| {
        let of_issues = requests
            .into_iter()
            .filter(|request| request.path.contains("/issues/") && request.method != "GET");
        of_issues.map(|request| request.body).collect::<Vec<_>>()
    };
    let sent = written(world.forgejo.requests());
    assert_eq!(sent.len(), 2);
    for body in sent {
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        // The client names each field it leaves alone, as null.
        let set = body
            .as_object()
            .unwrap()
            .iter()
            .filter(|(_, value)| !value.is_null());
        assert_eq!(set.map(|(field, _)| field).collect::<Vec<_>>(), ["body"]);
    }
    // GitLab's sends a form, and only the fields it sets.
    let sent = written(lab.requests());
    assert_eq!(sent.len(), 2);
    for (body, field) in sent.iter().zip(["description=", "body="]) {
        let body = std::str::from_utf8(body).unwrap();
        assert!(body.starts_with(field) && !body.contains('&'), "{body}");
    }
    let read = lab.requests();
    let labels = read
        .iter()
        .filter(|request| request.path.contains("/labels/"));
    assert_eq!(labels.count(), 0);

    // Each copy is recorded as it holds it: found so, it is written the same way again.
    rename("countess").await;
}

/// A milestone closed on GitLab whose read back failed is found as it was sent by the next
/// run, which writes nothing: what GitLab holds nothing of is told all the same (GL-37).
#[tokio::test(flavor = "multi_thread")]
async fn a_milestones_losses_are_told_when_its_read_back_failed() {
    let lab = GitLab::serve().await;
    lab.garble_next_milestone();
    let world = world_with(&lab).await;
    let milestones = vec![milestone(1, "v1.0", "closed")];
    *world.github.milestones.lock().unwrap() =
        BTreeMap::from([("acme/widgets".to_string(), milestones)]);
    assert!(!world.run_once().await.status.success());
    assert_eq!(lab.milestones("widgets")[0]["state"], "closed");

    lab.clear();
    assert_success(&world.run_once().await);
    let writes = lab.writes();
    let of_milestones = |write: &&String| write.contains("milestones");
    assert_eq!(writes.iter().find(of_milestones), None);
    let fields = told_of_lab(&world).into_iter().map(|(_, _, field)| field);
    assert_eq!(
        fields.collect::<Vec<_>>(),
        [
            "milestone.number",
            "milestone.created_at",
            "milestone.closed_at"
        ]
    );
}

/// A release of acme/widgets as GitHub answers it, on `tag`, with `assets`.
fn release(id: u64, tag: &str, assets: Vec<serde_json::Value>) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "tag_name": tag,
        "name": format!("Widgets {tag}"),
        "body": "What changed.",
        "draft": false,
        "prerelease": tag == "v0",
        "created_at": "2026-12-01T08:00:00Z",
        "updated_at": "2026-12-01T09:00:00Z",
        "published_at": format!("2026-12-01T0{id}:00:00Z"),
        "author": {
            "login": "ada",
            "id": 583231,
            "html_url": "https://github.com/ada",
            "type": "User",
        },
        "assets": assets,
    })
}

/// GH-A12, GIT-A4, FJ-A5, GL-A5 (parts): a source's releases reach both destinations after
/// their tags, published and never as a draft, the latest and the prerelease told as each forge
/// tells them. An asset's bytes go from the source's signed storage, which gets no token, to a
/// Forgejo attachment and to a GitLab upload with its link. A release turned back into a draft
/// takes its copies with it, their assets and uploads too, and leaves its tag.
#[tokio::test(flavor = "multi_thread")]
async fn releases_and_their_assets_reach_forgejo_and_gitlab() {
    let lab = GitLab::serve().await;
    let world = world_with(&lab).await;
    // Not text, and holding what ends a multipart part.
    let bytes = [&[0, 159, 146, 150][..], b"\r\n--strait-\r\n\xff"].concat();
    std::fs::write(world.dir.join("app.zip"), &bytes).unwrap();
    let digest = sh(&world.dir, "sha256sum app.zip");
    let digest = digest.split_whitespace().next().unwrap();
    let app = serde_json::json!({
        "id": 5001,
        "name": "app.zip",
        "label": "Linux build",
        "state": "uploaded",
        "content_type": "application/zip",
        "size": bytes.len(),
        "digest": format!("sha256:{digest}"),
        "created_at": "2026-12-01T08:30:00Z",
    });
    let (_, storage) = &world.github.storage;
    storage.files.put(5001, bytes.clone());
    let listed = vec![release(1, "v0", Vec::new()), release(2, "v1", vec![app])];
    let of_widgets = |releases| BTreeMap::from([("acme/widgets".to_string(), releases)]);
    *world.github.releases.lock().unwrap() = of_widgets(listed.clone());

    let output = world.run_once().await;
    assert_success(&output);
    assert_no_token_logged(&output);
    assert_requests_clean(&world);
    let asked = storage.requests.lock().unwrap().clone();
    assert_eq!(asked.len(), 2, "once for each destination");
    for request in &asked {
        assert_eq!(request.headers.get("authorization"), None);
        assert_eq!(request.path, "/signed/5001");
    }

    let on_forgejo = || world.forgejo.releases.lock().unwrap()["replicas/widgets"].clone();
    let copies = on_forgejo();
    let told = |release: &serde_json::Value, fields: [&str; 3]| {
        fields.map(|field| release[field].to_string())
    };
    let fields = ["tag_name", "name", "prerelease"];
    assert_eq!(
        [told(&copies[0], fields), told(&copies[1], fields)],
        [
            ["\"v0\"", "\"Widgets v0\"", "true"],
            ["\"v1\"", "\"Widgets v1\"", "false"],
        ]
    );
    for request in world.forgejo.requests() {
        let body = String::from_utf8_lossy(&request.body);
        assert!(!body.contains(r#""draft":true"#), "{body}");
    }
    let attached = &copies[1]["assets"][0];
    assert_eq!(attached["name"], "app.zip");
    let id = attached["id"].as_u64().unwrap();
    assert_eq!(world.forgejo.files.get(id).unwrap(), bytes);
    let body = copies[1]["body"].as_str().unwrap();
    assert!(body.contains("Assets: app.zip (Linux build)"), "{body}");

    let copies = lab.releases();
    let fields = ["tag_name", "name", "released_at"];
    assert_eq!(
        [told(&copies[0], fields), told(&copies[1], fields)],
        [
            ["\"v0\"", "\"Widgets v0\"", "\"2026-12-01T01:00:00Z\""],
            ["\"v1\"", "\"Widgets v1\"", "\"2026-12-01T02:00:00Z\""],
        ]
    );
    let body = copies[0]["description"].as_str().unwrap();
    assert!(body.contains("Pre-release"), "{body}");
    let link = &copies[1]["links"][0];
    assert_eq!(link["name"], "Linux build");
    let url = format!("{}-/project/71/uploads/5ec2e7901/app.zip", lab.url);
    assert_eq!(link["url"], url);
    let direct = link["direct_asset_url"].as_str().unwrap();
    assert!(direct.ends_with("/app.zip"), "{direct}");
    assert_eq!(lab.files().get(901).unwrap(), bytes);

    // Nothing changed: nothing is written, or downloaded, again.
    world.forgejo.clear();
    lab.clear();
    assert_success(&world.run_once().await);
    assert_eq!(world.forgejo_writes(), Vec::<String>::new());
    assert_eq!(lab.writes(), Vec::<String>::new());
    assert_eq!(storage.requests.lock().unwrap().len(), 2);

    let mut drafted = listed;
    drafted[1]["draft"] = true.into();
    drafted[1]["updated_at"] = "2026-12-03T09:00:00Z".into();
    *world.github.releases.lock().unwrap() = of_widgets(drafted);
    *world.github.date.lock().unwrap() = "Thu, 03 Dec 2026 10:00:00 GMT".into();
    assert_success(&world.run_once().await);
    for copies in [on_forgejo(), lab.releases()] {
        let tags: Vec<_> = copies.iter().map(|copy| copy["tag_name"].clone()).collect();
        assert_eq!(tags, ["v0"]);
    }
    assert_eq!(lab.files().get(901), None, "its upload goes too");
    for replica in [&world.replica(), &lab.repository("widgets")] {
        assert!(refs(replica).contains_key("refs/tags/v1"));
    }
}

/// GH-A12, FJ-A6, GL-A5 (parts), SCOPE-20: the attachments an issue's body embeds reach both
/// destinations, their bytes taken with no token from the URL GitHub signs for each in the
/// body's HTML, or from the one it is linked by. Forgejo gets them in the issue's own list and
/// GitLab as project uploads, and each copy links to its own by the URL that lasts. One of a
/// type Forgejo refuses keeps GitHub's link there, and is told once.
#[tokio::test(flavor = "multi_thread")]
async fn attachments_reach_forgejo_and_gitlab() {
    const UUID: &str = "0c5cf0f3-6f0b-4c53-9d7e-1a2b3c4d5e6f";
    let lab = GitLab::serve().await;
    let world = world_with(&lab).await;
    let shot = format!("{}user-attachments/assets/{UUID}", world.github_url);
    let report = format!("{}user-attachments/files/5002/report.pdf", world.github_url);
    let body = format!("Look: ![a shot]({shot})\n\nAnd the [report]({report}).");
    world.open_issue(1, "Widgets break", &body, "2026-12-02T09:00:00Z");
    let signed = format!(
        "{}private-user-images/583231/5001-{UUID}.png?jwt=SENTINEL-signed&X=1",
        world.github_url
    );
    world.edit_issue(1, |issue| {
        let html = format!(
            "<p>Look: <img src=\"{}\"></p>",
            signed.replace('&', "&amp;")
        );
        issue["body_html"] = html.into();
    });
    let bytes = [&[0, 159, 146, 150][..], b"\r\n--strait-\r\n\xff"].concat();
    let (_, storage) = &world.github.storage;
    storage.files.put(5001, bytes.clone());
    storage.files.put(5002, "%PDF");

    let output = world.run_once().await;
    assert_success(&output);
    assert_no_token_logged(&output);
    assert_requests_clean(&world);
    for private in ["SENTINEL", "report.pdf"] {
        assert!(!logs(&output).contains(private), "{}", logs(&output));
    }
    let asked = storage.requests.lock().unwrap().clone();
    assert_eq!(asked.len(), 4, "each once for each destination");
    for request in &asked {
        assert_eq!(request.headers.get("authorization"), None);
    }

    let (_, _, _, copy) = world.copies().remove(0);
    let uuid = "00006100-6f0b-4c53-9d7e-1a2b3c4d5e6f";
    let held = format!("![a shot]({}attachments/{uuid})", world.forgejo_url);
    assert!(copy.contains(&held), "{copy}");
    assert!(copy.contains(&format!("[report]({report})")), "{copy}");
    assert_eq!(world.forgejo.files.get(61).unwrap(), bytes);

    let copy = lab.issues("widgets").remove(0);
    let copy = copy["description"].as_str().unwrap();
    for link in [
        format!("5ec2e7902/{UUID}.png"),
        "5ec2e7901/report.pdf".to_string(),
    ] {
        let link = format!("]({}-/project/71/uploads/{link})", lab.url);
        assert!(copy.contains(&link), "{copy}");
    }
    assert_eq!(lab.files().get(902).unwrap(), bytes);

    let log = SyncLog::open(&world.dir.join("data/log.sqlite")).unwrap();
    let degraded = log.entries().unwrap().into_iter().filter(|logged| {
        logged.entry.kind == Kind::Degraded && logged.entry.field.as_deref() == Some("content_type")
    });
    let told: Vec<_> = degraded
        .map(|logged| {
            let copy = logged.entry.copy.unwrap();
            (logged.entry.origin.unwrap().key, copy.destination)
        })
        .collect();
    let key = "/user-attachments/files/5002/report.pdf".to_string();
    assert_eq!(told, [(key, "home".to_string())]);

    // Nothing changed: nothing is written, or downloaded, again.
    world.forgejo.clear();
    lab.clear();
    assert_success(&world.run_once().await);
    assert_eq!(world.forgejo_writes(), Vec::<String>::new());
    assert_eq!(lab.writes(), Vec::<String>::new());
    assert_eq!(storage.requests.lock().unwrap().len(), 4);
}

/// NEU-A6, ENG-A15: a quick action GitLab ran, told by the line an issue's answer lacks or by
/// a comment's `commands_changes`, fails the run and halts the repository there: its copy is
/// restored once where it has one, and nothing else is written, then or on the next run.
#[tokio::test(flavor = "multi_thread")]
async fn a_quick_action_gitlab_ran_halts_the_repository_there() {
    for comment in [false, true] {
        let lab = GitLab::serve().await;
        let world = World::build(Setup {
            extra: r#"
                [syncs.main.destinations.lab]
                credential = "gl"
                org = "replicas"
                "#,
            syncs: &lab.instance(),
            ..Setup::default()
        })
        .await;
        lab.run_once("/close");
        if comment {
            world.open_issue(1, "First", "One's body", "2026-12-02T10:00:00Z");
            world.comment(1, "Thanks\n/close", "2026-12-02T10:30:00Z");
        } else {
            world.open_issue(1, "First", "Steps\n/close\nDone", "2026-12-02T10:00:00Z");
            world.open_issue(2, "Second", "Two's body", "2026-12-02T11:00:00Z");
        }
        let output = world.run_once().await;
        assert_eq!(output.status.code(), Some(1), "{}", logs(&output));
        assert!(logs(&output).contains("halted: failed escape"));
        let writes = lab.writes();
        let created = writes.iter().position(|write| write.ends_with("/issues"));
        // One restore: GitLab takes the reopening of a locked issue in three requests (GL-24).
        let then = if comment {
            vec!["POST /api/v4/projects/71/issues/1/notes"]
        } else {
            vec!["PUT /api/v4/projects/71/issues/1"; 3]
        };
        assert_eq!(writes[created.unwrap() + 1..], then);
        if !comment {
            let copy = lab.issues("widgets").remove(0);
            assert_eq!(copy["state"], "opened");
            assert_eq!(copy["discussion_locked"], true);
            let body = copy["description"].as_str().unwrap();
            assert!(body.ends_with("Steps\n`/close`\nDone"), "{body}");
        }

        lab.clear();
        assert_success(&world.run_once().await);
        assert_eq!(lab.writes(), Vec::<String>::new());
    }
}

/// ENG-57, GL-24: a restore whose lock GitLab dropped says so, and that the account can't set
/// it, since nothing more is written to put it right.
#[tokio::test(flavor = "multi_thread")]
async fn a_lock_gitlab_dropped_from_a_restore_is_reported() {
    let lab = GitLab::serve().await;
    let world = World::build(Setup {
        extra: r#"
            [syncs.main.destinations.lab]
            credential = "gl"
            org = "replicas"
            "#,
        syncs: &lab.instance(),
        ..Setup::default()
    })
    .await;
    lab.run_once("/close");
    lab.drop_locks();
    world.open_issue(1, "First", "Steps\n/close\nDone", "2026-12-02T10:00:00Z");
    let output = world.run_once().await;
    let logs = logs(&output);
    assert_eq!(output.status.code(), Some(1), "{logs}");
    let copy = lab.issues("widgets").remove(0);
    assert_eq!(copy["discussion_locked"], false);
    let told = |line: &str| line.contains("didn't take") && line.contains("locked");
    assert!(logs.lines().any(told), "{logs}");
    assert!(logs.contains("issue.locked"), "{logs}");

    lab.clear();
    assert_success(&world.run_once().await);
    assert_eq!(lab.writes(), Vec::<String>::new());
}

/// One sync with a Forgejo and a GitLab destination replicates the same repository, refs and
/// issues to both. GitLab's replica gets GitLab's own protections before any of the source's
/// content (SCOPE-4, ENG-23, GL-14, GL-15).
#[tokio::test(flavor = "multi_thread")]
async fn one_sync_replicates_to_a_forgejo_and_a_gitlab_destination() {
    let lab = GitLab::serve().await;
    let world = World::build(Setup {
        extra: r#"
            ceiling = "private"

            [syncs.main.destinations.lab]
            credential = "gl"
            org = "replicas"
            ceiling = "public"
            "#,
        syncs: &lab.instance(),
        ..Setup::default()
    })
    .await;
    world
        .github
        .repositories
        .lock()
        .unwrap()
        .get_mut("acme")
        .unwrap()[0]["visibility"] = "PUBLIC".into();
    world.open_issue(1, "It rattles", "A lot.", "2026-12-02T09:00:00Z");

    let output = world.run_once().await;
    assert_success(&output);
    assert_no_token_logged(&output);
    assert!(!logs(&output).contains(GITLAB_TOKEN));
    let replica = lab.repository("widgets");
    let expected = branches_and_tags(&world.source());
    assert_eq!(branches_and_tags(&world.replica()), expected);
    assert_eq!(branches_and_tags(&replica), expected);
    assert!(refs(&replica).contains_key("refs/strait/replica"));
    // Fetched once for both.
    assert_eq!(
        logs(&output)
            .matches("fetching the source repository into the cache")
            .count(),
        1
    );

    // Created private and with every feature off, protected before it is pushed to, and
    // widened last.
    let project = lab.project("widgets");
    let requests = lab.requests();
    let create = requests
        .iter()
        .find(|request| request.method == "POST" && request.path == "/api/v4/projects")
        .unwrap();
    let create: serde_json::Value = serde_json::from_slice(&create.body).unwrap();
    assert_eq!(create["visibility"], "private");
    assert_eq!(create["repository_object_format"], "sha1");
    for feature in [
        "builds_access_level",
        "pages_access_level",
        "package_registry_access_level",
        "container_registry_access_level",
        "wiki_access_level",
        "merge_requests_access_level",
    ] {
        assert_eq!(create[feature], "disabled", "{feature}");
    }
    let writes = lab.writes();
    let place = |write: &str| {
        let at = writes.iter().position(|sent| sent.starts_with(write));
        at.unwrap_or_else(|| panic!("no {write} among {writes:#?}"))
    };
    let pushes: Vec<usize> = (0..writes.len())
        .filter(|at| writes[*at].contains("git-receive-pack"))
        .collect();
    // The marker first, then what the source holds.
    assert_eq!(pushes.len(), 2, "{writes:#?}");
    assert!(pushes[0] < place("PUT /api/v4/projects/71"));
    assert!(place("POST /api/v4/projects/71/protected_branches") < pushes[1]);
    assert!(place("PUT /api/v4/projects/71/integrations/custom-issue-tracker") < pushes[1]);
    assert_eq!(writes.last().unwrap(), "PUT /api/v4/projects/71");
    assert_eq!(project["visibility"], "public");
    assert_eq!(project["forking_access_level"], "disabled");
    assert_eq!(lab.protected("widgets"), [("main".to_string(), true)]);
    let issues = format!("{}acme/widgets/issues", world.github_url);
    assert_eq!(project["issue_tracker"]["project_url"], issues);
    assert_eq!(
        project["issue_tracker"]["issues_url"],
        format!("{issues}/:id")
    );
    // The issue is copied to both, before GitLab's is widened.
    assert_eq!(world.copies().len(), 1);
    assert_eq!(lab.issues("widgets").len(), 1);
    assert!(pushes[1] < place("POST /api/v4/projects/71/issues"));

    // Each forge sees only its own token.
    for request in &requests {
        let everything = format!("{:?} {:?}", request.headers, request.body);
        for other in [GITHUB_TOKEN, FORGEJO_TOKEN] {
            assert!(!everything.contains(other), "{}", request.path);
        }
    }
    for request in world.forgejo.requests() {
        assert!(!format!("{:?}", request.headers).contains(GITLAB_TOKEN));
    }

    // Nothing changed: nothing is written.
    lab.clear();
    world.forgejo.clear();
    assert_success(&world.run_once().await);
    assert_eq!(lab.writes(), Vec::<String>::new());
    assert_eq!(world.forgejo_writes(), Vec::<String>::new());

    // The default branch is rewritten, then another becomes the default: both follow, and
    // GitLab's protection moves with it.
    sh(
        &world.dir,
        "cd work && git checkout -q main && git commit -q --amend -m rewritten
         git push -q --force ../github/acme/widgets.git main",
    );
    world.move_pushed_at("2026-12-02T10:00:00Z");
    assert_success(&world.run_once().await);
    let expected = branches_and_tags(&world.source());
    assert_eq!(branches_and_tags(&world.replica()), expected);
    assert_eq!(branches_and_tags(&replica), expected);

    sh(
        &world.dir,
        "git -C github/acme/widgets.git symbolic-ref HEAD refs/heads/feature
         git -C github/acme/widgets.git update-ref -d refs/heads/main",
    );
    world.move_pushed_at("2026-12-02T11:00:00Z");
    world
        .github
        .repositories
        .lock()
        .unwrap()
        .get_mut("acme")
        .unwrap()[0]["defaultBranchRef"]["name"] = "feature".into();
    for _ in 0..2 {
        assert_success(&world.run_once().await);
    }
    assert_eq!(
        branches_and_tags(&replica),
        branches_and_tags(&world.source())
    );
    assert_eq!(lab.project("widgets")["default_branch"], "feature");
    assert_eq!(lab.protected("widgets"), [("feature".to_string(), true)]);
}

/// Relations read from GitHub reach both destinations as the header block's relations line, on
/// both ends, a target with a copy as a native reference (ticket #35: SCOPE-19, ENG-49, GH-19).
#[tokio::test]
async fn relations_reach_a_forgejo_and_a_gitlab_destination_as_text() {
    let lab = GitLab::serve().await;
    let world = world_with(&lab).await;
    for (number, title) in [(1, "Epic"), (2, "Task"), (3, "Copy")] {
        world.open_issue(number, title, "Text.", "2026-12-02T09:00:00Z");
    }
    let id = |number: u64| {
        world.github.issues.lock().unwrap()["acme/widgets"]
            .iter()
            .find(|issue| issue["number"] == number)
            .unwrap()["id"]
            .clone()
    };
    let (epic, task) = (id(1), id(2));
    world.edit_issue(2, |issue| {
        issue["listed_relations"] = serde_json::json!({ "parent": epic, "relatesTo": [epic] });
    });
    world.edit_issue(3, |issue| {
        issue["listed_relations"] = serde_json::json!({
            "duplicateOf": task,
            "blockedBy": [epic, task],
        });
    });
    assert_success(&world.run_once().await);

    let on_forgejo: Vec<String> = world.copies().into_iter().map(|copy| copy.3).collect();
    let on_gitlab: Vec<String> = lab
        .issues("widgets")
        .iter()
        .map(|copy| copy["description"].as_str().unwrap().to_string())
        .collect();
    for bodies in [on_forgejo, on_gitlab] {
        let lines = [
            "Sub-issues: #2 · Blocks #3 · Relates to #2",
            "Sub-issue of #1 · Blocks #3 · Relates to #1",
            "Blocked by #1, #2 · Duplicate of #2",
        ];
        assert_eq!(bodies.len(), 3);
        for line in lines {
            let shown = format!("\n{line}\n<!-- /strait -->");
            assert!(
                bodies.iter().any(|body| body.contains(&shown)),
                "{line}: {bodies:#?}"
            );
        }
    }
}

/// An issue transferred on GitHub to another repository of the organization: on both destinations
/// its successor is copied there, and its old copy is a closed, locked stub that points at the
/// successor's, without the comments that went with it (ticket #38: ENG-69, GH-22, FJ-25,
/// GL-24, GL-27).
#[tokio::test(flavor = "multi_thread")]
async fn a_transferred_issue_leaves_a_stub_that_points_at_its_successor_s_copy() {
    let lab = GitLab::serve().await;
    let world = world_with(&lab).await;
    world.add_repository(4244, "gadgets");
    world.open_issue(1, "Kept", "See #2.", "2026-12-02T09:00:00Z");
    world.open_issue(2, "Transferred", "SENTINEL-BODY", "2026-12-02T09:00:00Z");
    world.comment(2, "SENTINEL-COMMENT", "2026-12-02T09:30:00Z");
    assert_success(&world.run_once().await);
    let on_forgejo = |repository: &str, number: u64| {
        let comments = world.forgejo.comments.lock().unwrap();
        let held = comments.iter().filter(|(of, on, _)| {
            *of == format!("replicas/{repository}") && *on == number.to_string()
        });
        held.count()
    };
    assert_eq!(on_forgejo("widgets", 2), 1);
    assert_eq!(lab.notes("widgets", 2).len(), 1);

    world.transfer_issue(2, "gadgets", 1, "2026-12-03T09:00:00Z");
    *world.github.date.lock().unwrap() = "Thu, 03 Dec 2026 10:00:00 GMT".into();
    // The second renders the pointer again, once the successor's copy is there.
    for _ in 0..2 {
        assert_success(&world.run_once().await);
    }
    assert_eq!([on_forgejo("widgets", 2), on_forgejo("gadgets", 1)], [0, 1]);
    assert_eq!(lab.notes("widgets", 2), Vec::<String>::new());
    assert_eq!(lab.notes("gadgets", 1).len(), 1);

    let on_forgejo = |repository: &str, number: u64| {
        let issues = world.forgejo.issues.lock().unwrap();
        let mut copies = issues[&format!("replicas/{repository}")].iter();
        let copy = copies.find(|copy| copy["number"] == number).unwrap();
        (
            copy["title"].clone(),
            copy["state"].clone(),
            copy["is_locked"].clone(),
            copy["body"].as_str().unwrap().to_string(),
        )
    };
    let on_gitlab = |repository: &str, number: u64| {
        let copies = lab.issues(repository);
        let mut copies = copies.iter();
        let copy = copies.find(|copy| copy["iid"] == number).unwrap();
        (
            copy["title"].clone(),
            copy["state"].clone(),
            copy["discussion_locked"].clone(),
            copy["description"].as_str().unwrap().to_string(),
        )
    };
    for (stub, successor, naming) in [
        (
            on_forgejo("widgets", 2),
            on_forgejo("gadgets", 1),
            on_forgejo("widgets", 1),
        ),
        (
            on_gitlab("widgets", 2),
            on_gitlab("gadgets", 1),
            on_gitlab("widgets", 1),
        ),
    ] {
        let (title, state, locked, body) = stub;
        assert_eq!(title, "Deleted at the source");
        assert_eq!((state, locked), ("closed".into(), true.into()));
        assert!(
            body.ends_with(" -->\n<!-- /strait -->\n\nThis issue was moved to replicas/gadgets#1."),
            "{body}"
        );
        assert_eq!(successor.0, "Transferred");
        assert!(
            naming.3.ends_with("See replicas/gadgets#1."),
            "{}",
            naming.3
        );
    }

    world.forgejo.clear();
    lab.clear();
    assert_success(&world.run_once().await);
    assert_eq!(world.forgejo_writes(), Vec::<String>::new());
    assert_eq!(lab.writes(), Vec::<String>::new());
}

/// What is deleted on GitHub goes from both destinations: a comment after the file it embeds
/// where the forge would keep one, a file no text embeds any more, a release with its asset, a
/// milestone and a label. A label someone's own issue on the replica carries stays there, off
/// Strait's copies, says it was deleted, and is told once (ticket #39: ENG-73, ENG-74, FJ-30,
/// FJ-34, GL-33, GL-38).
#[tokio::test(flavor = "multi_thread")]
async fn what_is_deleted_at_the_source_goes_from_a_forgejo_and_a_gitlab() {
    let lab = GitLab::serve().await;
    let world = world_with(&lab).await;
    let label = |id: u64, name: &str| {
        serde_json::json!({
            "id": id,
            "node_id": format!("LA_{id}"),
            "name": name,
            "color": "C5DEF5",
            "default": false,
            "description": null,
            "created_at": "2026-12-01T09:00:00Z",
            "updated_at": "2026-12-01T09:00:00Z",
        })
    };
    let of_widgets = |objects| BTreeMap::from([("acme/widgets".to_string(), objects)]);
    let labels = vec![label(41, "bug"), label(42, "stale")];
    let v1 = milestone(1, "v1.0", "open");
    *world.github.labels.lock().unwrap() = of_widgets(labels.clone());
    *world.github.milestones.lock().unwrap() = of_widgets(vec![v1.clone()]);
    let bytes = b"PNG".to_vec();
    std::fs::write(world.dir.join("app.zip"), &bytes).unwrap();
    let digest = sh(&world.dir, "sha256sum app.zip");
    let digest = digest.split_whitespace().next().unwrap();
    let app = serde_json::json!({
        "id": 5001,
        "name": "app.zip",
        "label": null,
        "state": "uploaded",
        "content_type": "application/zip",
        "size": bytes.len(),
        "digest": format!("sha256:{digest}"),
        "created_at": "2026-12-01T08:30:00Z",
    });
    let (_, storage) = &world.github.storage;
    for id in [5001, 5002, 5003] {
        storage.files.put(id, bytes.clone());
    }
    *world.github.releases.lock().unwrap() = of_widgets(vec![release(1, "v1", vec![app])]);
    let file = |id: u64| {
        let root = &world.github_url;
        format!("[a shot]({root}user-attachments/files/{id}/shot.png)")
    };
    world.open_issue(1, "Widgets break", &file(5002), "2026-12-02T09:00:00Z");
    world.edit_issue(1, |issue| {
        issue["labels"] = labels.clone().into();
        issue["milestone"] = v1;
    });
    world.comment(1, &file(5003), "2026-12-02T09:30:00Z");
    assert_success(&world.run_once().await);
    let id_of = |held: &[serde_json::Value], name: &str| {
        let mut held = held.iter();
        let label = held.find(|label| label["name"] == name);
        label.map(|label| label["id"].as_u64().unwrap())
    };
    let on_forgejo = || world.forgejo.labels.lock().unwrap()["replicas/widgets"].clone();
    let [bug, stale] = ["bug", "stale"].map(|name| id_of(&on_forgejo(), name).unwrap());
    let [lab_bug, lab_stale] = ["bug", "stale"].map(|name| id_of(&lab.labels("widgets"), name));

    // Someone's own issue on each replica carries `bug`.
    {
        let mut issues = world.forgejo.issues.lock().unwrap();
        let widgets = issues.get_mut("replicas/widgets").unwrap();
        let mut theirs = widgets[0].clone();
        theirs["id"] = 900.into();
        theirs["number"] = 2.into();
        theirs["title"] = "Theirs".into();
        theirs["state"] = "closed".into();
        theirs["labels"] = serde_json::json!([{ "id": bug, "name": "bug", "color": "c5def5" }]);
        theirs["milestone"] = serde_json::Value::Null;
        widgets.push(theirs);
    }
    lab.open_issue("widgets", "Theirs");
    lab.carry_label("widgets", 2, "bug");

    // GitHub takes the labels and the milestone it deletes off its issues.
    world.edit_issue(1, |issue| {
        issue["labels"] = serde_json::json!([]);
        issue["milestone"] = serde_json::Value::Null;
        issue["body"] = "No shot any more.".into();
        issue["comments"] = 0.into();
        issue["listed_comments"] = serde_json::json!([]);
        issue["updated_at"] = "2026-12-03T09:00:00Z".into();
    });
    *world.github.labels.lock().unwrap() = of_widgets(Vec::new());
    *world.github.milestones.lock().unwrap() = of_widgets(Vec::new());
    *world.github.releases.lock().unwrap() = of_widgets(Vec::new());
    *world.github.date.lock().unwrap() = "Thu, 03 Dec 2026 10:00:00 GMT".into();
    world.forgejo.clear();
    lab.clear();
    let output = world.run_once().await;
    assert_success(&output);
    assert_no_token_logged(&output);
    assert_requests_clean(&world);

    let deleted = |writes: Vec<String>| {
        let deleted = writes.into_iter().filter_map(|write| {
            let path = write.strip_prefix("DELETE /api/")?;
            // Each forge's own root of the replica.
            let path = path.strip_prefix("v1/repos/replicas/widgets/");
            Some(
                path.unwrap_or(&write["DELETE /api/v4/projects/71/".len()..])
                    .to_string(),
            )
        });
        deleted.collect::<Vec<_>>()
    };
    let gone = deleted(world.forgejo_writes());
    let at = |path: &str| {
        let found = gone.iter().position(|gone| gone == path);
        found.unwrap_or_else(|| panic!("{path} isn't deleted: {gone:?}"))
    };
    // Forgejo would keep a file whose comment goes first (FJ-30).
    assert!(at("issues/comments/1301/assets/63") < at("issues/comments/1301"));
    at("issues/1/assets/62");
    at(&format!("labels/{stale}"));
    at("milestones/21");
    assert_eq!(
        gone.iter()
            .filter(|gone| gone.starts_with("releases/"))
            .count(),
        1
    );
    assert_eq!(gone.len(), 6, "{gone:?}");
    let kept = on_forgejo();
    assert_eq!(id_of(&kept, "bug"), Some(bug));
    assert_eq!(
        (kept.len(), &kept[0]["description"]),
        (1, &"This label was deleted at the source.".into())
    );
    assert!(world.forgejo.comments.lock().unwrap().is_empty());
    for id in [61, 62, 63] {
        assert_eq!(world.forgejo.files.get(id), None, "{id}");
    }
    let carried = |issue: &serde_json::Value| issue["labels"].as_array().unwrap().len();
    {
        let issues = world.forgejo.issues.lock().unwrap();
        let [ours, theirs] = &issues["replicas/widgets"][..] else {
            panic!("two issues");
        };
        assert_eq!((carried(ours), carried(theirs)), (0, 1));
        assert!(ours["milestone"].is_null());
    }

    let gone = deleted(lab.writes());
    let held = lab.labels("widgets");
    assert_eq!(id_of(&held, "bug"), lab_bug);
    assert_eq!(
        (held.len(), &held[0]["description"]),
        (1, &"This label was deleted at the source.".into())
    );
    assert!(
        gone.contains(&format!("labels/{}", lab_stale.unwrap())),
        "{gone:?}"
    );
    assert_eq!(lab.milestones("widgets"), Vec::<serde_json::Value>::new());
    assert_eq!(lab.releases(), Vec::<serde_json::Value>::new());
    assert_eq!(lab.notes("widgets", 1), Vec::<String>::new());
    for id in [901, 902, 903] {
        assert_eq!(lab.files().get(id), None, "{id}: {gone:?}");
    }
    let issues = lab.issues("widgets");
    assert_eq!((carried(&issues[0]), carried(&issues[1])), (0, 1));

    let log = SyncLog::open(&world.dir.join("data/log.sqlite")).unwrap();
    let natives = log.entries().unwrap().into_iter().filter_map(|logged| {
        let entry = logged.entry;
        let of = (entry.origin?.key, entry.copy?.destination, entry.before);
        (entry.kind == Kind::NativeObjectFound).then_some(of)
    });
    let mut natives: Vec<_> = natives.collect();
    natives.sort();
    let of = |destination: &str| ("41".into(), destination.to_string(), Some("issue 2".into()));
    assert_eq!(natives, [of("home"), of("lab")]);

    // Nothing more is written, nor asked of the kept label the same day.
    world.forgejo.clear();
    lab.clear();
    assert_success(&world.run_once().await);
    assert_eq!(world.forgejo_writes(), Vec::<String>::new());
    assert_eq!(lab.writes(), Vec::<String>::new());
    let asked = world.forgejo_api();
    let listing = "GET /repos/replicas/widgets/issues".to_string();
    assert!(!asked.contains(&listing), "{asked:?}");
}

/// The role of Strait's account decides whether a GitLab group is a destination at all: below
/// Maintainer it is refused, and a Maintainer that isn't Owner is refused under a ceiling
/// above private, each naming the role, with nothing written and the other destination
/// served. Under a private one, a Maintainer's replica is complete (GL-7, GL-A2, SCOPE-3).
#[tokio::test(flavor = "multi_thread")]
async fn a_gitlab_group_takes_a_maintainer_under_a_private_ceiling_and_nothing_below() {
    let run = |level: u64, ceiling: &'static str| async move {
        let lab = GitLab::serve().await;
        lab.set_level(level);
        let world = World::build(Setup {
            extra: &format!(
                r#"
                [syncs.main.destinations.lab]
                credential = "gl"
                org = "replicas"
                ceiling = "{ceiling}"
                "#
            ),
            syncs: &lab.instance(),
            ..Setup::default()
        })
        .await;
        let output = world.run_once().await;
        assert!(world.forgejo.holds("replicas/widgets"));
        (lab, world, output)
    };
    for (level, ceiling, refusal) in [
        (
            REPORTER,
            "private",
            "that takes Maintainer or higher, and its role is Reporter",
        ),
        (
            MAINTAINER,
            "public",
            "an Owner of the organization, and its role is Maintainer",
        ),
    ] {
        let (lab, _world, output) = run(level, ceiling).await;
        assert_eq!(output.status.code(), Some(1), "{}", logs(&output));
        assert!(logs(&output).contains(refusal), "{}", logs(&output));
        assert_eq!(lab.writes(), Vec::<String>::new());
    }

    let (lab, world, output) = run(MAINTAINER, "private").await;
    assert_success(&output);
    let source = branches_and_tags(&world.source());
    assert_eq!(branches_and_tags(&lab.repository("widgets")), source);
    assert_eq!(lab.project("widgets")["visibility"], "private");
    let (lab, _world, output) = run(OWNER, "public").await;
    assert_success(&output);
    assert!(lab.holds("widgets"));
}

/// `strait replica delete` names the page of a replica and deletes it, on Forgejo and on
/// GitLab: a repository its source deleted leaves nothing behind (CLI-21, FJ-6, GL-20).
#[tokio::test(flavor = "multi_thread")]
async fn the_replicas_of_a_deleted_source_are_deleted_on_a_forgejo_and_on_a_gitlab() {
    let lab = GitLab::serve().await;
    let world = World::build(Setup {
        extra: r#"
            [syncs.main.destinations.lab]
            credential = "gl"
            org = "replicas"
            "#,
        syncs: &lab.instance(),
        ..Setup::default()
    })
    .await;
    assert_success(&world.run_once().await);
    lab.project("widgets");
    world
        .github
        .repositories
        .lock()
        .unwrap()
        .get_mut("acme")
        .unwrap()
        .clear();
    assert_success(&world.run_once().await);

    for (destination, page) in [
        ("home", format!("{}replicas/widgets", world.forgejo_url)),
        ("lab", format!("{}replicas/widgets", lab.url)),
    ] {
        let delete = [
            "replica",
            "delete",
            "acme/widgets",
            "--destination",
            destination,
            "--yes",
        ];
        let output = world.strait(&delete).await;
        assert_success(&output);
        let shown = String::from_utf8_lossy(&output.stdout);
        assert!(shown.contains(&format!("({page})")), "{shown}");
        let again = world.strait(&delete).await;
        assert_eq!(again.status.code(), Some(3), "forgotten: {}", logs(&again));
    }
    assert!(!lab.holds("widgets"));
    assert!(!world.forgejo.holds("replicas/widgets"));
}
