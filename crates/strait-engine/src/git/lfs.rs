// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The LFS objects a repository's refs reach, read from their pointer files with Git alone,
//! as Git LFS scans for them: every blob under 1 KiB reachable from the refs, read, and
//! kept when it is a pointer. What a replica holds besides its Git objects (GIT-26).

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use super::{Git, complaint};
use crate::{Error, GitError};

/// Git LFS reads no blob of this size or more as a pointer.
const POINTER_LIMIT: u64 = 1024;

const WHAT: &str = "list a repository's LFS objects";

impl Git {
    /// The LFS objects reachable from `tips` in a local repository, by their oid, each with
    /// the size its pointer states: an object once, however many pointers name it. A tip
    /// or an object the repository doesn't hold counts nothing.
    pub(crate) async fn lfs_objects(
        &self,
        repository: &Path,
        tips: &[&str],
    ) -> Result<BTreeMap<String, u64>, Error> {
        let candidates = self.small_blobs(repository, tips).await?;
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

    /// The blobs under [`POINTER_LIMIT`] reachable from `tips`: `rev-list` filtered to them,
    /// piped into `cat-file --batch-check` for each object's type and size.
    async fn small_blobs(&self, repository: &Path, tips: &[&str]) -> Result<Vec<String>, Error> {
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
        let input: String = tips.iter().map(|tip| format!("{tip}\n")).collect();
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
        let objects = git.lfs_objects(&work, &[main.trim()]).await.unwrap();
        assert_eq!(objects, BTreeMap::from([(OID_A.to_string(), 5_000_000)]));
        let both = git
            .lfs_objects(&work, &[main.trim(), other.trim(), "0".repeat(40).as_str()])
            .await
            .unwrap();
        assert_eq!(
            both,
            BTreeMap::from([(OID_A.to_string(), 5_000_000), (OID_B.to_string(), 70)])
        );
        // A repository with no pointer reaches none.
        let empty = root.join("empty.git");
        git.init_bare(&empty, ObjectFormat::Sha1).await.unwrap();
        assert!(git.lfs_objects(&empty, &[]).await.unwrap().is_empty());
    }
}
