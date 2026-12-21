// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Git LFS. The LFS objects a repository's refs reach are read from their pointer files
//! with Git alone, as Git LFS scans for them: every blob under 1 KiB reachable from the
//! refs, read, and kept when it is a pointer. That is what a replica holds besides its Git
//! objects (GIT-26), and what the LFS allowance counts before anything is downloaded
//! (GIT-22).
//!
//! The objects themselves move through `git-lfs` (GIT-1): downloaded from the source into
//! the cache, which keeps them under `lfs/objects/` as `git-lfs` lays them out, and
//! uploaded from it to a destination (GIT-21). Each command names its LFS endpoint in its
//! configuration, which a repository's `.lfsconfig` can't override, so that its objects
//! move only between the remote's own origin and the cache.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use url::Url;

use super::{Git, GitAuth, complaint, revisions};
use crate::{Error, GitError};

/// Git LFS reads no blob of this size or more as a pointer.
const POINTER_LIMIT: u64 = 1024;

const WHAT: &str = "list a repository's LFS objects";

impl Git {
    /// Refuses a Git without `git-lfs` (GIT-1).
    pub(crate) async fn check_lfs(&self) -> Result<(), Error> {
        let mut command = self.command(None);
        command.args(["lfs", "version"]);
        self.run(command, "run git-lfs").await.map(drop)
    }

    /// Downloads into the cache, from `remote`, the LFS objects reachable from `tips` that
    /// it doesn't hold (GIT-21). An object the remote can't serve is left out, and the
    /// others still come: what `git-lfs` said of the ones it couldn't download, if any.
    pub(crate) async fn lfs_fetch(
        &self,
        cache: &Path,
        remote: &Url,
        auth: Option<&GitAuth>,
        tips: &[&str],
    ) -> Result<Option<String>, Error> {
        let mut command = self.configured(auth, lfs_config(remote));
        command
            .arg("-C")
            .arg(cache)
            .args(["lfs", "fetch", "--all"])
            .arg(remote.as_str())
            .arg("--stdin");
        let input: String = tips.iter().map(|tip| format!("{tip}\n")).collect();
        self.run_lfs(command, input, "download LFS objects").await
    }

    /// Uploads the LFS objects `oids` from the cache to `remote`, which takes only those it
    /// lacks (GIT-21). What `git-lfs` said if any didn't land.
    pub(crate) async fn lfs_push(
        &self,
        cache: &Path,
        remote: &Url,
        auth: Option<&GitAuth>,
        oids: &[&str],
    ) -> Result<Option<String>, Error> {
        let mut command = self.configured(auth, lfs_config(remote));
        command
            .arg("-C")
            .arg(cache)
            .args(["lfs", "push", "--object-id"])
            .arg(remote.as_str())
            .arg("--stdin");
        let input: String = oids.iter().map(|oid| format!("{oid}\n")).collect();
        self.run_lfs(command, input, "upload LFS objects").await
    }

    /// Runs a `git-lfs` command with `input` on its standard input: its complaint when it
    /// fails, or an error when it can't run at all.
    async fn run_lfs(
        &self,
        mut command: tokio::process::Command,
        input: String,
        what: &'static str,
    ) -> Result<Option<String>, Error> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(Error::io(format!("running git to {what}")))?;
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let writer = tokio::spawn(async move {
            let _ = stdin.write_all(input.as_bytes()).await;
        });
        let output = child
            .wait_with_output()
            .await
            .map_err(Error::io(format!("running git to {what}")))?;
        let _ = writer.await;
        Ok((!output.status.success()).then(|| complaint(&output.stderr)))
    }

    /// The LFS objects reachable from `tips` and not from `excluded` in a local repository,
    /// by their oid, each with the size its pointer states: an object once, however many
    /// pointers name it. A tip or an object the repository doesn't hold counts nothing.
    pub(crate) async fn lfs_objects(
        &self,
        repository: &Path,
        tips: &[&str],
        excluded: &[&str],
    ) -> Result<BTreeMap<String, u64>, Error> {
        let candidates = self.small_blobs(repository, tips, excluded).await?;
        if candidates.is_empty() {
            return Ok(BTreeMap::new());
        }
        let mut command = self.command(None);
        command
            .arg("-C")
            .arg(repository)
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(Error::io("running git to read blobs"))?;
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let input: String = candidates.iter().map(|id| format!("{id}\n")).collect();
        let writer = tokio::spawn(async move {
            let _ = stdin.write_all(input.as_bytes()).await;
        });
        let mut reader = BufReader::new(child.stdout.take().expect("stdout is piped"));
        let mut objects = BTreeMap::new();
        let mut header = String::new();
        loop {
            header.clear();
            let read = reader
                .read_line(&mut header)
                .await
                .map_err(Error::io("reading git's blobs"))?;
            if read == 0 {
                break;
            }
            // `<id> <type> <size>`, then the content and a newline; `<id> missing` alone.
            let mut fields = header.split_whitespace();
            let (Some(_), Some(kind), Some(size)) = (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let size: usize = size.parse().map_err(|_| unexpected())?;
            let mut content = vec![0; size + 1];
            reader
                .read_exact(&mut content)
                .await
                .map_err(Error::io("reading git's blobs"))?;
            content.pop();
            if kind == "blob"
                && let Some((oid, size)) = pointer(&content)
            {
                objects.insert(oid, size);
            }
        }
        let _ = writer.await;
        let output = child
            .wait_with_output()
            .await
            .map_err(Error::io("running git to read blobs"))?;
        if !output.status.success() {
            return Err(failed(&output.stderr));
        }
        Ok(objects)
    }

    /// The blobs under [`POINTER_LIMIT`] reachable from `tips` and not from `excluded`:
    /// `rev-list` filtered to them, piped into `cat-file --batch-check` for each object's
    /// type and size.
    async fn small_blobs(
        &self,
        repository: &Path,
        tips: &[&str],
        excluded: &[&str],
    ) -> Result<Vec<String>, Error> {
        let mut list = self.command(None);
        list.arg("-C")
            .arg(repository)
            .args([
                "rev-list",
                "--objects",
                "--no-object-names",
                &format!("--filter=blob:limit={POINTER_LIMIT}"),
                "--missing=allow-any",
                "--ignore-missing",
                "--stdin",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut lister = list
            .spawn()
            .map_err(Error::io("running git to list objects"))?;
        let mut stdin = lister.stdin.take().expect("stdin is piped");
        let input = revisions(tips, excluded);
        let writer = tokio::spawn(async move {
            let _ = stdin.write_all(input.as_bytes()).await;
        });
        let listed: Stdio = lister
            .stdout
            .take()
            .expect("stdout is piped")
            .try_into()
            .map_err(Error::io("piping git's object list"))?;
        let mut check = self.command(None);
        check
            .arg("-C")
            .arg(repository)
            .args([
                "cat-file",
                "--batch-check=%(objecttype) %(objectsize) %(objectname)",
            ])
            .stdin(listed)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut checker = check
            .spawn()
            .map_err(Error::io("running git to read object sizes"))?;
        let mut lines = BufReader::new(checker.stdout.take().expect("stdout is piped")).lines();
        let mut blobs = Vec::new();
        while let Some(line) = lines
            .next_line()
            .await
            .map_err(Error::io("reading git's object sizes"))?
        {
            let mut fields = line.split(' ');
            if fields.next() != Some("blob") {
                continue;
            }
            let small = fields
                .next()
                .and_then(|size| size.parse::<u64>().ok())
                .is_some_and(|size| size < POINTER_LIMIT);
            if let (true, Some(id)) = (small, fields.next()) {
                blobs.push(id.to_string());
            }
        }
        let _ = writer.await;
        let listed = lister
            .wait_with_output()
            .await
            .map_err(Error::io("running git to list objects"))?;
        let checked = checker
            .wait_with_output()
            .await
            .map_err(Error::io("running git to read object sizes"))?;
        for status in [
            (listed.status, listed.stderr),
            (checked.status, checked.stderr),
        ] {
            if !status.0.success() {
                return Err(failed(&status.1));
            }
        }
        Ok(blobs)
    }
}

/// Whether the cache holds the LFS object `oid`, whole: `git-lfs` moves an object into
/// place only once it is downloaded and checked.
pub(crate) fn lfs_held(cache: &Path, oid: &str) -> bool {
    object_path(cache, oid).is_some_and(|path| path.is_file())
}

/// Where a local repository keeps the LFS object `oid`, as `git-lfs` lays it out; none for
/// what isn't an oid.
fn object_path(repository: &Path, oid: &str) -> Option<PathBuf> {
    let valid = oid.len() == 64 && oid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    valid.then(|| {
        repository
            .join("lfs/objects")
            .join(&oid[..2])
            .join(&oid[2..4])
            .join(oid)
    })
}

/// The configuration a `git-lfs` command for `remote` runs with: the remote's own LFS
/// endpoint, `<remote>.git/info/lfs` as every forge serves it, for downloads and uploads,
/// so that a repository's `.lfsconfig` can't send its objects elsewhere; and no lock
/// verification, since Strait holds no lock.
fn lfs_config(remote: &Url) -> Vec<(String, String)> {
    let url = remote.as_str().trim_end_matches('/');
    let endpoint = if url.ends_with(".git") {
        format!("{url}/info/lfs")
    } else {
        format!("{url}.git/info/lfs")
    };
    vec![
        ("lfs.url".into(), endpoint.clone()),
        ("lfs.pushurl".into(), endpoint),
        ("lfs.locksverify".into(), "false".into()),
    ]
}

/// The oid and size a Git LFS pointer file names, if `content` is one: its first line names
/// the specification, then `oid sha256:<64 hex digits>` and `size <bytes>`, among others.
fn pointer(content: &[u8]) -> Option<(String, u64)> {
    let text = std::str::from_utf8(content).ok()?;
    let mut lines = text.lines();
    let version = lines.next()?.strip_prefix("version ")?;
    if version != "https://git-lfs.github.com/spec/v1"
        && version != "https://hawser.github.com/spec/v1"
    {
        return None;
    }
    let (mut oid, mut size) = (None, None);
    for line in lines {
        if let Some(value) = line.strip_prefix("oid sha256:") {
            let valid = value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit());
            oid = valid.then(|| value.to_ascii_lowercase());
        } else if let Some(value) = line.strip_prefix("size ") {
            size = value.parse().ok();
        }
    }
    Some((oid?, size?))
}

fn failed(stderr: &[u8]) -> Error {
    Error::Git(GitError::Failed {
        what: WHAT,
        complaint: complaint(stderr),
    })
}

fn unexpected() -> Error {
    Error::Git(GitError::UnexpectedAnswer { what: WHAT })
}

#[cfg(test)]
mod tests {
    use strait_sdk::model::ObjectFormat;

    use super::*;

    const OID_A: &str = "4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393";
    const OID_B: &str = "1f2e3d4c5b6a79881f2e3d4c5b6a79881f2e3d4c5b6a79881f2e3d4c5b6a7988";

    fn pointer_text(oid: &str, size: u64) -> String {
        format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {size}\n")
    }

    #[test]
    fn a_pointer_names_its_oid_and_size_and_nothing_else_is_one() {
        assert_eq!(
            pointer(pointer_text(OID_A, 12_345).as_bytes()),
            Some((OID_A.to_string(), 12_345))
        );
        let extended = format!(
            "version https://git-lfs.github.com/spec/v1\next-0-foo sha256:{OID_B}\noid sha256:{OID_A}\nsize 7\n"
        );
        assert_eq!(pointer(extended.as_bytes()), Some((OID_A.to_string(), 7)));
        for not_one in [
            "just text\n".to_string(),
            format!("version https://example.com/spec\noid sha256:{OID_A}\nsize 1\n"),
            "version https://git-lfs.github.com/spec/v1\noid sha256:abc\nsize 1\n".into(),
            format!("version https://git-lfs.github.com/spec/v1\noid sha256:{OID_A}\n"),
        ] {
            assert_eq!(pointer(not_one.as_bytes()), None, "{not_one}");
        }
        assert_eq!(pointer(&[0xff, 0xfe]), None);
    }

    fn sh(dir: &Path, script: &str) -> String {
        let output = std::process::Command::new("sh")
            .arg("-ec")
            .arg(script)
            .current_dir(dir)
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

    /// The pointers the tips reach, each object once, a big blob and a plain small one
    /// left out, and a pointer only another branch reaches not counted.
    #[tokio::test]
    async fn the_lfs_objects_a_repositorys_tips_reach_are_read_from_their_pointers() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("work")).unwrap();
        std::fs::write(root.join("a.pointer"), pointer_text(OID_A, 5_000_000)).unwrap();
        std::fs::write(root.join("b.pointer"), pointer_text(OID_B, 70)).unwrap();
        sh(
            &root.join("work"),
            "git init -q -b main .
             cp ../a.pointer model.bin && cp ../a.pointer copy.bin
             echo plain > notes.txt && head -c 5000 /dev/zero > big.dat
             git add . && git commit -qm one
             git checkout -qb other && cp ../b.pointer other.bin && git add . && git commit -qm two
             git checkout -q main",
        );
        let git = Git::new();
        let work = root.join("work");
        let main = sh(&work, "git rev-parse main");
        let other = sh(&work, "git rev-parse other");
        let objects = git.lfs_objects(&work, &[main.trim()], &[]).await.unwrap();
        assert_eq!(objects, BTreeMap::from([(OID_A.to_string(), 5_000_000)]));
        let both = git
            .lfs_objects(
                &work,
                &[main.trim(), other.trim(), "0".repeat(40).as_str()],
                &[],
            )
            .await
            .unwrap();
        assert_eq!(
            both,
            BTreeMap::from([(OID_A.to_string(), 5_000_000), (OID_B.to_string(), 70)])
        );
        // A repository with no pointer reaches none.
        let empty = root.join("empty.git");
        git.init_bare(&empty, ObjectFormat::Sha1).await.unwrap();
        assert!(git.lfs_objects(&empty, &[], &[]).await.unwrap().is_empty());
    }
}

#[cfg(test)]
mod transfer_tests {
    use strait_fake_forge::Forge;

    use super::*;

    const TOKEN: &str = "fake-SENTINEL-token";

    #[test]
    fn the_lfs_endpoint_is_the_remotes_own() {
        let endpoint = |remote: &str| lfs_config(&Url::parse(remote).unwrap())[0].1.clone();
        assert_eq!(
            endpoint("https://github.com/acme/widgets.git"),
            "https://github.com/acme/widgets.git/info/lfs"
        );
        assert_eq!(
            endpoint("https://forgejo.example/acme/widgets"),
            "https://forgejo.example/acme/widgets.git/info/lfs"
        );
    }

    fn sh(dir: &Path, script: &str) -> String {
        let output = std::process::Command::new("sh")
            .arg("-ec")
            .arg(script)
            .current_dir(dir)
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

    async fn forge(root: &Path) -> Forge {
        let forge = Forge::serve(root, || jiff::Timestamp::UNIX_EPOCH).await;
        forge.organization("acme");
        forge.user("strait", TOKEN);
        forge.repository("acme", "widgets");
        forge
    }

    fn remote(forge: &Forge) -> Url {
        forge.url().join("git/acme/widgets.git").unwrap()
    }

    /// GIT-21: the objects a tip reaches come down into the cache, an object the source
    /// lacks is left out with git-lfs's complaint, and the cache's objects go up to a
    /// destination, which then holds them.
    #[tokio::test(flavor = "multi_thread")]
    async fn lfs_objects_come_down_into_the_cache_and_go_up_to_a_destination() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let source = forge(&root.join("source")).await;
        let destination = forge(&root.join("destination")).await;
        let pointer = source.lfs_object("acme", "widgets", b"weights\n");
        let held = source.lfs_objects("acme", "widgets").pop_first().unwrap();
        let missing = "c".repeat(64);
        std::fs::write(root.join("a.pointer"), &pointer).unwrap();
        std::fs::write(
            root.join("b.pointer"),
            format!("version https://git-lfs.github.com/spec/v1\noid sha256:{missing}\nsize 3\n"),
        )
        .unwrap();
        sh(
            root,
            "git init -q -b main work
             cp a.pointer work/model.bin && git -C work add . && git -C work commit -qm one
             git -C work tag one
             cp b.pointer work/gone.bin && git -C work add . && git -C work commit -qm two
             git init -q --bare cache.git && git -C cache.git fetch -q ../work main:main one:one",
        );
        let cache = root.join("cache.git");
        let one = sh(root, "git -C cache.git rev-parse one")
            .trim()
            .to_string();
        let main = sh(root, "git -C cache.git rev-parse main")
            .trim()
            .to_string();
        let git = Git::new();
        git.check_lfs().await.unwrap();
        let auth = |forge: &Forge| GitAuth::new(forge.url(), &format!("Bearer {TOKEN}"));

        let objects = git.lfs_objects(&cache, &[&main], &[&one]).await.unwrap();
        assert_eq!(
            objects,
            BTreeMap::from([(missing.clone(), 3)]),
            "only main's own"
        );

        let complaint = git
            .lfs_fetch(&cache, &remote(&source), Some(&auth(&source)), &[&one])
            .await
            .unwrap();
        assert_eq!(complaint, None);
        assert!(lfs_held(&cache, &held));
        let complaint = git
            .lfs_fetch(&cache, &remote(&source), Some(&auth(&source)), &[&main])
            .await
            .unwrap();
        assert!(complaint.is_some(), "the source lacks one");
        assert!(!lfs_held(&cache, &missing));
        assert!(!lfs_held(&cache, "not an oid"));

        let complaint = git
            .lfs_push(
                &cache,
                &remote(&destination),
                Some(&auth(&destination)),
                &[&held],
            )
            .await
            .unwrap();
        assert_eq!(complaint, None);
        assert_eq!(destination.lfs_objects("acme", "widgets"), [held].into());
    }
}
