// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The commit a stage pushes, made in a repository of its own by the `git` program.

use std::io::{Error, Result};
use std::path::Path;

use jiff::Timestamp;
use strait_kit::Push;
use tempfile::TempDir;
use tokio::process::Command;

/// A local repository with one commit, and the refs to push from it.
pub struct Committed {
    work: TempDir,
    pub refs: Vec<String>,
}

impl Committed {
    pub fn at(&self) -> &Path {
        self.work.path()
    }
}

/// Commits what `push` has, dated as it says.
pub async fn commit(push: &Push<'_>) -> Result<Committed> {
    let work = tempfile::tempdir()?;
    let at = work.path();
    git(at, &["init", "--quiet", "--initial-branch", "main"], None).await?;
    for (name, content) in push.files {
        let file = at.join(name);
        std::fs::create_dir_all(file.parent().expect("it is in the repository"))?;
        std::fs::write(file, content)?;
    }
    git(at, &["add", "--all"], None).await?;
    let commit = ["commit", "--quiet", "--allow-empty", "--message", "Kit"];
    git(at, &commit, push.committed_at).await?;
    let mut refs = vec!["+main:refs/heads/main".to_string()];
    if let Some(tag) = push.tag {
        match tag.tagged_at {
            Some(tagged) => {
                let annotate = ["tag", "--annotate", "--message", "Kit", tag.name];
                git(at, &annotate, Some(tagged)).await?;
            }
            None => git(at, &["tag", tag.name], None).await?,
        }
        refs.push(format!("+refs/tags/{0}:refs/tags/{0}", tag.name));
    }
    Ok(Committed { work, refs })
}

async fn git(at: &Path, args: &[&str], date: Option<Timestamp>) -> Result<()> {
    let mut git = Command::new("git");
    git.env("GIT_CONFIG_NOSYSTEM", "1");
    git.env("GIT_CONFIG_GLOBAL", "/dev/null");
    let date = date.map(|date| format!("{} +0000", date.as_second()));
    for role in ["AUTHOR", "COMMITTER"] {
        git.env(format!("GIT_{role}_NAME"), "Strait's conformance kit");
        git.env(format!("GIT_{role}_EMAIL"), "kit@example.invalid");
        if let Some(date) = &date {
            git.env(format!("GIT_{role}_DATE"), date);
        }
    }
    let output = git.arg("-C").arg(at).args(args).output().await?;
    match output.status.success() {
        true => Ok(()),
        false => Err(Error::other("git refused it")),
    }
}
