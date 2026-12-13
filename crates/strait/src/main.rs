// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The `strait` command.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use strait_engine::clock::SystemClock;
use strait_engine::config::Config;
use strait_engine::paths::Environment;
use strait_engine::{DataDir, Error, Registry};

/// Usage errors exit 3 on every command (CLI-24).
const USAGE_ERROR: u8 = 3;

/// Continuous synchronization between Git forges.
#[derive(Debug, Parser)]
#[command(name = "strait", version)]
struct Cli {
    /// The configuration file. Default: $STRAIT_CONFIG, else
    /// $XDG_CONFIG_HOME/strait/strait.toml.
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,
    /// The data directory. Default: $XDG_STATE_HOME/strait.
    #[arg(long, global = true, value_name = "PATH")]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the sync.
    Run {
        /// Sweep every source once, drain the write queues and exit.
        #[arg(long)]
        once: bool,
    },
}

/// The connectors linked into this binary, all of them workspace crates (PROTO-18): the
/// core connectors, and with the `fake-forge` feature the example connector, which targets
/// only a fake forge (PROTO-34). Tests and CI build with it; a release doesn't.
fn registry() -> Registry {
    let registry = Registry::new()
        .with(strait_github::manifest, |context| {
            Arc::new(strait_github::GitHub::new(context))
        })
        .with(strait_forgejo::manifest, |context| {
            Arc::new(strait_forgejo::Forgejo::new(context))
        });
    #[cfg(feature = "fake-forge")]
    let registry = registry.with(strait_fake_forge::manifest, |context| {
        Arc::new(strait_fake_forge::FakeForge::new(context))
    });
    registry
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            let _ = error.print();
            return if error.use_stderr() {
                ExitCode::from(USAGE_ERROR)
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        // No colour codes in journald, Docker or a log shipper.
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .init();

    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("strait: starting the runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("strait: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<(), Error> {
    let environment = Environment::current();
    match cli.command {
        Command::Run { once: false } => Err(Error::Config(
            "the daemon isn't built in this release; use `strait run --once`".into(),
        )),
        Command::Run { once: true } => {
            let config_file = environment
                .config_file(cli.config)
                .ok_or_else(|| Error::Config("no configuration file: pass --config".into()))?;
            let data_dir = environment
                .data_dir(cli.data_dir)
                .ok_or_else(|| Error::Config("no data directory: pass --data-dir".into()))?;
            let config = Config::load(&config_file)?;
            let data = DataDir::open(&data_dir)?;
            let report = strait_engine::run_once(&config, &data, &registry(), &SystemClock).await?;
            tracing::info!(
                repositories = report.repositories,
                provisioned = report.provisioned,
                not_provisioned = report.not_provisioned,
                refs_pushed = report.refs_pushed,
                refs_deleted = report.refs_deleted,
                refs_refused = report.refs_refused,
                failures = report.failures,
                "run done"
            );
            if report.failures > 0 {
                return Err(Error::Failures(report.failures));
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn the_command_line_is_well_formed() {
        Cli::command().debug_assert();
    }

    #[test]
    fn run_once_parses_with_its_paths() {
        let cli = Cli::try_parse_from([
            "strait",
            "run",
            "--once",
            "--config",
            "/c.toml",
            "--data-dir",
            "/d",
        ])
        .unwrap();
        assert!(matches!(cli.command, Command::Run { once: true }));
        assert_eq!(cli.config, Some(PathBuf::from("/c.toml")));
        assert_eq!(cli.data_dir, Some(PathBuf::from("/d")));
    }

    #[test]
    fn an_unknown_flag_is_a_usage_error() {
        let error = Cli::try_parse_from(["strait", "run", "--bogus"]).unwrap_err();
        assert!(error.use_stderr());
    }
}
