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

use std::collections::{BTreeMap, BTreeSet};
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

    /// Downloads into the cache, from `remote`, the LFS objects the history of `tips`
    /// reaches that it doesn't hold (GIT-21). An object the remote can't serve is left out,
    /// and the others still come. Whether every one came: what `git-lfs` says of the others
    /// can echo the forge's answer, which no log holds (ADR 0016).
    pub(crate) async fn lfs_fetch(
        &self,
        cache: &Path,
        remote: &Url,
        auth: Option<&GitAuth>,
        tips: &[&str],
    ) -> Result<bool, Error> {
        let mut command = self.lfs_command(remote, auth);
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
    /// lacks (GIT-21). Whether every one landed.
    pub(crate) async fn lfs_push(
        &self,
        cache: &Path,
        remote: &Url,
        auth: Option<&GitAuth>,
        oids: &[&str],
    ) -> Result<bool, Error> {
        let mut command = self.lfs_command(remote, auth);
        command
            .arg("-C")
            .arg(cache)
            .args(["lfs", "push", "--object-id"])
            .arg(remote.as_str())
            .arg("--stdin");
        let input: String = oids.iter().map(|oid| format!("{oid}\n")).collect();
        self.run_lfs(command, input, "upload LFS objects").await
    }

    /// A command for `git-lfs` to run with `remote`. Its credential goes to the batch API
    /// alone: what that answers names the header each transfer wants, and `git-lfs` would add
    /// ours to it on the forge's own origin, where GitLab serves its transfers and refuses a
    /// request with two `Authorization` headers.
    fn lfs_command(&self, remote: &Url, auth: Option<&GitAuth>) -> tokio::process::Command {
        let endpoint = lfs_endpoint(remote);
        let auth = auth.map(|auth| auth.only_to(format!("{endpoint}/objects/batch")));
        self.configured(auth.as_ref(), lfs_config(endpoint))
    }

    /// Runs a `git-lfs` command with `input` on its standard input: whether it succeeded, or
    /// an error when it can't run at all.
    async fn run_lfs(
        &self,
        mut command: tokio::process::Command,
        input: String,
        what: &'static str,
    ) -> Result<bool, Error> {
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
        Ok(output.status.success())
    }

    /// The LFS objects reachable from `tips` and not from `excluded` in a local repository,
    /// by their oid, each with the size its pointer states: an object once, however many
    /// pointers name it. A tip or an object the repository doesn't hold counts nothing, and
    /// neither does a pointer of size 0, whose content `git-lfs` makes empty without
    /// transferring any object.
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
                && size > 0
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

/// A remote's own LFS endpoint, `<remote>.git/info/lfs` as every forge serves it.
fn lfs_endpoint(remote: &Url) -> String {
    let url = remote.as_str().trim_end_matches('/');
    if url.ends_with(".git") {
        format!("{url}/info/lfs")
    } else {
        format!("{url}.git/info/lfs")
    }
}

/// The configuration a `git-lfs` command runs with: `endpoint` for downloads and uploads, so
/// that a repository's `.lfsconfig` can't send its objects elsewhere; and no lock
/// verification, since Strait holds no lock.
fn lfs_config(endpoint: String) -> Vec<(String, String)> {
    vec![
        ("lfs.url".into(), endpoint.clone()),
        ("lfs.pushurl".into(), endpoint),
        ("lfs.locksverify".into(), "false".into()),
    ]
}

/// The specifications a pointer's `version` may name, as `git-lfs` takes them: its early
/// ones too.
const POINTER_VERSIONS: [&str; 3] = [
    "https://git-lfs.github.com/spec/v1",
    "https://hawser.github.com/spec/v1",
    "http://git-media.io/v/2",
];

/// The oid and size a Git LFS pointer file names, if `content` is one, read as `git-lfs`
/// reads it, so that Strait counts and copies exactly the objects `git-lfs` downloads: the
/// content trimmed, blank lines skipped, then `version`, `oid sha256:<64 lowercase hex
/// digits>` and `size <bytes>` in that order and nothing after, with extension lines
/// anywhere before `size`. An extension's key given twice takes its last value, and no
/// two extensions share a priority.
fn pointer(content: &[u8]) -> Option<(String, u64)> {
    const KEYS: [&str; 3] = ["version", "oid", "size"];
    let text = std::str::from_utf8(content).ok()?.trim();
    let mut values: Vec<&str> = Vec::with_capacity(KEYS.len());
    let mut extensions: BTreeMap<&str, &str> = BTreeMap::new();
    for line in text.lines().filter(|line| !line.is_empty()) {
        let (key, value) = line.split_once(' ')?;
        let expected = KEYS.get(values.len())?;
        if key == *expected {
            values.push(value);
        } else if extension_priority(key).is_some() {
            extensions.insert(key, value);
        } else {
            return None;
        }
    }
    let [version, oid, size] = values[..] else {
        return None;
    };
    if !POINTER_VERSIONS.contains(&version) {
        return None;
    }
    let mut priorities = BTreeSet::new();
    for (key, value) in extensions {
        let fresh = extension_priority(key).is_some_and(|priority| priorities.insert(priority));
        if !fresh || sha256(value).is_none() {
            return None;
        }
    }
    let oid = sha256(oid)?;
    let size = u64::try_from(size.parse::<i64>().ok()?).ok()?;
    Some((oid.to_string(), size))
}

/// The priority of an extension's pointer line, if `key` is one, as `git-lfs` matches it:
/// `ext-<digit>-` and a name starting with an ASCII letter, a digit or `_`.
fn extension_priority(key: &str) -> Option<u8> {
    let rest = key.strip_prefix("ext-")?.as_bytes();
    match rest {
        [digit, b'-', first, ..]
            if digit.is_ascii_digit() && (first.is_ascii_alphanumeric() || *first == b'_') =>
        {
            Some(*digit)
        }
        _ => None,
    }
}

/// The oid of `sha256:<oid>`, 64 lowercase hexadecimal digits.
fn sha256(value: &str) -> Option<&str> {
    let oid = value.strip_prefix("sha256:")?;
    let valid = oid.len() == 64 && oid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    valid.then_some(oid)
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

    /// Each case as git-lfs 3.8.1's `git lfs pointer --check` answers it: a blob Strait
    /// counts is one `git-lfs` downloads, and one it downloads Strait counts.
    #[test]
    fn a_pointer_is_read_as_git_lfs_reads_it() {
        let ext = format!("ext-0-foo sha256:{OID_B}");
        let upper = OID_A.to_ascii_uppercase();
        let v1 = "version https://git-lfs.github.com/spec/v1";
        let taken = [
            format!("{v1}\noid sha256:{OID_A}\nsize 7"),
            format!("version http://git-media.io/v/2\noid sha256:{OID_A}\nsize 7\n"),
            format!("version https://hawser.github.com/spec/v1\noid sha256:{OID_A}\nsize 7\n"),
            format!("{v1}\r\noid sha256:{OID_A}\r\nsize 7\r\n"),
            format!("\n  {v1}\n\noid sha256:{OID_A}\nsize 7\n"),
            format!("{v1}\noid sha256:{OID_A}\nsize +7\n"),
            format!("{v1}\noid sha256:{OID_A}\nsize 007\n"),
            format!("{ext}\n{v1}\noid sha256:{OID_A}\nsize 7\n"),
            format!("{v1}\noid sha256:{OID_A}\n{ext}\nsize 7\n"),
            format!("{v1}\noid sha256:{OID_A}\nsize 7  \n\n"),
            // An extension's key given twice takes its last value.
            format!("{v1}\next-0-foo bar\n{ext}\noid sha256:{OID_A}\nsize 7\n"),
            format!("{v1}\next-0-foo bar\noid sha256:{OID_A}\n{ext}\nsize 7\n"),
            format!("{v1}\n{ext}\next-0-foo sha256:{OID_A}\noid sha256:{OID_A}\nsize 7\n"),
            format!("{v1}\n{ext}\next-1-bar sha256:{OID_A}\noid sha256:{OID_A}\nsize 7\n"),
            format!("{v1}\next-0-foo! sha256:{OID_B}\noid sha256:{OID_A}\nsize 7\n"),
            format!("{v1}\next-0-foo-bar sha256:{OID_B}\noid sha256:{OID_A}\nsize 7\n"),
            format!("{v1}\next-0-_ sha256:{OID_B}\noid sha256:{OID_A}\nsize 7\n"),
            format!("{v1}\next-0-1 sha256:{OID_B}\noid sha256:{OID_A}\nsize 7\n"),
            format!("{v1}\next-0-Foo sha256:{OID_B}\noid sha256:{OID_A}\nsize 7\n"),
        ];
        for one in taken {
            assert_eq!(
                pointer(one.as_bytes()),
                Some((OID_A.to_string(), 7)),
                "{one:?}"
            );
        }
        let refused = [
            format!("{v1}\noid sha256:{OID_A}\nsize 7\nextra\n"),
            format!("{v1}\noid sha256:{OID_A}\nsize 7\nzzz 1\n"),
            format!("{v1}\noid sha256:{OID_A}\nsize 7\n{ext}\n"),
            format!("{v1}\nsize 7\noid sha256:{OID_A}\n"),
            format!("{v1}\noid sha256:{OID_A}\noid sha256:{OID_A}\nsize 7\n"),
            format!("{v1}\noid sha256:{upper}\nsize 7\n"),
            format!("{v1}\noid sha256:{OID_A}a\nsize 7\n"),
            format!("{v1}\noid sha512:{OID_A}\nsize 7\n"),
            format!("{v1}\noid sha256:{OID_A} \nsize 7\n"),
            format!("{v1} \noid sha256:{OID_A}\nsize 7\n"),
            format!("version\thttps://git-lfs.github.com/spec/v1\noid sha256:{OID_A}\nsize 7\n"),
            format!("{v1}\noid sha256:{OID_A}\nsize -7\n"),
            format!("{v1}\noid sha256:{OID_A}\nsize  7\n"),
            format!("{v1}\noid sha256:{OID_A}\nsize 99999999999999999999\n"),
            format!("{v1}\next-10-foo sha256:{OID_B}\noid sha256:{OID_A}\nsize 7\n"),
            format!("{v1}\next-0-foo bar\noid sha256:{OID_A}\nsize 7\n"),
            format!("{v1}\next-0-foo sha256:{upper}\noid sha256:{OID_A}\nsize 7\n"),
            format!("version https://git-lfs.github.com/spec/v2\noid sha256:{OID_A}\nsize 7\n"),
            format!("{v1}\n"),
            format!("{v1}\n  oid sha256:{OID_A}\nsize 7\n"),
            format!("{v1}\n\toid sha256:{OID_A}\nsize 7\n"),
            format!("{v1}\n{ext}\next-0-foo bar\noid sha256:{OID_A}\nsize 7\n"),
            format!("{v1}\n{ext}\next-0-bar sha256:{OID_A}\noid sha256:{OID_A}\nsize 7\n"),
            format!("{v1}\next-0-! sha256:{OID_B}\noid sha256:{OID_A}\nsize 7\n"),
            format!("{v1}\next-0--foo sha256:{OID_B}\noid sha256:{OID_A}\nsize 7\n"),
            format!("{v1}\next-0-é sha256:{OID_B}\noid sha256:{OID_A}\nsize 7\n"),
        ];
        for not_one in refused {
            assert_eq!(pointer(not_one.as_bytes()), None, "{not_one:?}");
        }
        let largest = format!("{v1}\noid sha256:{OID_A}\nsize 9223372036854775807\n");
        assert_eq!(pointer(largest.as_bytes()).unwrap().1, i64::MAX as u64);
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
    /// left out, a pointer only another branch reaches not counted, and an empty object,
    /// which `git-lfs` never transfers, left out.
    #[tokio::test]
    async fn the_lfs_objects_a_repositorys_tips_reach_are_read_from_their_pointers() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("work")).unwrap();
        std::fs::write(root.join("a.pointer"), pointer_text(OID_A, 5_000_000)).unwrap();
        std::fs::write(root.join("b.pointer"), pointer_text(OID_B, 70)).unwrap();
        let empty_oid = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        std::fs::write(root.join("empty.bin"), pointer_text(empty_oid, 0)).unwrap();
        sh(
            &root.join("work"),
            "git init -q -b main .
             cp ../a.pointer model.bin && cp ../a.pointer copy.bin && cp ../empty.bin .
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
        let endpoint = |remote: &str| lfs_endpoint(&Url::parse(remote).unwrap());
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
    /// lacks is left out, and the cache's objects go up to a destination, which then holds
    /// them. Both forges refuse a transfer that names its account twice.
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

        let fetched = git
            .lfs_fetch(&cache, &remote(&source), Some(&auth(&source)), &[&one])
            .await
            .unwrap();
        assert!(fetched);
        assert!(lfs_held(&cache, &held));
        let fetched = git
            .lfs_fetch(&cache, &remote(&source), Some(&auth(&source)), &[&main])
            .await
            .unwrap();
        assert!(!fetched, "the source lacks one");
        assert!(!lfs_held(&cache, &missing));
        assert!(!lfs_held(&cache, "not an oid"));

        let pushed = git
            .lfs_push(
                &cache,
                &remote(&destination),
                Some(&auth(&destination)),
                &[&held],
            )
            .await
            .unwrap();
        assert!(pushed);
        assert_eq!(destination.lfs_objects("acme", "widgets"), [held].into());
    }
}
