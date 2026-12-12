// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Strait's development tasks, run as `cargo xtask <task>`.

mod schema;

use std::process::ExitCode;

const USAGE: &str = "usage: cargo xtask schema [--check]

  schema          check the schema against the profile, regenerate strait-schema's Rust
  schema --check  only check: fail if regenerating would change a checked-in file";

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let result = match arguments.as_slice() {
        ["schema"] => schema::run(false),
        ["schema", "--check"] => schema::run(true),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
