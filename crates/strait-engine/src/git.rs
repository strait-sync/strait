// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Git, through the `git` CLI (GIT-1): no forge-native mirror (GIT-2), no `gix` or
//! libgit2 for pushes.
//!
//! Every command runs without the user's or the system's Git configuration and never
//! prompts. A credential reaches Git as an `http.<origin>.extraHeader`, scoped to the
//! instance's Git origin (GIT-3), passed in the environment: never in an argument, a remote
//! URL or a log line.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;

use jiff::Timestamp;
use strait_sdk::model::ObjectFormat;
use tokio::process::Command;
use url::Url;

use crate::secret::Secret;
use crate::store::Refs;
use crate::{Error, USER_AGENT};

/// The oldest Git with `fetch --porcelain` (GIT-1).
const MINIMUM_VERSION: (u32, u32) = (2, 41);

/// The fetch refspecs: branches and tags only, forced so tag updates are accepted. Never
/// `refs/pull/*` (GIT-8).
const FETCH_REFSPECS: [&str; 2] = ["+refs/heads/*:refs/heads/*", "+refs/tags/*:refs/tags/*"];

/// Refspecs per `git push`, to stay far below any command-line limit.
const PUSH_CHUNK: usize = 200;

/// The `Authorization` header Git sends to one origin.
#[derive(Debug, Clone)]
pub(crate) struct GitAuth {
    /// The origin with a trailing `/`, as Git's `http.<url>.*` matching wants it.
    origin: String,
    header: Secret,
}

impl GitAuth {
    pub(crate) fn new(url: &Url, authorization: &str) -> Self {
        GitAuth {
            origin: format!("{}/", url.origin().ascii_serialization()),
            header: Secret::new(format!("Authorization: {authorization}")),
        }
    }
}

/// One ref to push: its new value, or `None` for a deletion, under a lease naming the
/// value Strait last pushed, or `None` when the ref must not exist yet (GIT-9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RefUpdate {
    pub(crate) name: String,
    pub(crate) new: Option<String>,
    pub(crate) lease: Option<String>,
}

/// What a push did to one ref.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Pushed {
    /// Updated, created, deleted, or already at its value.
    Done,
    /// Refused by its lease: the destination's ref doesn't hold the value it names.
    Stale,
    /// Refused by the destination (a hook, a protection), with Git's summary of why.
    Refused(String),
}

#[derive(Debug, Clone)]
pub(crate) struct Git {
    program: String,
}

impl Git {
    pub(crate) fn new() -> Self {
        Git {
            program: "git".into(),
        }
    }

    fn command(&self, auth: Option<&GitAuth>) -> Command {
        let mut command = Command::new(&self.program);
        for name in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_ASKPASS",
            "SSH_ASKPASS",
            "GIT_CONFIG_PARAMETERS",
        ] {
            command.env_remove(name);
        }
        command
            .env("LC_ALL", "C")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        let mut config = vec![
            ("credential.helper".to_string(), String::new()),
            ("http.userAgent".to_string(), USER_AGENT.to_string()),
        ];
        if let Some(auth) = auth {
            config.push((
                format!("http.{}.extraHeader", auth.origin),
                auth.header.expose().to_string(),
            ));
        }
        command.env("GIT_CONFIG_COUNT", config.len().to_string());
        for (index, (key, value)) in config.into_iter().enumerate() {
            command
                .env(format!("GIT_CONFIG_KEY_{index}"), key)
                .env(format!("GIT_CONFIG_VALUE_{index}"), value);
        }
        command.stdin(Stdio::null());
        command.kill_on_drop(true);
        command
    }

    /// Runs `command` and returns its stdout, or an error naming `what` with Git's own
    /// complaint (see `complaint`).
    async fn run(&self, mut command: Command, what: &str) -> Result<String, Error> {
        let output = command
            .output()
            .await
            .map_err(Error::io(format!("running git to {what}")))?;
        if !output.status.success() {
            return Err(Error::Git(format!("{what}: {}", complaint(&output.stderr))));
        }
        String::from_utf8(output.stdout)
            .map_err(|_| Error::Git(format!("{what}: the output isn't UTF-8")))
    }

    /// Refuses a Git older than 2.41.
    pub(crate) async fn check_version(&self) -> Result<(), Error> {
        let mut command = self.command(None);
        command.arg("--version");
        let output = self.run(command, "read its version").await?;
        let version = parse_version(&output)
            .ok_or_else(|| Error::Git(format!("an unknown version: {}", output.trim())))?;
        if version < MINIMUM_VERSION {
            return Err(Error::Git(format!(
                "Strait needs git {}.{} or later, found {}",
                MINIMUM_VERSION.0,
                MINIMUM_VERSION.1,
                output.trim()
            )));
        }
        Ok(())
    }

    /// Creates a bare repository in `object_format` (GIT-4).
    pub(crate) async fn init_bare(
        &self,
        path: &Path,
        object_format: ObjectFormat,
    ) -> Result<(), Error> {
        let mut command = self.command(None);
        command
            .arg("init")
            .arg("--quiet")
            .arg("--bare")
            .arg(format!("--object-format={}", object_format.as_str()))
            .arg(path);
        self.run(command, "create a bare cache").await.map(drop)
    }

    /// The branches and tags a remote advertises.
    pub(crate) async fn ls_remote(
        &self,
        remote: &Url,
        auth: Option<&GitAuth>,
    ) -> Result<Refs, Error> {
        let mut command = self.command(auth);
        command.arg("ls-remote").arg("--refs").arg(remote.as_str());
        let output = self.run(command, "list a remote's refs").await?;
        Ok(parse_refs(&output, '\t', true))
    }

    /// Every ref a remote advertises, Strait's own under `refs/strait/` included.
    pub(crate) async fn ls_remote_all(
        &self,
        remote: &Url,
        auth: Option<&GitAuth>,
    ) -> Result<Refs, Error> {
        let mut command = self.command(auth);
        command.arg("ls-remote").arg("--refs").arg(remote.as_str());
        let output = self.run(command, "list a remote's refs").await?;
        Ok(parse_refs(&output, '\t', false))
    }

    /// Fetches one ref of a remote into `local` in `repository`, with the objects it needs,
    /// and returns the value fetched.
    pub(crate) async fn fetch_ref(
        &self,
        repository: &Path,
        remote: &Url,
        auth: Option<&GitAuth>,
        name: &str,
        local: &str,
    ) -> Result<String, Error> {
        let mut command = self.command(auth);
        command
            .arg("-C")
            .arg(repository)
            .args(["fetch", "--no-tags", "--no-write-fetch-head", "--quiet"])
            .arg(remote.as_str())
            .arg(format!("+{name}:{local}"));
        self.run(command, "fetch a replica's ref").await?;
        let mut command = self.command(None);
        command
            .arg("-C")
            .arg(repository)
            .args(["rev-parse", "--verify", "--quiet", local]);
        Ok(self
            .run(command, "read a fetched ref")
            .await?
            .trim()
            .to_string())
    }

    /// Whether `ancestor` is an ancestor of `descendant`, or the same commit: a fast
    /// forward from one to the other.
    pub(crate) async fn is_ancestor(
        &self,
        repository: &Path,
        ancestor: &str,
        descendant: &str,
    ) -> Result<bool, Error> {
        let mut command = self.command(None);
        command.arg("-C").arg(repository).args([
            "merge-base",
            "--is-ancestor",
            ancestor,
            descendant,
        ]);
        let output = command
            .output()
            .await
            .map_err(Error::io("running git to compare two commits"))?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(Error::Git(format!(
                "compare two commits: {}",
                complaint(&output.stderr)
            ))),
        }
    }

    /// The full id of the commit that `id`, an id or a prefix of one, names in a local
    /// repository, if it holds exactly one such commit.
    pub(crate) async fn resolve_commit(
        &self,
        repository: &Path,
        id: &str,
    ) -> Result<Option<String>, Error> {
        let mut command = self.command(None);
        command.arg("-C").arg(repository).args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{id}^{{commit}}"),
        ]);
        let output = command
            .output()
            .await
            .map_err(Error::io("running git to resolve a commit"))?;
        Ok(output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string()))
    }

    /// Whether a local repository holds the object `id`.
    pub(crate) async fn has_object(&self, repository: &Path, id: &str) -> Result<bool, Error> {
        let mut command = self.command(None);
        command
            .arg("-C")
            .arg(repository)
            .args(["cat-file", "-e", id]);
        let status = command
            .status()
            .await
            .map_err(Error::io("running git to look for an object"))?;
        Ok(status.success())
    }

    /// The bytes on disk of the objects reachable from `tips` in a local repository; a tip
    /// or an object it doesn't hold counts nothing.
    pub(crate) async fn disk_usage(&self, repository: &Path, tips: &[&str]) -> Result<u64, Error> {
        let mut command = self.command(None);
        command
            .arg("-C")
            .arg(repository)
            .args([
                "rev-list",
                "--objects",
                "--disk-usage",
                "--missing=allow-any",
                "--ignore-missing",
                "--stdin",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(Error::io("running git to measure a repository"))?;
        let input: String = tips.iter().map(|tip| format!("{tip}\n")).collect();
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let writer = tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            let _ = stdin.write_all(input.as_bytes()).await;
        });
        let output = child
            .wait_with_output()
            .await
            .map_err(Error::io("running git to measure a repository"))?;
        let _ = writer.await;
        if !output.status.success() {
            return Err(Error::Git(format!(
                "measure a repository: {}",
                complaint(&output.stderr)
            )));
        }
        String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse()
            .map_err(|_| Error::Git("measure a repository: an unexpected answer".into()))
    }

    /// The refs under `prefix` in a local repository.
    pub(crate) async fn refs_under(&self, repository: &Path, prefix: &str) -> Result<Refs, Error> {
        let mut command = self.command(None);
        command.arg("-C").arg(repository).args([
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            prefix,
        ]);
        let output = self.run(command, "list a cache's refs").await?;
        Ok(parse_refs(&output, ' ', false))
    }

    /// Points `name` at `value` in a local repository, or deletes it for `None`.
    pub(crate) async fn set_ref(
        &self,
        repository: &Path,
        name: &str,
        value: Option<&str>,
    ) -> Result<(), Error> {
        let mut command = self.command(None);
        command.arg("-C").arg(repository).arg("update-ref");
        match value {
            Some(value) => command.args([name, value]),
            None => command.args(["-d", name]),
        };
        self.run(command, "update a cache's ref").await.map(drop)
    }

    /// Fetches a source's branches and tags into its cache, pruning what the source
    /// deleted (GIT-8, GIT-11).
    pub(crate) async fn fetch(
        &self,
        cache: &Path,
        remote: &Url,
        auth: Option<&GitAuth>,
    ) -> Result<(), Error> {
        let mut command = self.command(auth);
        command
            .arg("-C")
            .arg(cache)
            .args([
                "fetch",
                "--prune",
                "--porcelain",
                "--no-write-fetch-head",
                "--quiet",
            ])
            .arg(remote.as_str())
            .args(FETCH_REFSPECS);
        self.run(command, "fetch a source").await.map(drop)
    }

    /// The branches and tags a local repository holds.
    pub(crate) async fn local_refs(&self, repository: &Path) -> Result<Refs, Error> {
        let mut command = self.command(None);
        command.arg("-C").arg(repository).args([
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "refs/heads/",
            "refs/tags/",
        ]);
        let output = self.run(command, "list a cache's refs").await?;
        Ok(parse_refs(&output, ' ', false))
    }

    /// Writes the repository marker into `cache`: an empty orphan commit whose message is
    /// `message`, dated `date`, so the same repository always gets the same commit (GIT-20).
    /// Points `refs/strait/replica` at it and returns its id.
    pub(crate) async fn marker_commit(
        &self,
        cache: &Path,
        message: &str,
        date: Timestamp,
    ) -> Result<String, Error> {
        let mut command = self.command(None);
        command
            .arg("-C")
            .arg(cache)
            .args(["hash-object", "-t", "tree", "-w", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = command
            .spawn()
            .map_err(Error::io("running git to write the empty tree"))?;
        let output = child
            .wait_with_output()
            .await
            .map_err(Error::io("running git to write the empty tree"))?;
        if !output.status.success() {
            return Err(Error::Git("write the empty tree".into()));
        }
        let tree = String::from_utf8_lossy(&output.stdout).trim().to_string();

        let date = format!("{} +0000", date.as_second());
        let mut command = self.command(None);
        command
            .arg("-C")
            .arg(cache)
            .args(["commit-tree", &tree, "-m", message])
            .env("GIT_AUTHOR_NAME", "Strait")
            .env("GIT_AUTHOR_EMAIL", "noreply@strait.invalid")
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_NAME", "Strait")
            .env("GIT_COMMITTER_EMAIL", "noreply@strait.invalid")
            .env("GIT_COMMITTER_DATE", &date);
        let commit = self.run(command, "write the repository marker").await?;
        let commit = commit.trim().to_string();

        let mut command = self.command(None);
        command
            .arg("-C")
            .arg(cache)
            .args(["update-ref", MARKER_REF, &commit]);
        self.run(command, "record the repository marker").await?;
        Ok(commit)
    }

    /// Pushes each update with its own lease, never `--atomic`: each ref lands or is
    /// refused on its own (GIT-9), even when the destination refuses whole pushes
    /// (GIT-32). Without a refusal, one push per chunk.
    pub(crate) async fn push(
        &self,
        cache: &Path,
        remote: &Url,
        auth: Option<&GitAuth>,
        updates: &[RefUpdate],
    ) -> Result<BTreeMap<String, Pushed>, Error> {
        let mut results = BTreeMap::new();
        for chunk in updates.chunks(PUSH_CHUNK) {
            // A hook that sees the whole push, such as Forgejo's `pre-receive` enforcing
            // branch protection, rejects every ref in it when one fails. While a push gets
            // more than one ref rejected by the remote, those refs go again in halves, so
            // that only a ref refused on its own is reported refused (GIT-32).
            let mut batches = vec![chunk.to_vec()];
            while let Some(batch) = batches.pop() {
                let reported = self.push_once(cache, remote, auth, &batch).await?;
                let (mut rejected, mut settled): (Vec<RefUpdate>, Vec<RefUpdate>) = batch
                    .into_iter()
                    .partition(|update| reported.get(&update.name).is_some_and(rejected_by_remote));
                if rejected.len() > 1 {
                    let second = rejected.split_off(rejected.len() / 2);
                    batches.push(second);
                    batches.push(rejected);
                } else {
                    settled.append(&mut rejected);
                }
                for update in settled {
                    let result = reported
                        .get(&update.name)
                        .cloned()
                        .unwrap_or_else(|| Pushed::Refused("not reported by git".into()));
                    results.insert(update.name, result);
                }
            }
        }
        Ok(results)
    }

    /// One `git push` of `updates`, each under its lease, and what Git reported per ref.
    async fn push_once(
        &self,
        cache: &Path,
        remote: &Url,
        auth: Option<&GitAuth>,
        updates: &[RefUpdate],
    ) -> Result<BTreeMap<String, Pushed>, Error> {
        let mut command = self.command(auth);
        command
            .arg("-C")
            .arg(cache)
            .args(["push", "--porcelain", "--no-verify"])
            .arg(remote.as_str());
        for update in updates {
            command.arg(format!(
                "--force-with-lease={}:{}",
                update.name,
                update.lease.as_deref().unwrap_or("")
            ));
        }
        for update in updates {
            command.arg(format!(
                "{}:{}",
                update.new.as_deref().unwrap_or(""),
                update.name
            ));
        }
        let output = command
            .output()
            .await
            .map_err(Error::io("running git to push"))?;
        let reported = parse_push(&String::from_utf8_lossy(&output.stdout));
        if reported.is_empty() {
            return Err(Error::Git(format!("push: {}", complaint(&output.stderr))));
        }
        Ok(reported)
    }
}

/// The ref Strait pushes first to every replica (GIT-20).
pub(crate) const MARKER_REF: &str = "refs/strait/replica";

/// Git's own `fatal:` and `error:` lines, with each URL cut to its origin. A process log
/// never carries the forge's words (its `remote:` lines) or a path, which names an owner
/// (ADR 0016).
fn complaint(stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr);
    let lines: Vec<String> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("fatal:") || line.starts_with("error:"))
        .map(|line| {
            line.split(' ')
                .map(|word| {
                    let quote = |c: char| c == '\'' || c == '"';
                    match Url::parse(word.trim_matches(quote)) {
                        Ok(url) if url.has_host() => url.origin().ascii_serialization(),
                        _ => word.to_string(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    if lines.is_empty() {
        "git failed".to_string()
    } else {
        lines.join("; ")
    }
}

fn parse_version(output: &str) -> Option<(u32, u32)> {
    let version = output.trim().strip_prefix("git version ")?;
    let mut parts = version.split(|c: char| !c.is_ascii_digit());
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// `<id><separator><ref>` lines, keeping branches and tags only when `filter` is set.
fn parse_refs(output: &str, separator: char, filter: bool) -> Refs {
    output
        .lines()
        .filter_map(|line| line.split_once(separator))
        .filter(|(_, name)| {
            !filter || name.starts_with("refs/heads/") || name.starts_with("refs/tags/")
        })
        .map(|(id, name)| (name.to_string(), id.to_string()))
        .collect()
}

/// `git push --porcelain`'s ref lines: `<flag>\t<from>:<to>\t<summary>`.
/// Whether the destination refused the ref, rather than its lease: only such a refusal can
/// be a whole push refused for another ref.
fn rejected_by_remote(result: &Pushed) -> bool {
    matches!(result, Pushed::Refused(why) if why.starts_with("[remote rejected]"))
}

fn parse_push(output: &str) -> BTreeMap<String, Pushed> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            let flag = fields.next()?;
            let (_, to) = fields.next()?.split_once(':')?;
            let summary = fields.next().unwrap_or_default();
            let result = match flag {
                " " | "+" | "-" | "*" | "=" => Pushed::Done,
                "!" if summary.trim() == "[rejected] (stale info)" => Pushed::Stale,
                "!" => Pushed::Refused(summary.trim().to_string()),
                _ => return None,
            };
            Some((to.to_string(), result))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn a_complaint_holds_gits_words_only() {
        let stderr = b"remote: secret words from the forge\n\
            fatal: repository 'https://forge.example/ada/private.git/' not found\n\
            hint: something\n\
            error: failed to push some refs to https://forge.example/ada/private.git\n";
        assert_eq!(
            complaint(stderr),
            "fatal: repository https://forge.example not found; \
             error: failed to push some refs to https://forge.example"
        );
        assert_eq!(complaint(b"remote: only the forge\n"), "git failed");
    }

    #[test]
    fn versions_parse() {
        assert_eq!(parse_version("git version 2.41.0\n"), Some((2, 41)));
        assert_eq!(
            parse_version("git version 2.39.3 (Apple Git-145)"),
            Some((2, 39))
        );
        assert_eq!(parse_version("nope"), None);
        assert!(parse_version("git version 2.40.1").unwrap() < MINIMUM_VERSION);
    }

    #[test]
    fn push_lines_parse_per_ref() {
        let output = "To http://forge/x.git\n\
            *\tabc:refs/heads/new\t[new branch]\n\
            +\tdef:refs/heads/main\t1234...5678 (forced update)\n\
            -\t:refs/tags/old\t[deleted]\n\
            =\tabc:refs/strait/replica\t[up to date]\n\
            !\tghi:refs/heads/blocked\t[remote rejected] (hook declined)\n\
            !\tjkl:refs/heads/moved\t[rejected] (stale info)\n\
            Done\n";
        let parsed = parse_push(output);
        assert_eq!(parsed.len(), 6);
        assert_eq!(parsed["refs/heads/moved"], Pushed::Stale);
        assert_eq!(parsed["refs/heads/main"], Pushed::Done);
        assert_eq!(parsed["refs/tags/old"], Pushed::Done);
        assert_eq!(
            parsed["refs/heads/blocked"],
            Pushed::Refused("[remote rejected] (hook declined)".into())
        );
    }

    /// A scratch repository with a few commits, branches and tags, and refs/pull/* refs.
    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().to_path_buf();
            Fixture { _dir: dir, root }
        }

        fn sh(&self, script: &str) -> String {
            let output = std::process::Command::new("sh")
                .arg("-ec")
                .arg(script)
                .current_dir(&self.root)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{script}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        }

        /// `source.git`, with main, feature, an annotated and a lightweight tag, and pull refs.
        fn source(&self) -> Url {
            self.sh(
                "git init -q -b main work
                 cd work
                 echo one > f && git add f && git commit -qm one
                 git tag v0
                 echo two > f && git commit -qam two
                 git tag -a v1 -m 'release one'
                 git checkout -qb feature && echo three > f && git commit -qam three
                 git checkout -q main
                 git clone -q --bare . ../source.git
                 cd ../source.git
                 for n in 1 2 3; do git update-ref refs/pull/$n/head $(git rev-parse feature); done",
            );
            Url::from_directory_path(self.root.join("source.git")).unwrap()
        }

        fn destination(&self) -> Url {
            self.sh("git init -q --bare destination.git");
            Url::from_directory_path(self.root.join("destination.git")).unwrap()
        }

        fn refs(&self, repository: &str) -> Refs {
            parse_refs(
                &self.sh(&format!(
                    "git -C {repository} for-each-ref --format='%(objectname) %(refname)'"
                )),
                ' ',
                false,
            )
        }
    }

    async fn cache(fixture: &Fixture, source: &Url) -> PathBuf {
        let git = Git::new();
        let cache = fixture.root.join("cache.git");
        git.init_bare(&cache, ObjectFormat::Sha1).await.unwrap();
        git.fetch(&cache, source, None).await.unwrap();
        cache
    }

    fn full_queue(refs: &Refs) -> Vec<RefUpdate> {
        refs.iter()
            .map(|(name, id)| RefUpdate {
                name: name.clone(),
                new: Some(id.clone()),
                lease: None,
            })
            .collect()
    }

    #[tokio::test]
    async fn the_installed_git_is_recent_enough() {
        Git::new().check_version().await.unwrap();
    }

    #[tokio::test]
    async fn the_cache_holds_exactly_the_branches_and_tags() {
        let fixture = Fixture::new();
        let source = fixture.source();
        let cache = cache(&fixture, &source).await;
        let git = Git::new();

        let cached = git.local_refs(&cache).await.unwrap();
        let names: Vec<_> = cached.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            [
                "refs/heads/feature",
                "refs/heads/main",
                "refs/tags/v0",
                "refs/tags/v1"
            ]
        );
        assert_eq!(
            fixture.refs("cache.git"),
            cached,
            "no refs/pull/* in the cache"
        );
        assert_eq!(git.ls_remote(&source, None).await.unwrap(), cached);
        assert_eq!(
            fixture
                .sh("git -C cache.git rev-parse --is-bare-repository")
                .trim(),
            "true"
        );
    }

    #[tokio::test]
    async fn a_fetch_prunes_what_the_source_deleted() {
        let fixture = Fixture::new();
        let source = fixture.source();
        let cache = cache(&fixture, &source).await;
        fixture.sh("git -C source.git branch -D feature && git -C source.git tag -d v0");
        Git::new().fetch(&cache, &source, None).await.unwrap();
        let names: Vec<_> = Git::new()
            .local_refs(&cache)
            .await
            .unwrap()
            .into_keys()
            .collect();
        assert_eq!(names, ["refs/heads/main", "refs/tags/v1"]);
    }

    #[tokio::test]
    async fn pushes_create_force_and_delete_under_leases() {
        let fixture = Fixture::new();
        let source = fixture.source();
        let destination = fixture.destination();
        let cache = cache(&fixture, &source).await;
        let git = Git::new();
        let first = git.local_refs(&cache).await.unwrap();

        let results = git
            .push(&cache, &destination, None, &full_queue(&first))
            .await
            .unwrap();
        assert!(results.values().all(|result| *result == Pushed::Done));
        assert_eq!(fixture.refs("destination.git"), first);

        // A force push and a deletion at the source.
        fixture.sh(
            "cd work && git reset -q --hard HEAD~1 && echo four > f && git commit -qam four
             git push -q --force ../source.git main && git -C ../source.git branch -D feature",
        );
        git.fetch(&cache, &source, None).await.unwrap();
        let second = git.local_refs(&cache).await.unwrap();
        let updates = vec![
            RefUpdate {
                name: "refs/heads/main".into(),
                new: Some(second["refs/heads/main"].clone()),
                lease: Some(first["refs/heads/main"].clone()),
            },
            RefUpdate {
                name: "refs/heads/feature".into(),
                new: None,
                lease: Some(first["refs/heads/feature"].clone()),
            },
        ];
        let results = git
            .push(&cache, &destination, None, &updates)
            .await
            .unwrap();
        assert!(
            results.values().all(|result| *result == Pushed::Done),
            "{results:?}"
        );
        assert_eq!(fixture.refs("destination.git"), second);
    }

    /// A `pre-receive` hook refusing the whole push when it holds a protected ref, as
    /// Forgejo's branch protection does, and counting the pushes it sees.
    fn protect(fixture: &Fixture, protected: &[&str]) {
        let tests: Vec<String> = protected
            .iter()
            .map(|name| format!("[ \"$ref\" = {name} ] && refused=1"))
            .collect();
        fixture.sh(&format!(
            "cat > destination.git/hooks/pre-receive <<'HOOK'
#!/bin/sh
echo push >> pushes
while read old new ref; do
  {}
done
[ -z \"$refused\" ]
HOOK
             chmod +x destination.git/hooks/pre-receive",
            tests.join("\n  ")
        ));
    }

    #[tokio::test]
    async fn a_whole_push_refused_for_some_refs_lands_every_other_ref() {
        let fixture = Fixture::new();
        let source = fixture.source();
        let destination = fixture.destination();
        let cache = cache(&fixture, &source).await;
        let git = Git::new();
        let refs = git.local_refs(&cache).await.unwrap();
        protect(&fixture, &["refs/heads/feature", "refs/tags/v0"]);

        let results = git
            .push(&cache, &destination, None, &full_queue(&refs))
            .await
            .unwrap();
        for refused in ["refs/heads/feature", "refs/tags/v0"] {
            assert!(
                matches!(&results[refused], Pushed::Refused(why) if why.starts_with("[remote rejected]")),
                "{results:?}"
            );
        }
        assert_eq!(results["refs/heads/main"], Pushed::Done, "{results:?}");
        assert_eq!(results["refs/tags/v1"], Pushed::Done, "{results:?}");
        let landed: Vec<_> = fixture.refs("destination.git").into_keys().collect();
        assert_eq!(landed, ["refs/heads/main", "refs/tags/v1"]);
    }

    #[tokio::test]
    async fn without_a_refusal_the_refs_go_in_one_push() {
        let fixture = Fixture::new();
        let source = fixture.source();
        let destination = fixture.destination();
        let cache = cache(&fixture, &source).await;
        let git = Git::new();
        let refs = git.local_refs(&cache).await.unwrap();
        protect(&fixture, &["refs/heads/nothing-pushed"]);

        let results = git
            .push(&cache, &destination, None, &full_queue(&refs))
            .await
            .unwrap();
        assert!(
            results.values().all(|result| *result == Pushed::Done),
            "{results:?}"
        );
        assert_eq!(fixture.sh("cat destination.git/pushes"), "push\n");
    }

    #[tokio::test]
    async fn a_failed_lease_or_a_hook_refuses_one_ref_and_the_others_land() {
        let fixture = Fixture::new();
        let source = fixture.source();
        let destination = fixture.destination();
        let cache = cache(&fixture, &source).await;
        let git = Git::new();
        let refs = git.local_refs(&cache).await.unwrap();
        fixture.sh(
            "printf '#!/bin/sh\\ntest \"$1\" != refs/tags/v0\\n' > destination.git/hooks/update
             chmod +x destination.git/hooks/update",
        );
        let mut updates = full_queue(&refs);
        // A lease naming a value the destination doesn't hold.
        updates
            .iter_mut()
            .find(|update| update.name == "refs/heads/feature")
            .unwrap()
            .lease = Some(refs["refs/heads/main"].clone());

        let results = git
            .push(&cache, &destination, None, &updates)
            .await
            .unwrap();
        assert!(
            matches!(results["refs/tags/v0"], Pushed::Refused(_)),
            "{results:?}"
        );
        assert_eq!(results["refs/heads/feature"], Pushed::Stale, "{results:?}");
        assert_eq!(results["refs/heads/main"], Pushed::Done);
        assert_eq!(results["refs/tags/v1"], Pushed::Done);
        let landed: Vec<_> = fixture.refs("destination.git").into_keys().collect();
        assert_eq!(landed, ["refs/heads/main", "refs/tags/v1"]);
    }

    #[tokio::test]
    async fn the_marker_is_an_empty_orphan_commit_the_same_every_time() {
        let fixture = Fixture::new();
        let source = fixture.source();
        let cache = cache(&fixture, &source).await;
        let git = Git::new();
        let date = Timestamp::from_second(1_700_000_000).unwrap();
        let first = git
            .marker_commit(&cache, "strait origin a repository b", date)
            .await
            .unwrap();
        let again = git
            .marker_commit(&cache, "strait origin a repository b", date)
            .await
            .unwrap();
        assert_eq!(first, again);

        let commit = fixture.sh(&format!("git -C cache.git cat-file -p {first}"));
        assert!(!commit.contains("parent "), "{commit}");
        assert!(
            commit.ends_with("\nstrait origin a repository b\n"),
            "{commit}"
        );
        let tree = fixture.sh(&format!("git -C cache.git ls-tree {first}"));
        assert!(tree.is_empty());
        assert_eq!(
            fixture
                .sh("git -C cache.git rev-parse refs/strait/replica")
                .trim(),
            first
        );
        // Not a branch or a tag: never in the refs replicated from the source.
        assert!(
            !git.local_refs(&cache)
                .await
                .unwrap()
                .values()
                .any(|id| *id == first)
        );
    }

    #[test]
    fn the_credential_never_shows_in_debug_output() {
        let auth = GitAuth::new(
            &Url::parse("https://github.com/a/b.git").unwrap(),
            "Basic c2VjcmV0",
        );
        assert_eq!(auth.origin, "https://github.com/");
        assert!(!format!("{auth:?}").contains("c2VjcmV0"));
    }
}
