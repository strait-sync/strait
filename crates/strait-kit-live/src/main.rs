// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Strait's own live runs of the conformance kit (KIT-14): the core connectors, in process or
//! over the wire, on the instances a file names. CI runs it every night, and nobody else has
//! to: a plugin's author runs the kit from a program of their own (KIT-15).
//!
//! What it prints lands in public logs. A report holds nothing a forge answered or the run
//! wrote (KIT-5), and an error names keys of the file, never a value of a credential.

mod check;
mod instances;
#[cfg(test)]
mod local;
mod stage;
mod start;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use futures_util::future::join_all;
use jiff::Timestamp;
use serde::Deserialize;
use strait_kit::table::tables;
use strait_kit::{Recorded, Report};

use instances::Instances;

/// What the log shows by default: what the engine warns of, and each wait a forge asked for, but
/// not those of a budget, which are one a request.
const LOGGED: &str = "info,strait_engine::pacing=debug,strait_engine::pacing::budget=info";

/// A run that couldn't be made: neither a pass nor a failure of a case.
const USAGE_ERROR: u8 = 2;

#[derive(Parser)]
#[command(about = "Strait's own live runs of the conformance kit", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run every case on the instances of a file.
    Run {
        /// The file: Strait's own `instances` and `credentials`, and the kit's `subjects`.
        #[arg(long, value_name = "FILE")]
        instances: PathBuf,
        /// Run on these subjects alone.
        #[arg(long = "subject", value_name = "NAME")]
        subjects: Vec<String>,
        /// Drive the connectors over the wire, each served by this `strait` binary; without it,
        /// in process.
        #[arg(long, value_name = "BINARY")]
        served_by: Option<PathBuf>,
        /// With `--served-by`: over the wire on one night, in process on the next.
        #[arg(long, requires = "served_by")]
        alternate_nights: bool,
        /// What this run's repositories are named after, in lowercase letters and digits: no
        /// other run there may have had it. The time by default.
        #[arg(long, value_name = "NAME")]
        run: Option<String>,
        /// Also write each report here, as <subject>.json.
        #[arg(long, value_name = "DIRECTORY")]
        reports: Option<PathBuf>,
    },
    /// Only check that each credential of a file is what the file says it was set up as, as a run
    /// does before its cases. Changes nothing.
    Check {
        /// The file, as for a run.
        #[arg(long, value_name = "FILE")]
        instances: PathBuf,
        /// Check these subjects alone.
        #[arg(long = "subject", value_name = "NAME")]
        subjects: Vec<String>,
    },
    /// Print the proven-versions table that the reports of runs make, as each connector's code
    /// holds it.
    Table {
        /// The reports `run --reports` wrote.
        #[arg(required = true, value_name = "REPORT")]
        reports: Vec<PathBuf>,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{what}: {source}")]
    Io {
        what: String,
        source: std::io::Error,
    },
    #[error("{0}")]
    File(String),
    #[error(transparent)]
    Engine(#[from] strait_engine::Error),
    #[error("the {kind} connector's process: {source}")]
    Session {
        kind: &'static str,
        source: strait_sdk::wire::ConnectError,
    },
}

impl Error {
    pub fn io(what: String) -> impl FnOnce(std::io::Error) -> Error {
        move |source| Error::Io { what, source }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(LOGGED)),
        )
        .with_target(false)
        .with_ansi(false)
        .init();
    let ended = match cli.command {
        Command::Run {
            instances,
            subjects,
            served_by,
            alternate_nights,
            run,
            reports,
        } => {
            let in_process = alternate_nights && !over_the_wire_on(Timestamp::now());
            let served_by = served_by.filter(|_| !in_process);
            let run = run.unwrap_or_else(|| Timestamp::now().as_second().to_string());
            let instances = Instances::load(&instances, &subjects);
            match instances {
                Ok(instances) => {
                    live(&instances, served_by.as_deref(), &run, reports.as_deref()).await
                }
                Err(error) => Err(error),
            }
        }
        Command::Check {
            instances,
            subjects,
        } => match Instances::load(&instances, &subjects) {
            Ok(instances) => as_set_up(&instances).await,
            Err(error) => Err(error),
        },
        Command::Table { reports } => table(&reports).map(|()| true),
    };
    match ended {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(USAGE_ERROR)
        }
    }
}

/// Whether the night of `at` is one of those the connectors are driven over the wire: every
/// other one, counted from 1970, so that no month's or week's end repeats one.
fn over_the_wire_on(at: Timestamp) -> bool {
    at.as_second().div_euclid(24 * 60 * 60) % 2 == 1
}

/// Whether every credential is what the file says (KIT-A4).
async fn as_set_up(instances: &Instances) -> Result<bool, Error> {
    let connectors = start::Connectors::new(None).await?;
    let subjects = connectors.subjects(instances)?;
    let checks = subjects.iter();
    let checks = checks.map(|(name, subject)| check::check(name, instances, subject));
    Ok(join_all(checks).await.into_iter().all(|passed| passed))
}

/// Runs the kit on every subject at once, each on namespaces of its own, and gives each report as
/// soon as its cases end: a subject that hangs costs the results of no other. Whether all passed,
/// their credentials' checks included.
async fn live(
    instances: &Instances,
    served_by: Option<&std::path::Path>,
    run: &str,
    reports: Option<&std::path::Path>,
) -> Result<bool, Error> {
    if !strait_kit::names_a_run(run) {
        let refused = "a run is named in lowercase letters and digits";
        return Err(Error::File(refused.into()));
    }
    if let Some(reports) = reports {
        let what = format!("creating {}", reports.display());
        std::fs::create_dir_all(reports).map_err(Error::io(what))?;
    }
    let driven = match served_by {
        Some(_) => "over the wire",
        None => "in process",
    };
    println!("the conformance kit, its connectors driven {driven}");
    let connectors = start::Connectors::new(served_by).await?;
    let subjects = connectors.subjects(instances)?;
    let ran = subjects.iter().map(|(name, subject)| async move {
        // A credential set up otherwise fails the run, and its cases may still say more.
        let as_set_up = check::check(name, instances, subject).await;
        let report = strait_kit::run(subject, run).await;
        println!("== {name} ==\n{report}");
        if let Some(reports) = reports {
            write(&reports.join(format!("{name}.json")), &report)?;
        }
        Ok::<_, Error>(as_set_up && report.passed())
    });
    let mut passed = true;
    for ended in join_all(ran).await {
        passed &= ended?;
    }
    Ok(passed)
}

fn write(at: &std::path::Path, report: &Report) -> Result<(), Error> {
    let text = serde_json::to_string_pretty(report).expect("a report serializes");
    std::fs::write(at, text).map_err(Error::io(format!("writing {}", at.display())))
}

/// What the table takes of a report: a run on an instance with no release line has nothing
/// for it.
#[derive(Deserialize)]
struct Written {
    recorded: Option<Recorded>,
}

fn table(reports: &[PathBuf]) -> Result<(), Error> {
    let mut recorded = Vec::new();
    for at in reports {
        let text = std::fs::read_to_string(at);
        let text = text.map_err(Error::io(format!("reading {}", at.display())))?;
        let written: Written = serde_json::from_str(&text)
            .map_err(|_| Error::File(format!("{} isn't a run's report", at.display())))?;
        recorded.extend(written.recorded);
    }
    for table in tables(&recorded) {
        println!("// {}\n{table}", table.connector);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use jiff::ToSpan;

    use super::*;

    #[test]
    fn nights_alternate_whatever_the_month_and_the_week() {
        let mut night: Timestamp = "2026-12-24T01:41:00Z".parse().unwrap();
        for _ in 0..70 {
            let next = night + 24.hours();
            assert_ne!(over_the_wire_on(night), over_the_wire_on(next), "{night}");
            // A run that starts late is of the same night.
            assert_eq!(over_the_wire_on(night), over_the_wire_on(night + 9.hours()));
            night = next;
        }
    }

    /// A forge that answers nothing, or stops at its first write, costs the results of no other.
    #[tokio::test]
    async fn a_report_is_written_as_soon_as_its_cases_end() {
        let gone = local::forge(|_| Some("404 Not Found")).await;
        let silent = local::forge(|_| None).await;
        let stops = local::forge(|asked| (!asked.starts_with("POST")).then_some("404 Not Found"));
        let stops = stops.await;
        let forges = [
            ("a-silent", "forgejo", &*silent),
            ("gone", "forgejo", &*gone),
            ("stops", "forgejo", &*stops),
        ];
        let (dir, file) = local::instances(&forges);
        let instances = Instances::load(&file, &[]).unwrap();
        let reports = dir.path().join("reports");
        let written = async {
            while !reports.join("gone.json").exists() {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        };
        tokio::select! {
            _ = live(&instances, None, "1", Some(&reports)) => panic!("a forge answered nothing"),
            written = tokio::time::timeout(std::time::Duration::from_secs(30), written) => {
                written.expect("the report of the forge that answered");
            }
        }
        for other in ["a-silent.json", "stops.json"] {
            assert!(!reports.join(other).exists(), "{other}");
        }
    }

    #[test]
    fn the_command_line_is_well_made() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }
}
