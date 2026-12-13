// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Strait's sync engine: scheduling, budgets, write queues, rendering and the sync state.
//!
//! The first tracer: `run_once` probes each sync's source and destination namespaces,
//! sweeps the repositories the source owns, provisions a replica for each repository with
//! none, and replicates branches and tags.

pub mod address;
pub mod backoff;
pub mod budget;
pub mod clock;
pub mod config;
mod data_dir;
mod git;
mod kept_tips;
mod marker;
pub mod pacing;
pub mod paths;
pub mod purge;
mod registry;
mod render;
mod run;
mod secret;
mod store;
pub mod sync_log;
mod transport;

pub use data_dir::DataDir;
pub use registry::{Registry, Start};
pub use run::{Report, run_once};

/// The User-Agent of every request Strait sends, which identifies no deployment (CLI-18).
pub const USER_AGENT: &str = concat!(
    "strait/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/strait-sync/strait)"
);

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
    Address(#[from] address::AddressError),
    #[error("{0}")]
    Connector(String),
    /// A namespace a probe refused, or found no longer there: the sync changes nothing.
    #[error("{0}")]
    Namespace(String),
    #[error("git: {0}")]
    Git(String),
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
