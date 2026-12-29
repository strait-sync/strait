// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Strait's sync engine: scheduling, budgets, write queues, rendering and the sync state.
//!
//! The first tracer: `run_once` probes each sync's source and destination namespaces,
//! sweeps the repositories the source owns, provisions a replica for each repository with
//! none, and replicates branches and tags.

pub mod address;
pub mod check;
pub mod config;
pub mod credential;
mod daemon;
mod data_dir;
mod error;
mod git;
mod known;
mod mounts;
pub mod pacing;
pub mod paths;
pub mod purge;
mod registry;
mod render;
pub mod replica;
mod replicate;
pub mod retry;
mod schedule;
mod secret;
pub mod standalone;
mod stop;
mod store;
pub mod sync_log;

pub use daemon::{Daemon, log, run_once};
pub use data_dir::DataDir;
pub use error::{
    AppError, ConfigError, ConfigRule, ConfiguredNamespace, ConnectorError, ConnectorOperation,
    Error, GitError, NamespaceError,
};
pub use pacing::{backoff, budget, clock};
pub use registry::Registry;
pub use replicate::Report;
pub use schedule::{Costs, DeletionBound, PassCost};
pub use stop::Stop;

/// The User-Agent of every request Strait sends, which identifies no deployment (CLI-18).
pub const USER_AGENT: &str = concat!(
    "strait/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/strait-sync/strait)"
);
