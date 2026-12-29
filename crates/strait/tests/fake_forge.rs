// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The `strait` binary with the example connector: a fake-forge organization's repositories
//! and refs replicated to another fake forge with no network (PROTO-34, ticket #10),
//! `strait refs purge` on what it kept (ticket #11), `strait replica keep|delete` on
//! an orphaned replica (ticket #16), and `strait retry` on a token lacking a scope (ticket
//! #27).

// The offline GitHub and Forgejo there go unused here.
#[allow(dead_code)]
mod support;

use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use strait_engine::clock::{Clock, SystemClock};
use strait_engine::sync_log::{Kind, SyncLog};
use strait_fake_forge::Forge;
use strait_sdk::pins::Template;
use support::{refs, sh};

const SOURCE_TOKEN: &str = "fake-SENTINEL-source-token";
const DESTINATION_TOKEN: &str = "fake-SENTINEL-destination-token";

/// An address nothing answers on (RFC 5737): every proxy points there, so a request that
/// would leave the host fails, and only the loopback interface is reached directly.
const NOWHERE: &str = "http://192.0.2.1:9";

/// Two fake forges, a configuration replicating acme's repositories `widgets` and
/// `gadgets` from one to the other, and a data directory.
struct Deployment {
    _dir: tempfile::TempDir,
    root: PathBuf,
    source: Forge,
    destination: Forge,
}

impl Deployment {
    async fn new() -> Deployment {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        // The binary reads the system's clock, and so do the forges.
        let clock = || move || SystemClock.now();
        let source = Forge::serve(root.join("source"), clock()).await;
        source.organization("acme");
        source.user("ada", SOURCE_TOKEN);
        let widgets = source.repository("acme", "widgets");
        let gadgets = source.repository("acme", "gadgets");
        let destination = Forge::serve(root.join("destination"), clock()).await;
        destination.organization("replicas");
        destination.user("strait-bot", DESTINATION_TOKEN);
        sh(
            &root,
            &format!(
                "git init -q -b main work
                 cd work
                 echo one > f && git add f && git commit -qm one
                 git tag -a v1 -m 'release one'
                 git checkout -qb feature && echo two > f && git commit -qam two
                 git push -q {widgets} main feature v1
                 git push -q {gadgets} main",
                widgets = widgets.display(),
                gadgets = gadgets.display(),
            ),
        );
        source.pushed("acme", "widgets");
        source.pushed("acme", "gadgets");

        std::fs::write(root.join("source-token"), format!("{SOURCE_TOKEN}\n")).unwrap();
        std::fs::write(
            root.join("strait.toml"),
            format!(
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
                token_file = "{token_file}"

                [credentials.bot]
                instance = "beta"
                kind = "token"
                token_env = "STRAIT_TEST_DESTINATION_TOKEN"

                [syncs.main]
                source = {{ credential = "ada", org = "acme" }}

                [syncs.main.destinations.home]
                credential = "bot"
                org = "replicas"
                "#,
                source_url = source.url(),
                destination_url = destination.url(),
                token_file = root.join("source-token").display(),
            ),
        )
        .unwrap();
        Deployment {
            _dir: dir,
            root,
            source,
            destination,
        }
    }

    /// Runs `strait <args>` on the deployment, with no network and no terminal.
    async fn strait(&self, args: &[&str]) -> Output {
        self.command(args).output().await.unwrap()
    }

    /// `strait <args>` on the deployment, with no network and no terminal, to run.
    fn command(&self, args: &[&str]) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_strait"));
        command
            .args(args)
            .arg("--config")
            .arg(self.root.join("strait.toml"))
            .arg("--data-dir")
            .arg(self.root.join("data"))
            .env("STRAIT_TEST_DESTINATION_TOKEN", DESTINATION_TOKEN)
            .env("RUST_LOG", "trace")
            .envs(
                ["http_proxy", "https_proxy", "all_proxy"]
                    .into_iter()
                    .flat_map(|name| [(name.to_string(), NOWHERE), (name.to_uppercase(), NOWHERE)]),
            )
            .env("no_proxy", "127.0.0.1")
            .env("NO_PROXY", "127.0.0.1")
            .stdin(Stdio::null());
        command
    }

    /// `strait run --once`, which must succeed.
    async fn run_once(&self) {
        let output = self.strait(&["run", "--once"]).await;
        assert!(output.status.success(), "strait failed:\n{}", logs(&output));
    }

    fn work(&self) -> PathBuf {
        self.root.join("work")
    }

    /// The source's id of `acme/<name>`.
    fn id(&self, name: &str) -> u64 {
        self.source.get("acme", name).unwrap().id
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn run_once_replicates_a_fake_forge_organization_with_no_network() {
    let deployment = Deployment::new().await;
    let output = deployment.strait(&["run", "--once"]).await;
    assert!(output.status.success(), "strait failed:\n{}", logs(&output));
    let logs = logs(&output);
    for token in [SOURCE_TOKEN, DESTINATION_TOKEN] {
        assert!(!logs.contains(token), "a log line holds a token");
    }

    let (source, destination) = (&deployment.source, &deployment.destination);
    for name in ["widgets", "gadgets"] {
        let mut replicated = refs(&destination.path("replicas", name));
        assert!(replicated.remove("refs/strait/replica").is_some(), "{name}");
        assert_eq!(replicated, refs(&source.path("acme", name)), "{name}");
        let replica = destination.get("replicas", name).unwrap();
        assert!(replica.features_off, "{name}");
    }
    for (forge, token) in [(source, SOURCE_TOKEN), (destination, DESTINATION_TOKEN)] {
        for request in forge.requests() {
            assert_eq!(request.token.as_deref(), Some(token), "{}", request.path);
        }
    }
}

/// `strait run` is the daemon: its first cycle replicates the organization, it keeps
/// running after, and a SIGTERM stops it, exiting 0 (CLI-15, ENG-9).
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn the_daemon_runs_until_a_sigterm_stops_it() {
    use tokio::io::{AsyncBufReadExt, BufReader};

    let deployment = Deployment::new().await;
    let mut daemon = deployment
        .command(&["run"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    // The daemon logs to stderr: read as it goes, until its first cycle is done.
    let mut lines = BufReader::new(daemon.stderr.take().unwrap()).lines();
    let mut logs = String::new();
    let first_cycle = tokio::time::timeout(std::time::Duration::from_secs(60), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            logs.push_str(&line);
            logs.push('\n');
            if line.contains("cycle done") {
                return;
            }
        }
        panic!("the daemon exited:\n{logs}");
    })
    .await;
    assert!(first_cycle.is_ok(), "no cycle done:\n{logs}");
    for name in ["widgets", "gadgets"] {
        let replica = deployment.destination.path("replicas", name);
        assert!(refs(&replica).contains_key("refs/strait/replica"), "{name}");
    }

    let pid = daemon.id().expect("still running").to_string();
    let killed = std::process::Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .unwrap();
    assert!(killed.success());
    let rest = async {
        while let Some(line) = lines.next_line().await.unwrap() {
            logs.push_str(&line);
            logs.push('\n');
        }
        daemon.wait().await.unwrap()
    };
    let status = tokio::time::timeout(std::time::Duration::from_secs(30), rest)
        .await
        .expect("the daemon stops on SIGTERM");
    assert!(status.success(), "strait failed:\n{logs}");
    assert!(logs.contains("daemon started"), "{logs}");
    assert!(logs.contains("daemon stopped"), "{logs}");
    for token in [SOURCE_TOKEN, DESTINATION_TOKEN] {
        assert!(!logs.contains(token), "a log line holds a token");
    }
}

/// A route's end, announced on an answer, reaches the log by its host and its header alone
/// (KIT-C6, PROTO-22).
#[tokio::test(flavor = "multi_thread")]
async fn a_deprecation_the_forge_announces_reaches_the_log() {
    let deployment = Deployment::new().await;
    let route = Template::new("GET", "/api/account");
    let sunset = "Wed, 31 Dec 2031 23:59:59 GMT";
    deployment
        .destination
        .deprecate(route, "@1735689600", sunset);
    let output = deployment.strait(&["run", "--once"]).await;
    assert!(output.status.success(), "strait failed:\n{}", logs(&output));
    let logs = logs(&output);
    let told = logs.lines();
    let told = told.filter(|line| line.contains("the forge announces a deprecation"));
    let told: Vec<_> = told.collect();
    for header in ["deprecation", "sunset"] {
        let named = format!("\"{header}\"");
        assert!(told.iter().any(|line| line.contains(&named)), "{told:?}");
    }
    let path = told.iter().find(|line| line.contains("/api/"));
    assert_eq!(path, None, "a path in the log");
}

/// `refs purge` lists what it would delete and deletes nothing without `--yes` and without
/// a terminal, exiting 1; with `--yes` it deletes the kept tip on the replica, leaves
/// `refs/strait/replica`, and logs a `ref purge` entry (CLI-21, GIT-19, CLI-A9, GIT-A6).
#[tokio::test(flavor = "multi_thread")]
async fn refs_purge_lists_then_deletes_only_with_yes() {
    let deployment = Deployment::new().await;
    // An Owner: otherwise the probe degrades deletion, a `capability` entry of its own.
    deployment
        .destination
        .set_owner("replicas", "strait-bot", true);
    deployment.run_once().await;

    // Drift on the replica, corrected by the next run, which keeps the overwritten tip.
    let replica = deployment.destination.path("replicas", "widgets");
    let widgets = deployment.source.path("acme", "widgets");
    sh(
        &deployment.work(),
        &format!(
            "git checkout -q --detach main && echo native >> f && git commit -qam native
             git push -q -f {replica} HEAD:refs/heads/main
             git checkout -q main && echo three >> f && git commit -qam three
             git push -q {widgets} main",
            replica = replica.display(),
            widgets = widgets.display(),
        ),
    );
    deployment.source.pushed("acme", "widgets");
    deployment.run_once().await;
    let kept = overwritten(&replica);
    assert_eq!(kept.len(), 1, "{:?}", refs(&replica));

    let output = deployment
        .strait(&["refs", "purge", "acme/widgets", "--ref", "main"])
        .await;
    assert_eq!(output.status.code(), Some(1), "{}", logs(&output));
    let listed = String::from_utf8_lossy(&output.stdout);
    assert!(listed.contains(&kept[0]), "{listed}");
    assert!(listed.contains("replica main.home"), "{listed}");
    assert!(!listed.contains("refs/strait/replica"), "{listed}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("pass --yes"),
        "{}",
        logs(&output)
    );
    assert_eq!(overwritten(&replica), kept, "nothing deleted");

    let output = deployment
        .strait(&["refs", "purge", "acme/widgets", "--ref", "main", "--yes"])
        .await;
    assert!(output.status.success(), "{}", logs(&output));
    assert!(overwritten(&replica).is_empty());
    assert!(refs(&replica).contains_key("refs/strait/replica"));
    let log = SyncLog::open(&deployment.root.join("data/log.sqlite"))
        .unwrap()
        .entries()
        .unwrap();
    let kinds: Vec<Kind> = log.iter().map(|logged| logged.entry.kind).collect();
    assert_eq!(kinds, [Kind::Correction, Kind::RefPurge]);
    assert_eq!(log[1].entry.r#ref.as_deref(), Some(kept[0].as_str()));
}

/// `replica delete` lists the replica it would delete and deletes nothing without `--yes`
/// and without a terminal, exiting 1; with `--yes` it deletes it. `replica keep` on a
/// replicating repository is refused, naming why, and exits 3 (CLI-21, CLI-22, CLI-A9).
#[tokio::test(flavor = "multi_thread")]
async fn replica_delete_lists_then_deletes_only_with_yes_and_keep_refuses_a_replicating_one() {
    let deployment = Deployment::new().await;
    deployment
        .destination
        .set_owner("replicas", "strait-bot", true);
    deployment.run_once().await;
    deployment.source.delete("acme", "widgets");
    deployment.run_once().await;

    let output = deployment
        .strait(&["replica", "keep", "acme/gadgets", "--destination", "home"])
        .await;
    assert_eq!(output.status.code(), Some(3), "{}", logs(&output));
    let refused = String::from_utf8_lossy(&output.stderr);
    assert!(refused.contains("replicating"), "{refused}");

    let output = deployment
        .strait(&["replica", "delete", "acme/widgets", "--destination", "home"])
        .await;
    assert_eq!(output.status.code(), Some(1), "{}", logs(&output));
    let listed = String::from_utf8_lossy(&output.stdout);
    assert!(listed.contains("replicas/widgets"), "{listed}");
    assert!(listed.contains("orphaned"), "{listed}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("pass --yes"),
        "{}",
        logs(&output)
    );
    assert!(
        deployment.destination.get("replicas", "widgets").is_some(),
        "nothing deleted"
    );

    let output = deployment
        .strait(&[
            "replica",
            "delete",
            "acme/widgets",
            "--destination",
            "main.home",
            "--yes",
        ])
        .await;
    assert!(output.status.success(), "{}", logs(&output));
    assert!(deployment.destination.get("replicas", "widgets").is_none());
    assert!(deployment.destination.get("replicas", "gadgets").is_some());
    let output = deployment
        .strait(&["replica", "delete", "acme/widgets", "--destination", "home"])
        .await;
    assert_eq!(
        output.status.code(),
        Some(3),
        "forgotten: {}",
        logs(&output)
    );
}

/// A token lacking a scope fails the run once, naming the scope; `strait retry` lifts the
/// downgrade, says what it lifted, and the next run writes what waited (ENG-38, FJ-6).
#[tokio::test(flavor = "multi_thread")]
async fn strait_retry_lifts_what_a_token_lacking_a_scope_downgraded() {
    let deployment = Deployment::new().await;
    deployment
        .destination
        .set_owner("replicas", "strait-bot", true);
    deployment
        .source
        .open_issue("acme", "widgets", "ada", "Widgets break", None);
    deployment
        .destination
        .set_missing_scope(Some("write:issue"));
    let output = deployment.strait(&["run", "--once"]).await;
    assert_eq!(output.status.code(), Some(1), "{}", logs(&output));
    let logged = logs(&output);
    assert!(
        logged
            .contains("the capability issue is downgraded: refused, the token lacking write:issue"),
        "{logged}"
    );

    let output = deployment.strait(&["retry", "acme/widgets"]).await;
    assert!(output.status.success(), "{}", logs(&output));
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(said.contains("Nothing to retry"), "{said}");

    deployment.destination.set_missing_scope(None);
    let output = deployment.strait(&["retry"]).await;
    assert!(output.status.success(), "{}", logs(&output));
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(said.contains("Lifted 1 downgrade(s)"), "{said}");
    assert!(said.contains("issue on beta:namespace:"), "{said}");
    assert!(
        said.contains("refused, the token lacking write:issue"),
        "{said}"
    );

    let output = deployment.strait(&["run", "--once"]).await;
    assert!(output.status.success(), "{}", logs(&output));
    assert_eq!(
        deployment.destination.issues("replicas", "widgets").len(),
        1
    );
}

/// A rejected object is named by its origin as `strait retry` prints it, and `--object`
/// clears its rejection alone; an address of another form is a usage error (CLI-23, CLI-24).
#[tokio::test(flavor = "multi_thread")]
async fn strait_retry_clears_one_rejected_object() {
    let deployment = Deployment::new().await;
    for name in ["area/one", "area/two"] {
        deployment
            .source
            .create_label("acme", "widgets", name, "#c5def5");
    }
    deployment
        .destination
        .refuse_writes(422, |_, path, _| path.ends_with("/labels"));
    let output = deployment.strait(&["run", "--once"]).await;
    assert!(output.status.success(), "{}", logs(&output));
    assert!(logs(&output).contains("rejected=2"), "{}", logs(&output));

    let output = deployment.strait(&["retry", "--object", "area/one"]).await;
    assert_eq!(output.status.code(), Some(3), "{}", logs(&output));

    let output = deployment.strait(&["retry"]).await;
    let said = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(said.contains("Cleared 2 rejection(s)"), "{said}");
    let named = said
        .lines()
        .find_map(|line| line.trim().split_once(" on main.home: validation"))
        .unwrap_or_else(|| panic!("{said}"))
        .0
        .to_string();
    assert!(named.starts_with("alpha:label:"), "{said}");

    let output = deployment.strait(&["run", "--once"]).await;
    assert!(logs(&output).contains("rejected=2"), "{}", logs(&output));
    let output = deployment.strait(&["retry", "--object", &named]).await;
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(said.contains("Cleared 1 rejection(s)"), "{said}");
    let output = deployment.strait(&["retry", "--object", &named]).await;
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(said.contains("Nothing to retry"), "{said}");
}

/// A name two repositories share is refused with both listed, `id:<n>` reaches each, and a
/// renamed repository answers to its new name only (CLI-23, CLI-A6).
#[tokio::test(flavor = "multi_thread")]
async fn a_repository_is_named_by_its_last_known_name_or_its_id() {
    let deployment = Deployment::new().await;
    deployment.run_once().await;

    // gadgets is deleted at the source, and another repository takes its name.
    let old = deployment.id("gadgets");
    deployment.source.delete("acme", "gadgets");
    let gadgets = deployment.source.repository("acme", "gadgets");
    sh(
        &deployment.work(),
        &format!("git push -q {} main", gadgets.display()),
    );
    deployment.source.pushed("acme", "gadgets");
    let new = deployment.id("gadgets");
    deployment.run_once().await;

    let output = deployment
        .strait(&["refs", "purge", "acme/gadgets", "--ref", "main", "--yes"])
        .await;
    assert_eq!(output.status.code(), Some(3), "{}", logs(&output));
    let refused = String::from_utf8_lossy(&output.stderr);
    assert!(refused.contains("names 2 repositories"), "{refused}");
    for id in [old, new] {
        assert!(refused.contains(&format!("id:{id} ")), "{refused}");
        let output = deployment
            .strait(&["refs", "purge", &format!("id:{id}"), "--ref", "main"])
            .await;
        assert!(output.status.success(), "{}", logs(&output));
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(said.contains(&format!("(id:{id})")), "{said}");
    }

    // widgets is renamed at the source: the next sweep learns its new name.
    deployment.source.rename("acme", "widgets", "gizmos");
    deployment.run_once().await;
    let output = deployment
        .strait(&["refs", "purge", "acme/gizmos", "--ref", "main"])
        .await;
    assert!(output.status.success(), "{}", logs(&output));
    let output = deployment
        .strait(&["refs", "purge", "acme/widgets", "--ref", "main"])
        .await;
    assert_eq!(output.status.code(), Some(3), "{}", logs(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("no repository is known as acme/widgets")
    );
}

/// The replica's overwritten tips, by name.
fn overwritten(replica: &Path) -> Vec<String> {
    refs(replica)
        .into_keys()
        .filter(|name| name.starts_with("refs/strait/overwritten/"))
        .collect()
}

fn logs(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}
