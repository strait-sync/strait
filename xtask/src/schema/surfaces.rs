// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The three versioned surfaces (PROTO-4): the connector protocol, the canonical model and
//! the control messages share the schema's source tree, not a version. `surfaces.toml`
//! gives each its semver version and its files.

use std::path::Path;

use serde::Deserialize;

use super::Source;

pub const FILE: &str = "surfaces.toml";

/// The surfaces, in the order the generated code lists them.
pub const NAMES: [&str; 3] = ["model", "protocol", "control"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Surface {
    /// The surface's name, which is its module in `strait-schema`.
    pub name: &'static str,
    pub version: (u64, u64, u64),
    pub files: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    model: Entry,
    protocol: Entry,
    control: Entry,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    version: String,
    files: Vec<String>,
}

pub fn read(path: &Path, sources: &[Source]) -> Result<Vec<Surface>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("reading {}: {error}", path.display()))?;
    parse(&text, sources)
}

fn parse(text: &str, sources: &[Source]) -> Result<Vec<Surface>, String> {
    let table: Table = toml::from_str(text).map_err(|error| format!("{FILE}: {error}"))?;
    let entries = [table.model, table.protocol, table.control];
    let mut surfaces = Vec::new();
    let mut problems = Vec::new();
    for (name, entry) in NAMES.into_iter().zip(entries) {
        let version = parse_version(&entry.version);
        if version.is_none() {
            problems.push(format!(
                "{name}: the version {:?} isn't MAJOR.MINOR.PATCH",
                entry.version
            ));
        }
        for file in &entry.files {
            if !sources.iter().any(|source| &source.name == file) {
                problems.push(format!("{name}: lists {file}, which isn't a schema file"));
            }
        }
        surfaces.push(Surface {
            name,
            version: version.unwrap_or_default(),
            files: entry.files,
        });
    }
    for source in sources {
        let owners = surfaces
            .iter()
            .filter(|surface| surface.files.contains(&source.name))
            .count();
        if owners != 1 {
            problems.push(format!(
                "{} belongs to {owners} surfaces; every schema file belongs to exactly one",
                source.name
            ));
        }
    }
    if problems.is_empty() {
        Ok(surfaces)
    } else {
        Err(format!("{FILE}:\n  {}", problems.join("\n  ")))
    }
}

fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.split('.').map(|part| {
        let canonical = !part.is_empty() && (part == "0" || !part.starts_with('0'));
        canonical.then(|| part.parse::<u64>().ok()).flatten()
    });
    let version = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(version)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn sources(names: &[&str]) -> Vec<Source> {
        names
            .iter()
            .map(|name| Source {
                name: name.to_string(),
                document: json!({}),
            })
            .collect()
    }

    const TABLE: &str = r#"
        [model]
        version = "1.2.3"
        files = ["model.json"]
        [protocol]
        version = "0.1.0"
        files = ["protocol.json"]
        [control]
        version = "0.1.0"
        files = []
    "#;

    #[test]
    fn each_surface_has_its_own_version() {
        let surfaces = parse(TABLE, &sources(&["model.json", "protocol.json"])).unwrap();
        let versions: Vec<_> = surfaces.iter().map(|s| (s.name, s.version)).collect();
        assert_eq!(
            versions,
            [
                ("model", (1, 2, 3)),
                ("protocol", (0, 1, 0)),
                ("control", (0, 1, 0))
            ]
        );
    }

    #[test]
    fn a_file_belongs_to_exactly_one_surface() {
        let error = parse(
            TABLE,
            &sources(&["model.json", "protocol.json", "stray.json"]),
        )
        .unwrap_err();
        assert!(
            error.contains("stray.json belongs to 0 surfaces"),
            "{error}"
        );
        let twice = TABLE.replace("files = []", r#"files = ["model.json"]"#);
        let error = parse(&twice, &sources(&["model.json", "protocol.json"])).unwrap_err();
        assert!(
            error.contains("model.json belongs to 2 surfaces"),
            "{error}"
        );
    }

    #[test]
    fn a_listed_file_exists() {
        let error = parse(TABLE, &sources(&["model.json"])).unwrap_err();
        assert!(error.contains("lists protocol.json"), "{error}");
    }

    #[test]
    fn a_version_is_semver() {
        for bad in ["1.2", "1.2.3.4", "01.2.3", "1.2.x", "", "1.2.3-rc.1"] {
            assert_eq!(parse_version(bad), None, "{bad:?}");
        }
        assert_eq!(parse_version("0.10.0"), Some((0, 10, 0)));
    }
}
