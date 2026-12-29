// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The `strait` command.

mod configuration;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use strait_engine::check::{Mounts, Warning};
use strait_engine::clock::SystemClock;
use strait_engine::config::Config;
use strait_engine::pacing::Pacing;
use strait_engine::purge::{self, Place, Selector};
use strait_engine::{DataDir, Error, Registry};
use strait_engine::{credential, replica, retry};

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
    /// Write a starter configuration file, where there is none yet.
    Init,
    /// The configuration file.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Run the sync: sweep every source each cycle until stopped.
    Run {
        /// Sweep every source once, drain the write queues and exit.
        #[arg(long)]
        once: bool,
    },
    /// Strait's own refs on replicas.
    Refs {
        #[command(subcommand)]
        command: RefsCommand,
    },
    /// A replica that waits for a person's decision: an orphaned one, whose source
    /// repository was deleted or transferred out, or one its destination can't hold.
    Replica {
        #[command(subcommand)]
        command: ReplicaCommand,
    },
    /// The account behind a credential.
    Credential {
        #[command(subcommand)]
        command: CredentialCommand,
    },
    /// The core connectors: those Strait ships.
    Connector {
        #[command(subcommand)]
        command: ConnectorCommand,
    },
    /// Try again what a destination refused, once you fixed why (a token's scopes, a
    /// setting, a protection): the capabilities its answers downgraded, the objects it
    /// rejected and the refs its hooks refused. The next cycle writes them. Without
    /// arguments, everything; reads nothing by itself.
    Retry {
        /// Only this repository's replicas: its source full name, or id:<n> for its source
        /// id.
        repository: Option<String>,
        /// Only this destination, its organization and its replicas: its key in the
        /// configuration, or <sync>.<key>.
        #[arg(long, value_name = "DESTINATION")]
        destination: Option<String>,
        /// Only this rejected object, by its source origin as this command prints it:
        /// <instance>:<kind>:<key>. It lifts no capability and pushes no ref.
        #[arg(long, value_name = "ORIGIN")]
        object: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// Say what a run would refuse of the file, without a run: its keys, the names Strait
    /// recorded, and each namespace, credential and role, asked of the forges. Changes
    /// nothing, and exits 1 when there is a problem.
    Check,
}

#[derive(Debug, Subcommand)]
enum CredentialCommand {
    /// Accept the other account that `run` found behind a credential, such as behind a new
    /// token that belongs to someone else, and stopped for.
    Accept {
        /// The credential's key in the configuration.
        key: String,
    },
}

#[derive(Debug, Subcommand)]
enum ConnectorCommand {
    /// Serve a core connector over the standard input and output, in the connector protocol:
    /// one JSON-RPC message to a line. For testing the protocol; `strait run` needs none of it.
    /// It reads no configuration, and the requests it needs are its caller's to send.
    Serve {
        /// The connector: the kind of the instances it is for.
        name: String,
    },
}

#[derive(Debug, Subcommand)]
enum ReplicaCommand {
    /// Keep the replica as it is: it is stopped, and never made more open again.
    Keep {
        /// The repository: its source full name, or id:<n> for its source id.
        repository: String,
        /// The destination: its key in the configuration, or <sync>.<key>.
        #[arg(long, value_name = "DESTINATION")]
        destination: String,
    },
    /// Delete the replica on its destination, with everything it holds, and forget what
    /// Strait knew about it.
    Delete {
        /// The repository: its source full name, or id:<n> for its source id.
        repository: String,
        /// The destination: its key in the configuration, or <sync>.<key>.
        #[arg(long, value_name = "DESTINATION")]
        destination: String,
        /// Delete without asking.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
enum RefsCommand {
    /// Delete a repository's kept tips of one ref, or every ref of Strait's pointing at one
    /// commit, on its replicas and in the cache. Never refs/strait/replica. The replicas keep
    /// the objects until their own garbage collection.
    #[command(group = clap::ArgGroup::new("selector").required(true))]
    Purge {
        /// The repository: its source full name, or id:<n> for its source id.
        repository: String,
        /// The branch or tag whose kept tips go: main, heads/main or refs/heads/main.
        #[arg(long = "ref", value_name = "REF", group = "selector")]
        name: Option<String>,
        /// The commit whose refs go, by at least 7 digits of its id.
        #[arg(long, value_name = "SHA", group = "selector")]
        commit: Option<String>,
        /// Delete without asking.
        #[arg(long)]
        yes: bool,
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
        })
        .with(strait_gitlab::manifest, |context| {
            Arc::new(strait_gitlab::GitLab::new(context))
        });
    #[cfg(feature = "fake-forge")]
    let registry = registry.with(strait_fake_forge::manifest, |context| {
        Arc::new(strait_fake_forge::FakeForge::new(context))
    });
    registry
}

/// What paces every request of the process, on the system's clock (ENG-1 to ENG-5, ENG-13).
fn pacing() -> Pacing {
    Pacing::new(Arc::new(SystemClock))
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
        Ok(code) => code,
        Err(error) => {
            eprintln!("strait: {error}");
            match error {
                Error::Usage(_) | Error::Address(_) => ExitCode::from(USAGE_ERROR),
                _ => ExitCode::FAILURE,
            }
        }
    }
}

/// The configuration and the data directory a command runs on, the writer lock taken.
fn open(
    cli_config: Option<PathBuf>,
    cli_data_dir: Option<PathBuf>,
) -> Result<(Config, DataDir), Error> {
    let config_file = configuration::file(cli_config)?;
    let data_dir = configuration::data_dir(cli_data_dir)?;
    let config = Config::load(&config_file)?;
    if let Some(warning) = Warning::of_data_dir(&data_dir, &Mounts::current()) {
        tracing::warn!("{warning}");
    }
    let data = DataDir::open(&data_dir)?;
    Ok((config, data))
}

async fn run(cli: Cli) -> Result<ExitCode, Error> {
    let done = match cli.command {
        Command::Init => configuration::init(&configuration::file(cli.config)?),
        Command::Config {
            command: ConfigCommand::Check,
        } => {
            let config_file = configuration::file(cli.config)?;
            let data_dir = configuration::data_dir(cli.data_dir)?;
            return configuration::check(&config_file, &data_dir).await;
        }
        Command::Run { once: false } => {
            let (config, data) = open(cli.config, cli.data_dir)?;
            daemon(&config, &data).await
        }
        Command::Refs {
            command:
                RefsCommand::Purge {
                    repository,
                    name,
                    commit,
                    yes,
                },
        } => {
            let selector = match (name, commit) {
                (Some(name), None) => Selector::Ref(name),
                (None, Some(commit)) => Selector::commit(&commit)?,
                _ => unreachable!("clap takes exactly one of --ref and --commit"),
            };
            let (config, data) = open(cli.config, cli.data_dir)?;
            refs_purge(&config, &data, &repository, &selector, yes).await
        }
        Command::Replica {
            command:
                ReplicaCommand::Keep {
                    repository,
                    destination,
                },
        } => {
            let (config, data) = open(cli.config, cli.data_dir)?;
            let kept = replica::keep(
                &config,
                &data,
                &registry(),
                &pacing(),
                &repository,
                &destination,
            )
            .await?;
            println!(
                "Kept the replica {} of {} (id:{}) on {}.{}, which was {}: Strait writes \
                 nothing more to it and never makes it more open.",
                kept.replica,
                kept.repository.name,
                kept.repository.origin.key,
                kept.sync,
                kept.destination,
                kept.state
            );
            if let Some(visibility) = kept.source_visibility {
                println!("Its source was last {visibility}: restore that by hand if you wish.");
            }
            Ok(())
        }
        Command::Replica {
            command:
                ReplicaCommand::Delete {
                    repository,
                    destination,
                    yes,
                },
        } => {
            let (config, data) = open(cli.config, cli.data_dir)?;
            replica_delete(&config, &data, &repository, &destination, yes).await
        }
        Command::Connector {
            command: ConnectorCommand::Serve { name },
        } => {
            let (input, output) = (tokio::io::stdin(), tokio::io::stdout());
            registry().serve(&name, input, output).await
        }
        Command::Retry {
            repository,
            destination,
            object,
        } => {
            let (config, data) = open(cli.config, cli.data_dir)?;
            let within = retry::Within {
                repository: repository.as_deref(),
                destination: destination.as_deref(),
                object: object.as_deref(),
            };
            let retried = retry::retry(&config, &data, &registry(), &pacing(), within).await?;
            print_retried(&retried);
            Ok(())
        }
        Command::Credential {
            command: CredentialCommand::Accept { key },
        } => {
            let (config, data) = open(cli.config, cli.data_dir)?;
            let accepted = credential::accept(&config, &data, &key)?;
            println!(
                "Accepted credentials.{} as {}, which was {}: `strait run` goes on with it.",
                accepted.credential, accepted.now, accepted.before
            );
            Ok(())
        }
        Command::Run { once: true } => {
            let (config, data) = open(cli.config, cli.data_dir)?;
            let report = strait_engine::run_once(&config, &data, &registry(), &pacing()).await?;
            strait_engine::log(&report, "run done");
            if report.failures > 0 {
                return Err(Error::Failures(report.failures));
            }
            Ok(())
        }
    };
    done.map(|()| ExitCode::SUCCESS)
}

/// What `strait retry` has the next cycle try again.
fn print_retried(retried: &retry::Retried) {
    if retried.is_empty() {
        println!(
            "Nothing to retry: no capability is downgraded there, and no object or ref is \
             refused."
        );
        return;
    }
    if !retried.lifted.is_empty() {
        println!(
            "Lifted {} downgrade(s); the next cycle writes what waited on them:",
            retried.lifted.len()
        );
    }
    for lifted in &retried.lifted {
        let lacking = lifted.lacking.as_ref().map_or(String::new(), |scopes| {
            format!(", the token lacking {scopes}")
        });
        println!(
            "  {} on {}: {}{lacking}",
            lifted.capability, lifted.scope, lifted.reason
        );
    }
    if !retried.cleared.is_empty() {
        println!(
            "Cleared {} rejection(s); the next cycle writes the objects again:",
            retried.cleared.len()
        );
    }
    for cleared in &retried.cleared {
        let field = cleared
            .field
            .as_ref()
            .map_or(String::new(), |field| format!(" ({field})"));
        println!(
            "  {} on {}.{}: {}{field}",
            cleared.object(),
            cleared.sync,
            cleared.destination,
            cleared.outcome
        );
    }
    if !retried.refs.is_empty() {
        println!(
            "Freed {} refused ref(s); the next cycle pushes each again:",
            retried.refs.len()
        );
    }
    for freed in &retried.refs {
        println!(
            "  {} of id:{} on {}.{}",
            freed.name, freed.repository.key, freed.sync, freed.destination
        );
    }
}

/// `strait run`: cycles until a SIGINT or a SIGTERM. The first stops the daemon between two
/// writes, so that a create a destination accepted is always recorded; a second stops it
/// at once, and the next start resumes what it was writing, as after a crash (ENG-9,
/// CLI-15).
async fn daemon(config: &Config, data: &DataDir) -> Result<(), Error> {
    let registry = registry();
    let pacing = pacing();
    let stop = strait_engine::Stop::default();
    // Listened to from the start, so that a signal while the daemon opens stops it too.
    let mut signals = Signals::listen();
    let mut daemon = tokio::select! {
        opened = strait_engine::Daemon::open(config, data, &registry, &pacing, &stop) => opened?,
        signal = signals.next() => {
            tracing::info!(signal, "daemon stopped");
            return Ok(());
        }
    };
    tracing::info!(cycle = %format!("{:#}", config.cycle()), "daemon started");
    let run = daemon.run();
    tokio::pin!(run);
    tokio::select! {
        result = &mut run => result?,
        signal = signals.next() => {
            tracing::info!(signal, "daemon stopping after the write under way");
            stop.stop();
            tokio::select! {
                result = &mut run => result?,
                signal = signals.next() => tracing::info!(signal, "daemon stopping at once"),
            }
        }
    }
    tracing::info!("daemon stopped");
    Ok(())
}

/// The signals that stop the daemon: SIGINT and SIGTERM.
struct Signals {
    #[cfg(unix)]
    interrupt: Option<tokio::signal::unix::Signal>,
    #[cfg(unix)]
    terminate: Option<tokio::signal::unix::Signal>,
}

impl Signals {
    /// Starts listening.
    fn listen() -> Signals {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let listen = |kind, name: &str| {
                signal(kind)
                    .map_err(|error| tracing::warn!("{name} can't be handled: {error}"))
                    .ok()
            };
            Signals {
                interrupt: listen(SignalKind::interrupt(), "SIGINT"),
                terminate: listen(SignalKind::terminate(), "SIGTERM"),
            }
        }
        #[cfg(not(unix))]
        Signals {}
    }

    /// Waits for the next signal, and names it.
    async fn next(&mut self) -> &'static str {
        #[cfg(unix)]
        {
            async fn received(signal: &mut Option<tokio::signal::unix::Signal>) {
                match signal {
                    Some(signal) => {
                        signal.recv().await;
                    }
                    None => std::future::pending().await,
                }
            }
            tokio::select! {
                () = received(&mut self.interrupt) => "SIGINT",
                () = received(&mut self.terminate) => "SIGTERM",
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
            "interrupt"
        }
    }
}

/// `strait refs purge`: prints exactly what it will delete, then deletes it with `--yes`
/// or an interactive confirmation; without a terminal and without `--yes`, it exits 1
/// having deleted nothing (CLI-21, GIT-19).
async fn refs_purge(
    config: &Config,
    data: &DataDir,
    address: &str,
    selector: &Selector,
    yes: bool,
) -> Result<(), Error> {
    let registry = registry();
    let pacing = pacing();
    let plan = purge::plan(config, data, &registry, &pacing, address, selector).await?;
    let repository = &plan.repository;
    if plan.targets.is_empty() {
        println!(
            "Nothing to delete: no ref of Strait's for {} (id:{}) matches.",
            repository.name, repository.origin.key
        );
        return Ok(());
    }
    println!(
        "This deletes {} ref(s) of {} (id:{}):",
        plan.targets.len(),
        repository.name,
        repository.origin.key
    );
    for target in &plan.targets {
        let place = match &target.place {
            Place::Replica { sync, destination } => format!("replica {sync}.{destination}"),
            Place::Cache => "cache".to_string(),
        };
        println!("  {place}: {} {}", target.name, target.value);
    }
    println!("The replicas keep the objects until their own garbage collection.");
    if !yes && !confirm("Delete them?")? {
        return Err(Error::NotConfirmed);
    }
    let purged = purge::purge(config, data, &registry, &pacing, &plan).await?;
    println!("Deleted {} ref(s).", purged.deleted);
    if !purged.kept.is_empty() {
        for target in &purged.kept {
            eprintln!(
                "strait: not deleted, refused or moved since: {}",
                target.name
            );
        }
        return Err(Error::Failures(purged.kept.len()));
    }
    Ok(())
}

/// `strait replica delete`: prints the replica it will delete, then deletes it with `--yes`
/// or an interactive confirmation; without a terminal and without `--yes`, it exits 1
/// having deleted nothing (CLI-21, CLI-22).
async fn replica_delete(
    config: &Config,
    data: &DataDir,
    address: &str,
    destination: &str,
    yes: bool,
) -> Result<(), Error> {
    let registry = registry();
    let pacing = pacing();
    let plan = replica::plan_delete(config, data, &registry, &pacing, address, destination).await?;
    println!(
        "This deletes the replica of {} (id:{}) on {}.{}, which is {}:",
        plan.repository.name, plan.repository.origin.key, plan.sync, plan.destination, plan.state
    );
    println!("  {} ({})", plan.replica, plan.url);
    println!(
        "with its branches, tags and the {} issue(s) Strait copied there, their comments too, \
         and what Strait knew about it. It can't be undone.",
        plan.issues
    );
    if let Some(visibility) = plan.source_visibility {
        println!("Its source was last {visibility}.");
    }
    if !yes && !confirm("Delete it?")? {
        return Err(Error::NotConfirmed);
    }
    replica::delete(config, data, &registry, &pacing, &plan).await?;
    println!(
        "Deleted {} on {}.{}.",
        plan.replica, plan.sync, plan.destination
    );
    Ok(())
}

/// Asks `question` on the terminal; without one, nothing is confirmed.
fn confirm(question: &str) -> Result<bool, Error> {
    use std::io::{BufRead, IsTerminal, Write};
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        eprintln!("strait: no terminal to confirm on: pass --yes to delete");
        return Ok(false);
    }
    print!("{question} [y/N] ");
    std::io::stdout().flush().map_err(|source| Error::Io {
        context: "asking for a confirmation".into(),
        source,
    })?;
    let mut answer = String::new();
    stdin
        .lock()
        .read_line(&mut answer)
        .map_err(|source| Error::Io {
            context: "reading the confirmation".into(),
            source,
        })?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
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
    fn credential_accept_takes_a_key() {
        let cli = Cli::try_parse_from(["strait", "credential", "accept", "gh"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Credential {
                command: CredentialCommand::Accept { ref key }
            } if key == "gh"
        ));
        assert!(Cli::try_parse_from(["strait", "credential", "accept"]).is_err());
    }

    #[test]
    fn refs_purge_takes_exactly_one_of_ref_and_commit() {
        let cli =
            Cli::try_parse_from(["strait", "refs", "purge", "acme/api", "--ref", "main"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Refs {
                command: RefsCommand::Purge { ref name, yes: false, .. }
            } if name.as_deref() == Some("main")
        ));
        let cli = Cli::try_parse_from([
            "strait", "refs", "purge", "id:7", "--commit", "abcdef0", "--yes",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Refs {
                command: RefsCommand::Purge { yes: true, .. }
            }
        ));
        for refused in [
            &["strait", "refs", "purge", "acme/api"][..],
            &[
                "strait", "refs", "purge", "acme/api", "--ref", "a", "--commit", "abcdef0",
            ],
            &["strait", "refs", "purge", "--ref", "main"],
        ] {
            let error = Cli::try_parse_from(refused).unwrap_err();
            assert!(error.use_stderr(), "{refused:?}");
        }
    }

    #[test]
    fn replica_keep_and_delete_name_a_repository_and_a_destination() {
        let cli = Cli::try_parse_from([
            "strait",
            "replica",
            "keep",
            "acme/api",
            "--destination",
            "forgejo",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Replica {
                command: ReplicaCommand::Keep { ref repository, ref destination }
            } if repository == "acme/api" && destination == "forgejo"
        ));
        let cli = Cli::try_parse_from([
            "strait",
            "replica",
            "delete",
            "id:7",
            "--destination",
            "acme.forgejo",
            "--yes",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Replica {
                command: ReplicaCommand::Delete { yes: true, .. }
            }
        ));
        for refused in [
            &["strait", "replica", "keep", "acme/api"][..],
            &["strait", "replica", "delete", "--destination", "forgejo"],
            &[
                "strait",
                "replica",
                "keep",
                "acme/api",
                "--destination",
                "forgejo",
                "--yes",
            ],
        ] {
            let error = Cli::try_parse_from(refused).unwrap_err();
            assert!(error.use_stderr(), "{refused:?}");
        }
    }

    #[test]
    fn retry_takes_an_optional_repository_and_destination() {
        let cli = Cli::try_parse_from(["strait", "retry"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Retry {
                repository: None,
                destination: None,
                object: None
            }
        ));
        let cli = Cli::try_parse_from(["strait", "retry", "acme/api", "--destination", "forgejo"])
            .unwrap();
        assert!(matches!(
            cli.command,
            Command::Retry { repository: Some(ref repository), destination: Some(ref destination), object: None }
                if repository == "acme/api" && destination == "forgejo"
        ));
        let error = Cli::try_parse_from(["strait", "retry", "a", "b"]).unwrap_err();
        assert!(error.use_stderr());
    }

    #[test]
    fn an_unknown_flag_is_a_usage_error() {
        let error = Cli::try_parse_from(["strait", "run", "--bogus"]).unwrap_err();
        assert!(error.use_stderr());
    }
}
