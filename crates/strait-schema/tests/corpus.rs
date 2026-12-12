// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The fixture corpus (PROTO-8): every fixture in `tests/corpus/` runs through the
//! validator and through the generated types, and each verdict is compared with the one
//! the fixture records. Where the two disagree, the fixture says so and why; a
//! disagreement no fixture records fails the build. Whatever valid value the types read,
//! they write back something the schema accepts.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use jsonschema::{Draft, Validator};
use serde::Deserialize;
use serde_json::{Value, json};

/// One fixture file.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    /// The schema definition the value is read as.
    #[serde(rename = "type")]
    type_name: String,
    /// What the fixture shows.
    about: String,
    value: Value,
    /// What the validator does with the value.
    validator: Verdict,
    /// What the generated types do with it.
    serde: Verdict,
    /// Why the two verdicts differ: required exactly when they do.
    #[serde(default)]
    disagreement: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    Accept,
    Reject,
}

impl Verdict {
    fn of(accepted: bool) -> Self {
        if accepted {
            Verdict::Accept
        } else {
            Verdict::Reject
        }
    }
}

/// What actually happened to one fixture's value.
#[derive(Debug)]
struct Actual {
    validator: Verdict,
    serde: Verdict,
    /// The value the types wrote back, when they read it.
    written: Option<Value>,
}

fn corpus_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus")
}

fn fixtures() -> Vec<(String, Fixture)> {
    let mut fixtures: Vec<_> = std::fs::read_dir(corpus_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .map(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let text = std::fs::read_to_string(&path).unwrap();
            let fixture = serde_json::from_str(&text)
                .unwrap_or_else(|error| panic!("{name} isn't a fixture: {error}"));
            (name, fixture)
        })
        .collect();
    fixtures.sort_by(|a, b| a.0.cmp(&b.0));
    fixtures
}

fn bundle() -> Value {
    serde_json::from_str(strait_schema::BUNDLE).unwrap()
}

/// A validator for one definition of the bundle, formats asserted (PROTO-1).
fn validator(bundle: &Value, type_name: &str) -> Validator {
    let schema = json!({
        "$schema": bundle["$schema"],
        "$defs": bundle["$defs"],
        "$ref": format!("#/$defs/{type_name}"),
    });
    jsonschema::options()
        .with_draft(Draft::Draft202012)
        .should_validate_formats(true)
        .build(&schema)
        .unwrap()
}

fn run(validator: &Validator, fixture: &Fixture) -> Result<Actual, String> {
    let read = strait_schema::round_trip(&fixture.type_name, fixture.value.clone())
        .ok_or_else(|| format!("the schema defines no {}", fixture.type_name))?;
    Ok(Actual {
        validator: Verdict::of(validator.is_valid(&fixture.value)),
        serde: Verdict::of(read.is_ok()),
        written: read.ok(),
    })
}

/// Every way `actual` departs from what `fixture` records.
fn departures(fixture: &Fixture, actual: &Actual, validator: &Validator) -> Vec<String> {
    let mut departures = Vec::new();
    if fixture.about.trim().is_empty() {
        departures.push("says nothing about what it shows".to_string());
    }
    match (fixture.validator == fixture.serde, &fixture.disagreement) {
        (false, None) => departures.push(
            "records two verdicts that differ and no disagreement explaining why".to_string(),
        ),
        (true, Some(_)) => {
            departures.push("records a disagreement but two verdicts that agree".to_string())
        }
        _ => {}
    }
    if actual.validator != fixture.validator {
        departures.push(format!(
            "the validator {:?}s it, the fixture records {:?}",
            actual.validator, fixture.validator
        ));
    }
    if actual.serde != fixture.serde {
        departures.push(format!(
            "serde {:?}s it, the fixture records {:?}",
            actual.serde, fixture.serde
        ));
    }
    if actual.validator != actual.serde && fixture.disagreement.is_none() {
        departures.push(format!(
            "a new disagreement between the schema and the types: the validator {:?}s it, \
             serde {:?}s it",
            actual.validator, actual.serde
        ));
    }
    if let Some(written) = &actual.written
        && actual.validator == Verdict::Accept
        && !validator.is_valid(written)
    {
        departures.push(format!(
            "the types write back {written}, which the schema rejects"
        ));
    }
    departures
}

#[test]
fn the_corpus_matches_what_it_records() {
    let bundle = bundle();
    let mut validators = BTreeMap::new();
    let mut failures = Vec::new();
    for (name, fixture) in fixtures() {
        let validator = validators
            .entry(fixture.type_name.clone())
            .or_insert_with(|| validator(&bundle, &fixture.type_name));
        match run(validator, &fixture) {
            Ok(actual) => {
                for departure in departures(&fixture, &actual, validator) {
                    failures.push(format!("{name}: {departure}"));
                }
            }
            Err(error) => failures.push(format!("{name}: {error}")),
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[test]
fn every_definition_has_a_fixture_both_accept() {
    let bundle = bundle();
    let defined: BTreeSet<String> = bundle["$defs"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    let covered: BTreeSet<String> = fixtures()
        .into_iter()
        .filter(|(_, fixture)| {
            fixture.validator == Verdict::Accept && fixture.serde == Verdict::Accept
        })
        .map(|(_, fixture)| fixture.type_name)
        .collect();
    let missing: Vec<_> = defined.difference(&covered).collect();
    assert!(missing.is_empty(), "no accepted fixture for {missing:?}");
}

#[test]
fn a_disagreement_no_fixture_records_fails() {
    let bundle = bundle();
    let validator = validator(&bundle, "Repository");
    // A value the schema rejects and serde reads, recorded as if both agreed.
    let fixture = Fixture {
        type_name: "Repository".into(),
        about: "an unrecorded disagreement".into(),
        value: json!({
            "origin": { "instance": "github", "kind": "repository", "key": "1" },
            "owner": "acme", "name": "widgets", "visibility": "public",
            "archived": false, "template": false,
            "features": { "issues": true, "wiki": false, "projects": false, "discussions": false },
            "object_format": "sha1", "created_at": "2024-01-02T03:04:05Z",
            "description": null
        }),
        validator: Verdict::Accept,
        serde: Verdict::Accept,
        disagreement: None,
    };
    let actual = run(&validator, &fixture).unwrap();
    let departures = departures(&fixture, &actual, &validator);
    assert!(
        departures.iter().any(|d| d.contains("a new disagreement")),
        "{departures:?}"
    );
}
