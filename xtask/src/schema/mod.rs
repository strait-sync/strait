// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `cargo xtask schema`: checks the schema files against the profile, bundles them, runs
//! typify and writes the generated Rust and the bundle into `strait-schema`, where they
//! are checked in. `--check` writes nothing and fails if regenerating would change them
//! (PROTO-1 to PROTO-4).

mod bundle;
mod generate;
mod profile;
mod surfaces;

use std::path::{Path, PathBuf};

use serde_json::Value;

/// One schema file: its name, which references use, and its parsed document.
#[derive(Debug, Clone)]
pub struct Source {
    pub name: String,
    pub document: Value,
}

impl Source {
    /// The definitions the file holds, if it holds a `$defs` object.
    pub fn defs(&self) -> Option<&serde_json::Map<String, Value>> {
        self.document.get("$defs").and_then(Value::as_object)
    }
}

/// The `strait-schema` crate, which holds the schema source and what is generated from it.
fn crate_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask sits in the workspace")
        .join("crates/strait-schema")
}

fn schema_dir() -> PathBuf {
    crate_dir().join("schema")
}

/// The generated files, relative to the crate.
const GENERATED_RUST: &str = "src/generated.rs";
const GENERATED_BUNDLE: &str = "src/bundle.json";

/// Every `.json` file of the schema directory, sorted by name.
fn sources(dir: &Path) -> Result<Vec<Source>, String> {
    let entries =
        std::fs::read_dir(dir).map_err(|error| format!("reading {}: {error}", dir.display()))?;
    let mut sources = Vec::new();
    for entry in entries {
        let path = entry
            .map_err(|error| format!("reading {}: {error}", dir.display()))?
            .path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| format!("{}: a file name is UTF-8", path.display()))?
            .to_string();
        let text = std::fs::read_to_string(&path)
            .map_err(|error| format!("reading {}: {error}", path.display()))?;
        let document =
            serde_json::from_str(&text).map_err(|error| format!("{name}: not JSON: {error}"))?;
        sources.push(Source { name, document });
    }
    sources.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(sources)
}

/// What one run produces: each generated file's path in the crate and its content.
fn outputs() -> Result<Vec<(&'static str, String)>, String> {
    let dir = schema_dir();
    let sources = sources(&dir)?;
    let problems = profile::check(&sources);
    if !problems.is_empty() {
        return Err(format!(
            "the schema is outside ADR 0012's profile (PROTO-2):\n  {}",
            problems.join("\n  ")
        ));
    }
    let surfaces = surfaces::read(&dir.join(surfaces::FILE), &sources)?;
    let bundle = bundle::bundle(&sources);
    let rust = generate::rust(&bundle, &sources, &surfaces)?;
    Ok(vec![
        (GENERATED_RUST, rust),
        (GENERATED_BUNDLE, bundle::to_text(&bundle)),
    ])
}

/// Regenerates, or with `check` only compares.
pub fn run(check: bool) -> Result<(), String> {
    let crate_dir = crate_dir();
    let mut stale = Vec::new();
    for (relative, content) in outputs()? {
        let path = crate_dir.join(relative);
        let current = std::fs::read_to_string(&path).unwrap_or_default();
        if current == content {
            continue;
        }
        if check {
            stale.push(path.display().to_string());
        } else {
            std::fs::write(&path, content)
                .map_err(|error| format!("writing {}: {error}", path.display()))?;
            eprintln!("wrote {}", path.display());
        }
    }
    if stale.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "regenerating the schema's Rust changes {}; run `cargo xtask schema` and commit \
             the result",
            stale.join(", ")
        ))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_checked_in_rust_is_what_the_pinned_typify_generates() {
        super::run(true).unwrap();
    }
}
