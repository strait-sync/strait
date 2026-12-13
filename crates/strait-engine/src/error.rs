// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Why the engine stopped, typed so that a caller can tell the causes apart.

use crate::address::AddressError;

/// Why the engine stopped.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("configuration: {0}")]
    Config(String),
    #[error(
        "another Strait process holds the data directory's lock ({0}); one process writes a deployment's state"
    )]
    AlreadyRunning(std::path::PathBuf),
    #[error("the sync state: {0}")]
    Store(#[from] rusqlite::Error),
    #[error("the sync log: {0}")]
    Log(rusqlite::Error),
    /// A command's arguments that name nothing it can act on.
    #[error("{0}")]
    Usage(String),
    /// An address that names no single repository: a usage error.
    #[error("{0}")]
    Address(#[from] AddressError),
    #[error("{0}")]
    Connector(String),
    /// A namespace a probe refused, or found no longer there: the sync changes nothing.
    #[error("{0}")]
    Namespace(String),
    #[error("git: {0}")]
    Git(#[from] GitError),
    #[error("{context}: {source}")]
    Io {
        context: String,
        source: std::io::Error,
    },
    #[error("{0} failures during the run; see the log above")]
    Failures(usize),
    /// A command that deletes something wasn't confirmed: nothing was deleted (CLI-21).
    #[error("not confirmed: nothing was deleted")]
    NotConfirmed,
}

impl Error {
    pub(crate) fn io(context: impl Into<String>) -> impl FnOnce(std::io::Error) -> Error {
        let context = context.into();
        move |source| Error::Io { context, source }
    }
}

/// What went wrong with Git: a command that failed, a Git Strait can't use, or a replica
/// whose refs aren't what Strait expected.
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    /// A command that failed, with Git's own complaint: its `fatal:` and `error:` lines,
    /// never the forge's words.
    #[error("{what}: {complaint}")]
    Failed {
        what: &'static str,
        complaint: String,
    },
    #[error("{what}: the output isn't UTF-8")]
    NotUtf8 { what: &'static str },
    #[error("{what}: an unexpected answer")]
    UnexpectedAnswer { what: &'static str },
    #[error("write the empty tree")]
    EmptyTree,
    /// `git --version` answered something else than a version.
    #[error("an unknown version: {0}")]
    UnknownVersion(String),
    #[error("Strait needs git {}.{} or later, found {found}", .needs.0, .needs.1)]
    TooOld { needs: (u32, u32), found: String },
    /// The replica's `refs/strait/replica` names another repository (GIT-20).
    #[error("the replica holds another repository marker than this repository's")]
    MarkerOfAnother,
    /// The destination refused the repository marker, with Git's summary of why.
    #[error("the repository marker was refused: {summary}")]
    MarkerRefused { summary: String },
    /// A ref moved on the replica while its tip was being kept (GIT-13).
    #[error("{name} moved on the replica while its tip was being kept")]
    TipMoved { name: String },
    #[error("{kept} already exists on the replica")]
    KeptTipExists { kept: String },
}
