// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The data directory: `state.sqlite`, `log.sqlite`, `git/` and the `lock` file (CLI-32), with one
//! writer per deployment, held by an exclusive lock on `lock` (ST-3).

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use crate::Error;

/// An open data directory. Holding it holds the writer lock, released when it is dropped
/// or the process ends.
#[derive(Debug)]
pub struct DataDir {
    root: PathBuf,
    _lock: File,
}

impl DataDir {
    /// Opens `root`, creating it if needed, and takes the writer lock. A second process on
    /// the same directory refuses to start.
    pub fn open(root: &Path) -> Result<DataDir, Error> {
        std::fs::create_dir_all(root).map_err(Error::io(format!(
            "creating the data directory {}",
            root.display()
        )))?;
        let lock_path = root.join("lock");
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(Error::io(format!("opening {}", lock_path.display())))?;
        match fs4::FileExt::try_lock(&lock) {
            Ok(()) => Ok(DataDir {
                root: root.to_path_buf(),
                _lock: lock,
            }),
            Err(fs4::TryLockError::WouldBlock) => Err(Error::AlreadyRunning(lock_path)),
            Err(fs4::TryLockError::Error(source)) => Err(Error::Io {
                context: format!("locking {}", lock_path.display()),
                source,
            }),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The sync state, `state.sqlite` (ST-2).
    pub fn state_file(&self) -> PathBuf {
        state_file(&self.root)
    }

    /// The sync log, `log.sqlite`, apart from the state so that a backup can leave it out
    /// (ST-23).
    pub fn log_file(&self) -> PathBuf {
        self.root.join("log.sqlite")
    }

    /// The bare caches, `git/` unless `git_cache_dir` moves them (GIT-4).
    pub fn git_cache(&self, configured: Option<&Path>) -> PathBuf {
        configured
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.root.join("git"))
    }
}

/// The sync state of the data directory `root`, for what reads it without the lock.
pub(crate) fn state_file(root: &Path) -> PathBuf {
    root.join("state.sqlite")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_writer_refuses_to_start() {
        let dir = tempfile::tempdir().unwrap();
        let first = DataDir::open(dir.path()).unwrap();
        let error = DataDir::open(dir.path()).unwrap_err();
        assert!(matches!(error, Error::AlreadyRunning(_)), "{error}");
        drop(first);
        DataDir::open(dir.path()).unwrap();
    }

    #[test]
    fn the_layout_follows_the_spec() {
        let dir = tempfile::tempdir().unwrap();
        let data = DataDir::open(&dir.path().join("nested/data")).unwrap();
        assert!(data.root().join("lock").is_file());
        assert_eq!(data.state_file(), data.root().join("state.sqlite"));
        assert_eq!(data.log_file(), data.root().join("log.sqlite"));
        assert_eq!(data.git_cache(None), data.root().join("git"));
        assert_eq!(
            data.git_cache(Some(Path::new("/big/disk"))),
            PathBuf::from("/big/disk")
        );
    }
}
