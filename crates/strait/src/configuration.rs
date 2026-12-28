// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `strait init` and `strait config check` (CLI-3).

use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use strait_engine::check::{self, Mounts};
use strait_engine::config::Config;
use strait_engine::paths::Environment;
use strait_engine::{ConfigError, Error};

/// What `strait init` writes: a sync of one organization, whose first line has an editor
/// check the file against the schema this release publishes.
const STARTER: &str = concat!(
    "#:schema https://raw.githubusercontent.com/strait-sync/strait/v",
    env!("CARGO_PKG_VERSION"),
    "/docs/guide/src/strait.schema.json\n",
    "# Every key: https://github.com/strait-sync/strait/blob/v",
    env!("CARGO_PKG_VERSION"),
    "/docs/guide/src/configuration.md\n",
    r#"# Once filled in, check this file with `strait config check`.

[instances.github]
kind = "github"
url = "https://github.com"

[instances.forgejo]
kind = "forgejo"
url = "https://forgejo.example"

# A token is never written here: name the file that holds it, or an environment variable
# with token_env.
[credentials.github]
instance = "github"
kind = "github-pat"
token_file = "secrets/github"

[credentials.forgejo]
instance = "forgejo"
kind = "token"
token_file = "secrets/forgejo"

# Choose the names in brackets before the first run: Strait records them, and refuses a file
# that renames one.
[syncs.main]
source = { credential = "github", org = "your-org" }

[syncs.main.destinations.forgejo]
credential = "forgejo"
org = "your-replicas"
# The loosest visibility a replica takes.
ceiling = "private"
"#
);

/// `strait init`: writes a starter file, and never over another.
pub fn init(file: &Path) -> Result<(), Error> {
    let writing = |source| Error::Io {
        context: format!("writing {}", file.display()),
        source,
    };
    if let Some(directory) = file.parent() {
        std::fs::create_dir_all(directory).map_err(writing)?;
    }
    let created = OpenOptions::new().write(true).create_new(true).open(file);
    let mut written = created.map_err(|error| match error.kind() {
        ErrorKind::AlreadyExists => Error::Config(ConfigError::Exists(file.to_path_buf())),
        _ => writing(error),
    })?;
    written.write_all(STARTER.as_bytes()).map_err(writing)?;
    println!(
        "Wrote {}: name your forges, organizations and tokens there, then run `strait config \
         check`.",
        file.display()
    );
    Ok(())
}

/// `strait config check`: says everything a run would refuse, and changes nothing. It exits
/// 1 when there is any.
pub async fn check(file: &Path, data_dir: &Path) -> Result<ExitCode, Error> {
    let config = Config::load(file)?;
    let (registry, pacing) = (crate::registry(), crate::pacing());
    let checked = check::check(&config, data_dir, &registry, &pacing, &Mounts::current()).await?;
    for warning in &checked.warnings {
        eprintln!("strait: warning: {warning}");
    }
    for refusal in &checked.refusals {
        eprintln!("strait: {refusal}");
    }
    if !checked.refusals.is_empty() {
        return Ok(ExitCode::FAILURE);
    }
    println!("{}: no problem found.", file.display());
    Ok(ExitCode::SUCCESS)
}

/// The configuration file a command is given, or the default one (CLI-2).
pub fn file(given: Option<PathBuf>) -> Result<PathBuf, Error> {
    let file = Environment::current().config_file(given);
    file.ok_or(Error::Config(ConfigError::NoFile))
}

/// The data directory a command is given, or the default one (CLI-2).
pub fn data_dir(given: Option<PathBuf>) -> Result<PathBuf, Error> {
    let data_dir = Environment::current().data_dir(given);
    data_dir.ok_or(Error::Config(ConfigError::NoDataDir))
}
