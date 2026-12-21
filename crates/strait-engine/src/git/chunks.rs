// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What cutting a push into chunks takes from Git (GIT-27): a branch's new commits, oldest
//! first, and a push refused for its size told apart from other refusals.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Stdio;

use super::{Git, Pushed, complaint, revisions};
use crate::{Error, GitError};

/// The words of Git's own refusal of a pack over `receive.maxInputSize`, which GitLab's and
/// GitHub's refusals carry too.
const SIZE_REFUSAL: &str = "pack exceeds maximum allowed size";

/// Whether the destination refused the push for its size.
pub(crate) fn refused_for_size(result: &Pushed) -> bool {
    matches!(result, Pushed::Refused(why) if why.contains(SIZE_REFUSAL))
}

/// A push whose pack the destination refused for its size gets every ref it refused
/// marked so: Git reports each as `[remote rejected] (unpacker error)`, and says why only
/// in the remote's own lines.
pub(super) fn mark_size_refusal(reported: &mut BTreeMap<String, Pushed>, stderr: &[u8]) {
    if !String::from_utf8_lossy(stderr).contains(SIZE_REFUSAL) {
        return;
    }
    for result in reported.values_mut() {
        if let Pushed::Refused(why) = result
            && why.starts_with("[remote rejected]")
        {
            *why = format!("[remote rejected] ({SIZE_REFUSAL})");
        }
    }
}

impl Git {
    /// The commits of `tip`'s first-parent line that `excluded` doesn't reach, oldest
    /// first, `tip` last: the successive commits a branch is pushed in. A value the
    /// repository doesn't hold excludes nothing.
    pub(crate) async fn first_parents(
        &self,
        repository: &Path,
        tip: &str,
        excluded: &[&str],
    ) -> Result<Vec<String>, Error> {
        let mut command = self.command(None);
        command
            .arg("-C")
            .arg(repository)
            .args([
                "rev-list",
                "--first-parent",
                "--reverse",
                "--ignore-missing",
                "--stdin",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(Error::io("running git to list a branch's commits"))?;
        let input = revisions(&[tip], excluded);
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let writer = tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;
            let _ = stdin.write_all(input.as_bytes()).await;
        });
        let output = child
            .wait_with_output()
            .await
            .map_err(Error::io("running git to list a branch's commits"))?;
        let _ = writer.await;
        if !output.status.success() {
            return Err(Error::Git(GitError::Failed {
                what: "list a branch's commits",
                complaint: complaint(&output.stderr),
            }));
        }
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_string)
            .collect())
    }
}

impl Git {
    /// The commits `tip` reaches that descend from `base`, an ancestor of it: those a
    /// branch at `base` goes through as it moves forward to `tip`.
    pub(crate) async fn descendants(
        &self,
        repository: &Path,
        tip: &str,
        base: &str,
    ) -> Result<BTreeSet<String>, Error> {
        let mut command = self.command(None);
        command.arg("-C").arg(repository).args([
            "rev-list",
            "--ancestry-path",
            tip,
            &format!("^{base}"),
        ]);
        let output = command
            .output()
            .await
            .map_err(Error::io("running git to list a branch's commits"))?;
        if !output.status.success() {
            return Err(Error::Git(GitError::Failed {
                what: "list a branch's commits",
                complaint: complaint(&output.stderr),
            }));
        }
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_string)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use strait_sdk::model::ObjectFormat;

    use super::*;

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

    /// A branch's first-parent line past what is excluded, oldest first, a merged side
    /// branch's own commits left out; what a push of it sends is what the excluded values
    /// don't reach.
    #[tokio::test]
    async fn a_branch_is_listed_in_its_successive_commits_past_what_the_replica_holds() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        sh(
            root,
            "git init -q -b main .
             for n in 1 2 3; do head -c 20000 /dev/urandom > f$n; git add f$n; git commit -qm c$n; done
             git checkout -qb side HEAD~1 && echo side > s && git add s && git commit -qm side
             git checkout -q main && git merge -q --no-edit side
             echo four > f4 && git add f4 && git commit -qm c4",
        );
        let id = |rev: &str| sh(root, &format!("git rev-parse {rev}")).trim().to_string();
        // c1, c2, c3, then the merge of a side branch off c2, then c4.
        let (one, two, three) = (id("main~4"), id("main~3"), id("main~2"));
        let (merge, four) = (id("main~1"), id("main"));
        let git = Git::new();
        let line = git.first_parents(root, &four, &[&one]).await.unwrap();
        assert_eq!(
            line,
            [two.clone(), three.clone(), merge.clone(), four.clone()]
        );
        let none = git.first_parents(root, &four, &[&four]).await.unwrap();
        assert!(none.is_empty(), "{none:?}");
        // A value the repository doesn't hold excludes nothing.
        let unknown = "0".repeat(40);
        let all = git.first_parents(root, &four, &[&unknown]).await.unwrap();
        assert_eq!(all, [one, two, three.clone(), merge, four.clone()]);

        let whole = git.disk_usage(root, &[&four], &[]).await.unwrap();
        let past_three = git.disk_usage(root, &[&four], &[&three]).await.unwrap();
        assert!(whole > 60_000, "{whole}");
        assert!(past_three < 5_000, "{past_three}");
        let empty = root.join("empty.git");
        git.init_bare(&empty, ObjectFormat::Sha1).await.unwrap();
        assert_eq!(git.disk_usage(&empty, &[], &[]).await.unwrap(), 0);
    }

    #[test]
    fn a_push_refused_for_its_size_is_marked_so_and_no_other_refusal_is() {
        let reported = || {
            BTreeMap::from([
                (
                    "refs/heads/main".to_string(),
                    Pushed::Refused("[remote rejected] (unpacker error)".into()),
                ),
                ("refs/heads/kept".to_string(), Pushed::Stale),
                (
                    "refs/heads/hook".to_string(),
                    Pushed::Refused("[rejected] (non-fast-forward)".into()),
                ),
            ])
        };
        let mut sized = reported();
        mark_size_refusal(
            &mut sized,
            b"remote: fatal: pack exceeds maximum allowed size\nerror: unpack failed",
        );
        assert!(refused_for_size(&sized["refs/heads/main"]));
        assert!(!refused_for_size(&sized["refs/heads/hook"]));
        assert_eq!(sized["refs/heads/kept"], Pushed::Stale);
        let mut other = reported();
        mark_size_refusal(
            &mut other,
            b"error: unpack failed: index-pack abnormal exit",
        );
        assert_eq!(other, reported());
    }
}
