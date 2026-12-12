// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Bundling: typify reads one document and resolves a reference by its last path segment,
//! so every file's `$defs` go into one document and each `<file>.json#/$defs/<Name>`
//! becomes `#/$defs/<Name>`. Names are unique across files (PROTO-2), so nothing collides.

use serde_json::{Map, Value};

use super::Source;
use super::profile::{DRAFT, parse_reference};

/// The files as one document. Keys are sorted at every level, so the bundle is the same
/// whatever order serde_json keeps.
pub fn bundle(sources: &[Source]) -> Value {
    let mut defs = Map::new();
    for source in sources {
        if let Some(own) = source.document.get("$defs").and_then(Value::as_object) {
            for (name, schema) in own {
                defs.insert(name.clone(), local(schema));
            }
        }
    }
    let mut document = Map::new();
    document.insert("$schema".into(), Value::from(DRAFT));
    document.insert("$defs".into(), Value::Object(defs));
    sorted(Value::Object(document))
}

/// The bundle as checked in: pretty-printed, ending with a newline.
pub fn to_text(bundle: &Value) -> String {
    let mut text = serde_json::to_string_pretty(bundle).expect("a JSON value serializes");
    text.push('\n');
    text
}

/// `schema` with every reference made local to the bundle.
fn local(schema: &Value) -> Value {
    match schema {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, value)| {
                    let value = match (key.as_str(), value.as_str().and_then(parse_reference)) {
                        ("$ref", Some((_, name))) => Value::from(format!("#/$defs/{name}")),
                        _ => local(value),
                    };
                    (key.clone(), value)
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(local).collect()),
        other => other.clone(),
    }
}

fn sorted(value: Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut entries: Vec<_> = object.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(
                entries
                    .into_iter()
                    .map(|(key, value)| (key, sorted(value)))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.into_iter().map(sorted).collect()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn every_file_s_definitions_go_into_one_document_with_local_references() {
        let sources = [
            Source {
                name: "model.json".into(),
                document: json!({ "$schema": DRAFT, "$defs": { "A": { "type": "string" } } }),
            },
            Source {
                name: "protocol.json".into(),
                document: json!({ "$schema": DRAFT, "$defs": {
                    "B": { "type": "object", "properties": { "a": { "$ref": "model.json#/$defs/A" } } },
                    "C": { "type": "array", "items": { "$ref": "protocol.json#/$defs/B" } }
                } }),
            },
        ];
        assert_eq!(
            bundle(&sources),
            json!({ "$schema": DRAFT, "$defs": {
                "A": { "type": "string" },
                "B": { "type": "object", "properties": { "a": { "$ref": "#/$defs/A" } } },
                "C": { "type": "array", "items": { "$ref": "#/$defs/B" } }
            } })
        );
    }
}
