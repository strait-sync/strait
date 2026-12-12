// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR 0012's profile: the subset of JSON Schema 2020-12 that typify reads as the
//! validators do (PROTO-1, PROTO-2). Every file is checked before anything is generated,
//! and a file outside the profile is refused with each problem named.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use super::Source;

/// The draft every file declares (PROTO-1).
pub const DRAFT: &str = "https://json-schema.org/draft/2020-12/schema";

/// A named definition mapped to a Rust type instead of generated (PROTO-2): the only
/// place its format may appear.
pub struct Time {
    pub name: &'static str,
    pub format: &'static str,
    pub rust: &'static str,
}

pub const TIME: [Time; 2] = [
    Time {
        name: "Timestamp",
        format: "date-time",
        rust: "::jiff::Timestamp",
    },
    Time {
        name: "CivilDate",
        format: "date",
        rust: "::jiff::civil::Date",
    },
];

/// The time definition named `name`, if it is one.
pub fn time(name: &str) -> Option<&'static Time> {
    TIME.iter().find(|time| time.name == name)
}

/// Keys a file may have at its top level.
const DOCUMENT_KEYWORDS: [&str; 4] = ["$schema", "title", "description", "$defs"];

/// Keywords that shape the generated types.
const SHAPING: [&str; 13] = [
    "type",
    "properties",
    "required",
    "enum",
    "const",
    "$ref",
    "oneOf",
    "anyOf",
    "additionalProperties",
    "propertyNames",
    "patternProperties",
    "items",
    "format",
];

/// Keywords that only validate, which generated Rust doesn't enforce and the validator
/// does, and the one annotation every schema may carry.
const VALIDATING: [&str; 14] = [
    "pattern",
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "uniqueItems",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "minProperties",
    "maxProperties",
    "description",
];

/// The profile's only annotation keyword, which marks a fail-closed field (ADR 0012).
const FAIL_CLOSED: &str = "x-strait-fail-closed";

/// Keywords allowed beside a `$ref`. Draft-07, which typify reads, ignores a `$ref`'s
/// siblings and 2020-12 applies them, so only an annotation may stand there.
const BESIDE_REF: [&str; 2] = ["$ref", "description"];

const TYPES: [&str; 7] = [
    "object", "array", "string", "integer", "number", "boolean", "null",
];

/// Every problem that keeps `sources` outside the profile, each naming its place. Empty
/// when the files are inside it.
pub fn check(sources: &[Source]) -> Vec<String> {
    let mut problems = Vec::new();
    let mut defined: BTreeMap<String, String> = BTreeMap::new();
    let mut references = Vec::new();
    for source in sources {
        let mut walk = Walk {
            file: &source.name,
            problems: &mut problems,
            references: &mut references,
            optional_property: false,
        };
        for name in walk.document(&source.document) {
            if let Some(first) = defined.insert(name.clone(), source.name.clone()) {
                problems.push(format!(
                    "{}#/$defs/{name}: the name is already defined in {first}; names are \
                     unique across files",
                    source.name
                ));
            }
        }
    }
    for (place, file, name) in references {
        let target = sources.iter().find(|source| source.name == file);
        let defines =
            target.is_some_and(|source| source.defs().is_some_and(|defs| defs.contains_key(&name)));
        if !defines {
            problems.push(format!("{place}: {file}#/$defs/{name} names no definition"));
        }
    }
    problems
}

struct Walk<'a> {
    file: &'a str,
    problems: &'a mut Vec<String>,
    /// Each `$ref` seen: where, and the file and name it targets.
    references: &'a mut Vec<(String, String, String)>,
    /// Whether the schema about to be checked is an optional property's, the only place a
    /// nullable list may stand.
    optional_property: bool,
}

impl Walk<'_> {
    fn problem(&mut self, place: &str, text: impl std::fmt::Display) {
        self.problems.push(format!("{}#{place}: {text}", self.file));
    }

    /// Checks one file and returns the names it defines.
    fn document(&mut self, document: &Value) -> Vec<String> {
        let Some(document) = document.as_object() else {
            self.problem("", "a schema file is a JSON object");
            return Vec::new();
        };
        if document.get("$schema").and_then(Value::as_str) != Some(DRAFT) {
            self.problem(
                "",
                format!("the file doesn't declare \"$schema\": \"{DRAFT}\""),
            );
        }
        for key in document.keys() {
            if !DOCUMENT_KEYWORDS.contains(&key.as_str()) {
                self.problem(
                    "",
                    format!("{key:?} at the top level; a file holds only $defs"),
                );
            }
        }
        for key in ["title", "description"] {
            if document.get(key).is_some_and(|value| !value.is_string()) {
                self.problem("", format!("{key} is a string"));
            }
        }
        let Some(defs) = document.get("$defs").and_then(Value::as_object) else {
            self.problem("", "the file has no $defs object");
            return Vec::new();
        };
        for (name, schema) in defs {
            let place = format!("/$defs/{name}");
            if !is_type_name(name) {
                self.problem(
                    &place,
                    "a definition's name is PascalCase ASCII, so typify keeps it",
                );
            }
            match time(name) {
                Some(time) => self.time(&place, schema, time.format),
                None => self.schema(&place, schema),
            }
        }
        defs.keys().cloned().collect()
    }

    /// `Timestamp` and `CivilDate` are a string of one format, nothing else (PROTO-2).
    fn time(&mut self, place: &str, schema: &Value, format: &str) {
        let shape_is_exact = schema.as_object().is_some_and(|object| {
            object.get("type") == Some(&Value::from("string"))
                && object.get("format") == Some(&Value::from(format))
                && object.iter().all(|(key, value)| match key.as_str() {
                    "type" | "format" => true,
                    "description" => value.is_string(),
                    _ => false,
                })
        });
        if !shape_is_exact {
            self.problem(
                place,
                format!(
                    "it maps to a jiff type, so it is exactly {{\"type\": \"string\", \
                     \"format\": \"{format}\"}}, with a description at most"
                ),
            );
        }
    }

    fn schema(&mut self, place: &str, schema: &Value) {
        let optional_property = std::mem::take(&mut self.optional_property);
        if nullable_list(schema).is_some() && !optional_property {
            self.problem(
                place,
                "a nullable list is only an optional property: a required list isn't null",
            );
        }
        if optional_property && schema.get("type") == Some(&Value::from("array")) {
            self.problem(
                place,
                "an optional list reads null as empty, so it is anyOf [array, null] (PROTO-9)",
            );
        }
        let Some(object) = schema.as_object() else {
            self.problem(place, "a schema is a JSON object here");
            return;
        };
        for (key, value) in object {
            let at = format!("{place}/{key}");
            if SHAPING.contains(&key.as_str()) || VALIDATING.contains(&key.as_str()) {
                continue;
            }
            if key == FAIL_CLOSED {
                if value != &Value::Bool(true) {
                    self.problem(&at, format!("{FAIL_CLOSED} is only ever `true`"));
                }
                continue;
            }
            self.problem(&at, outside(key));
        }
        if object.contains_key("$ref") {
            self.reference(place, object);
        }
        if object.contains_key("oneOf") {
            self.union(place, object);
        }
        if object.contains_key("anyOf") {
            self.nullable(place, object);
        }
        self.keywords(place, object);
    }

    fn keywords(&mut self, place: &str, object: &Map<String, Value>) {
        if let Some(kind) = object.get("type")
            && !kind.as_str().is_some_and(|kind| TYPES.contains(&kind))
        {
            self.problem(
                &format!("{place}/type"),
                "`type` is one type name; a nullable value is `anyOf` with null",
            );
        }
        if let Some(properties) = object.get("properties") {
            match properties.as_object() {
                Some(properties) => {
                    let required = object.get("required").and_then(Value::as_array);
                    for (name, schema) in properties {
                        self.optional_property = !required
                            .is_some_and(|required| required.contains(&Value::from(name.as_str())));
                        self.schema(&format!("{place}/properties/{name}"), schema);
                    }
                }
                None => self.problem(&format!("{place}/properties"), "is an object"),
            }
        }
        if let Some(required) = object.get("required") {
            let names = required.as_array().map(|names| {
                names
                    .iter()
                    .map(|name| name.as_str().map(str::to_string))
                    .collect::<Option<Vec<_>>>()
            });
            match names.flatten() {
                Some(names) => {
                    let properties = object.get("properties").and_then(Value::as_object);
                    for name in &names {
                        if !properties.is_some_and(|properties| properties.contains_key(name)) {
                            self.problem(
                                &format!("{place}/required"),
                                format!("{name:?} is required and has no property"),
                            );
                        }
                    }
                    if names.iter().collect::<BTreeSet<_>>().len() != names.len() {
                        self.problem(&format!("{place}/required"), "names a property twice");
                    }
                }
                None => self.problem(&format!("{place}/required"), "is an array of names"),
            }
        }
        if let Some(values) = object.get("enum")
            && !values.as_array().is_some_and(|values| !values.is_empty())
        {
            self.problem(&format!("{place}/enum"), "is a non-empty array");
        }
        match object.get("additionalProperties") {
            None | Some(Value::Bool(false)) => {}
            Some(schema @ Value::Object(_)) => {
                self.schema(&format!("{place}/additionalProperties"), schema);
            }
            Some(_) => self.problem(
                &format!("{place}/additionalProperties"),
                "is `false` or a schema",
            ),
        }
        if let Some(names) = object.get("propertyNames") {
            let pattern_only = names.as_object().is_some_and(|names| {
                names.get("pattern").is_some_and(Value::is_string)
                    && names.iter().all(|(key, value)| {
                        key == "pattern" || (key == "type" && value == "string")
                    })
            });
            if !pattern_only {
                self.problem(
                    &format!("{place}/propertyNames"),
                    "is a `pattern`, and nothing else",
                );
            }
        }
        if let Some(patterns) = object.get("patternProperties") {
            match patterns.as_object() {
                Some(patterns) => {
                    for (pattern, schema) in patterns {
                        self.schema(&format!("{place}/patternProperties/{pattern}"), schema);
                    }
                }
                None => self.problem(&format!("{place}/patternProperties"), "is an object"),
            }
        }
        if let Some(items) = object.get("items") {
            match items {
                Value::Object(_) => self.schema(&format!("{place}/items"), items),
                _ => self.problem(
                    &format!("{place}/items"),
                    "is one schema; a tuple is outside the profile",
                ),
            }
        }
        if let Some(format) = object.get("format") {
            match format.as_str() {
                Some(format) => {
                    if let Some(time) = TIME.iter().find(|time| time.format == format) {
                        self.problem(
                            &format!("{place}/format"),
                            format!("a {format} is a $ref to the {} definition", time.name),
                        );
                    }
                }
                None => self.problem(&format!("{place}/format"), "is a string"),
            }
        }
        for (key, value) in object {
            let well_typed = match key.as_str() {
                "pattern" | "description" => value.is_string(),
                "uniqueItems" => value.is_boolean(),
                "minLength" | "maxLength" | "minItems" | "maxItems" | "minProperties"
                | "maxProperties" => value.is_u64(),
                "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" | "multipleOf" => {
                    value.is_number()
                }
                _ => true,
            };
            if !well_typed {
                self.problem(&format!("{place}/{key}"), "has a value of the wrong type");
            }
        }
    }

    /// A `$ref` names `<file>.json#/$defs/<Name>` and stands alone but for a description.
    fn reference(&mut self, place: &str, object: &Map<String, Value>) {
        let at = format!("{place}/$ref");
        for key in object.keys() {
            if !BESIDE_REF.contains(&key.as_str()) {
                self.problem(
                    &format!("{place}/{key}"),
                    "beside a $ref, only a description: draft-07 ignores the rest",
                );
            }
        }
        let Some(target) = object.get("$ref").and_then(Value::as_str) else {
            self.problem(&at, "is a string");
            return;
        };
        match parse_reference(target) {
            Some((file, name)) => self.references.push((
                format!("{}#{at}", self.file),
                file.to_string(),
                name.to_string(),
            )),
            None => self.problem(
                &at,
                format!("{target:?} isn't of the form <file>.json#/$defs/<Name>"),
            ),
        }
    }

    /// A union is inline variants tagged by a `kind` const, or `{tag, data}` over named
    /// types (PROTO-2).
    fn union(&mut self, place: &str, object: &Map<String, Value>) {
        for key in object.keys() {
            if !["oneOf", "description"].contains(&key.as_str()) {
                self.problem(
                    &format!("{place}/{key}"),
                    "beside a oneOf, only a description",
                );
            }
        }
        let Some(variants) = object.get("oneOf").and_then(Value::as_array) else {
            self.problem(&format!("{place}/oneOf"), "is an array");
            return;
        };
        if variants.is_empty() {
            self.problem(&format!("{place}/oneOf"), "has no variant");
        }
        let mut styles = BTreeSet::new();
        let mut tags = BTreeSet::new();
        for (index, variant) in variants.iter().enumerate() {
            let at = format!("{place}/oneOf/{index}");
            match variant_tag(variant) {
                Ok((style, tag)) => {
                    styles.insert(style);
                    if !tags.insert(tag.clone()) {
                        self.problem(&at, format!("the tag {tag:?} is taken by another variant"));
                    }
                }
                Err(why) => self.problem(&at, why),
            }
            if variant.get("oneOf").is_some() {
                self.problem(&at, "a variant isn't itself a union");
            }
            self.schema(&at, variant);
        }
        if styles.len() > 1 {
            self.problem(
                &format!("{place}/oneOf"),
                "mixes `kind` variants and `{tag, data}` variants",
            );
        }
    }

    /// `anyOf` is only `[T, null]`.
    fn nullable(&mut self, place: &str, object: &Map<String, Value>) {
        for key in object.keys() {
            if !["anyOf", "description"].contains(&key.as_str()) {
                self.problem(
                    &format!("{place}/{key}"),
                    "beside an anyOf, only a description",
                );
            }
        }
        let null = serde_json::json!({ "type": "null" });
        let shape = object.get("anyOf").and_then(Value::as_array);
        let fits = shape.is_some_and(|branches| {
            branches.len() == 2 && branches.iter().filter(|branch| **branch == null).count() == 1
        });
        if !fits {
            self.problem(
                &format!("{place}/anyOf"),
                "anyOf is only a schema and {\"type\": \"null\"}",
            );
        }
        for (index, branch) in shape.into_iter().flatten().enumerate() {
            if *branch != null {
                self.schema(&format!("{place}/anyOf/{index}"), branch);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Style {
    Kind,
    TagData,
}

/// A variant's tagging style and tag, or why it is neither.
fn variant_tag(variant: &Value) -> Result<(Style, String), String> {
    let object = variant
        .as_object()
        .ok_or("a variant is an inline object schema")?;
    if object.contains_key("$ref") {
        return Err("a variant is inline: a oneOf of references generates an untagged enum".into());
    }
    if object.get("type") != Some(&Value::from("object")) {
        return Err("a variant is {\"type\": \"object\"}".into());
    }
    let properties = object
        .get("properties")
        .and_then(Value::as_object)
        .ok_or("a variant has properties")?;
    let required: Vec<&str> = object
        .get("required")
        .and_then(Value::as_array)
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let constant = |name: &str| {
        properties
            .get(name)
            .and_then(Value::as_object)
            .filter(|tag| tag.len() == 1 || (tag.len() == 2 && tag.contains_key("description")))
            .and_then(|tag| tag.get("const"))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    if properties.contains_key("kind") {
        let tag = constant("kind").ok_or("the `kind` of a variant is a string const")?;
        if !required.contains(&"kind") {
            return Err("a variant requires its `kind`".into());
        }
        return Ok((Style::Kind, tag));
    }
    if properties.contains_key("tag") {
        let tag = constant("tag").ok_or("the `tag` of a variant is a string const")?;
        let data_is_named = properties
            .get("data")
            .and_then(Value::as_object)
            .is_some_and(|data| data.contains_key("$ref"));
        if properties.len() != 2 || !data_is_named {
            return Err("a {tag, data} variant has those two properties, data a $ref".into());
        }
        if !(required.contains(&"tag") && required.contains(&"data")) {
            return Err("a {tag, data} variant requires both".into());
        }
        return Ok((Style::TagData, tag));
    }
    Err("a variant is tagged by a `kind` const, or is {tag, data}".into())
}

/// The list a nullable list (`anyOf` of an array and null) holds, or `None` for any
/// other schema. Absent, null and empty read the same for it (PROTO-9).
pub fn nullable_list(schema: &Value) -> Option<&Value> {
    let branches = schema.get("anyOf")?.as_array()?;
    let null = serde_json::json!({ "type": "null" });
    let mut lists = branches
        .iter()
        .filter(|branch| **branch != null && branch.get("type") == Some(&Value::from("array")));
    let list = lists.next()?;
    (branches.len() == 2 && lists.next().is_none()).then_some(list)
}

/// The file and name a `<file>.json#/$defs/<Name>` reference targets.
pub fn parse_reference(target: &str) -> Option<(&str, &str)> {
    let (file, name) = target.split_once("#/$defs/")?;
    let stem = file.strip_suffix(".json")?;
    let stem_fits = stem
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase())
        && stem
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    (stem_fits && is_type_name(name)).then_some((file, name))
}

fn is_type_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|first| first.is_ascii_uppercase())
        && name.chars().all(|c| c.is_ascii_alphanumeric())
}

/// Why a keyword is outside the profile.
fn outside(keyword: &str) -> String {
    let why = match keyword {
        "allOf" => ": typify merges it unreliably",
        "prefixItems"
        | "unevaluatedProperties"
        | "unevaluatedItems"
        | "dependentSchemas"
        | "dependentRequired" => ": draft-07, which typify reads, doesn't have it",
        "$anchor" | "$dynamicRef" | "$dynamicAnchor" | "$id" => {
            ": references are only <file>.json#/$defs/<Name>"
        }
        "$defs" => ": definitions are only at a file's top level",
        "default" | "examples" | "title" | "$comment" | "deprecated" | "readOnly" | "writeOnly" => {
            ": the only annotation besides a description is x-strait-fail-closed"
        }
        _ => "",
    };
    format!("{keyword:?} is outside the profile{why}")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn source(name: &str, defs: Value) -> Source {
        Source {
            name: name.into(),
            document: json!({ "$schema": DRAFT, "$defs": defs }),
        }
    }

    fn problems_of(defs: Value) -> Vec<String> {
        check(&[source("model.json", defs)])
    }

    fn refused(defs: Value, expected: &str) {
        let problems = problems_of(defs);
        assert!(
            problems.iter().any(|problem| problem.contains(expected)),
            "expected a problem containing {expected:?}, got {problems:#?}"
        );
    }

    fn object(properties: Value) -> Value {
        json!({ "type": "object", "additionalProperties": false, "properties": properties })
    }

    #[test]
    fn the_checked_in_schema_is_inside_the_profile() {
        let sources = super::super::sources(&super::super::schema_dir()).unwrap();
        assert_eq!(check(&sources), Vec::<String>::new());
    }

    #[test]
    fn a_file_inside_the_profile_passes() {
        let defs = json!({
            "Timestamp": { "type": "string", "format": "date-time" },
            "Colour": { "type": "string", "enum": ["red", "blue"] },
            "Paint": {
                "description": "A tin.",
                "type": "object",
                "additionalProperties": false,
                "required": ["colour"],
                "properties": {
                    "colour": { "$ref": "model.json#/$defs/Colour", "description": "Its colour." },
                    "made": { "$ref": "model.json#/$defs/Timestamp" },
                    "tags": { "anyOf": [{ "type": "array", "items": { "type": "string" }, "minItems": 1, "uniqueItems": true }, { "type": "null" }] },
                    "note": { "anyOf": [{ "type": "string" }, { "type": "null" }] },
                    "site": { "type": "string", "format": "uri", "x-strait-fail-closed": true },
                    "extra": { "type": "object", "additionalProperties": {} },
                    "labels": { "type": "object", "propertyNames": { "pattern": "^[a-z]+$" }, "additionalProperties": { "type": "integer", "minimum": 0 } }
                }
            },
            "Shape": { "oneOf": [
                { "type": "object", "additionalProperties": false, "required": ["kind"], "properties": { "kind": { "const": "dot" } } },
                { "type": "object", "additionalProperties": false, "required": ["kind", "side"], "properties": { "kind": { "const": "square" }, "side": { "type": "integer" } } }
            ] },
            "Thing": { "oneOf": [
                { "type": "object", "additionalProperties": false, "required": ["tag", "data"], "properties": { "tag": { "const": "paint" }, "data": { "$ref": "model.json#/$defs/Paint" } } },
                { "type": "object", "additionalProperties": false, "required": ["tag", "data"], "properties": { "tag": { "const": "shape" }, "data": { "$ref": "model.json#/$defs/Shape" } } }
            ] }
        });
        assert_eq!(problems_of(defs), Vec::<String>::new());
    }

    #[test]
    fn a_file_must_declare_draft_2020_12() {
        for declared in [
            json!("http://json-schema.org/draft-07/schema#"),
            json!(null),
        ] {
            let mut document = json!({ "$defs": {} });
            if !declared.is_null() {
                document["$schema"] = declared;
            }
            let problems = check(&[Source {
                name: "model.json".into(),
                document,
            }]);
            assert!(
                problems.iter().any(|p| p.contains("doesn't declare")),
                "{problems:?}"
            );
        }
    }

    #[test]
    fn a_keyword_outside_the_profile_is_refused() {
        for (keyword, value) in [
            ("allOf", json!([{ "type": "string" }])),
            ("not", json!({ "type": "string" })),
            ("if", json!({ "type": "string" })),
            ("prefixItems", json!([{ "type": "string" }])),
            ("unevaluatedProperties", json!(false)),
            ("dependentRequired", json!({})),
            ("$anchor", json!("here")),
            ("$dynamicRef", json!("#here")),
            ("$id", json!("https://example.com/x")),
            ("$defs", json!({})),
            ("default", json!("x")),
            ("x-rust-type", json!({})),
        ] {
            let mut schema = json!({ "type": "string" });
            schema[keyword] = value;
            refused(json!({ "Name": schema }), &format!("{keyword:?} is"));
        }
    }

    #[test]
    fn a_reference_names_a_definition_in_a_file() {
        refused(
            json!({ "A": { "$ref": "#/$defs/B" }, "B": { "type": "string" } }),
            "isn't of the form",
        );
        refused(
            json!({ "A": { "$ref": "model.json#/$defs/B/properties/x" }, "B": { "type": "string" } }),
            "isn't of the form",
        );
        refused(
            json!({ "A": { "$ref": "model.json#/$defs/Missing" } }),
            "names no definition",
        );
        refused(
            json!({ "A": { "$ref": "other.json#/$defs/B" } }),
            "names no definition",
        );
        refused(
            json!({ "A": { "$ref": "model.json#/$defs/B", "type": "string" }, "B": { "type": "string" } }),
            "only a description",
        );
    }

    #[test]
    fn a_name_is_unique_across_files() {
        let problems = check(&[
            source("model.json", json!({ "Same": { "type": "string" } })),
            source("protocol.json", json!({ "Same": { "type": "string" } })),
        ]);
        assert!(
            problems
                .iter()
                .any(|p| p.contains("already defined in model.json")),
            "{problems:?}"
        );
    }

    #[test]
    fn any_of_is_only_t_or_null() {
        refused(
            json!({ "A": { "anyOf": [{ "type": "string" }, { "type": "integer" }] } }),
            "anyOf is only",
        );
        refused(
            json!({ "A": { "anyOf": [{ "type": "string" }, { "type": "null" }, { "type": "integer" }] } }),
            "anyOf is only",
        );
        refused(
            json!({ "A": { "type": ["string", "null"] } }),
            "`type` is one type name",
        );
    }

    #[test]
    fn a_union_is_tagged_inline() {
        refused(
            json!({
                "A": { "type": "string" },
                "U": { "oneOf": [{ "$ref": "model.json#/$defs/A" }] }
            }),
            "untagged enum",
        );
        refused(
            json!({ "U": { "oneOf": [object(json!({ "name": { "type": "string" } }))] } }),
            "tagged by a `kind` const",
        );
        refused(
            json!({ "U": { "oneOf": [object(json!({ "kind": { "type": "string" } }))] } }),
            "string const",
        );
        refused(
            json!({ "U": { "oneOf": [
                { "type": "object", "required": ["kind"], "properties": { "kind": { "const": "a" } } },
                { "type": "object", "required": ["kind"], "properties": { "kind": { "const": "a" } } }
            ] } }),
            "taken by another variant",
        );
        refused(
            json!({
                "A": { "type": "string" },
                "U": { "oneOf": [
                    { "type": "object", "required": ["kind"], "properties": { "kind": { "const": "a" } } },
                    { "type": "object", "required": ["tag", "data"], "properties": { "tag": { "const": "b" }, "data": { "$ref": "model.json#/$defs/A" } } }
                ] }
            }),
            "mixes",
        );
        refused(
            json!({ "U": { "oneOf": [
                { "type": "object", "required": ["tag", "data"], "properties": { "tag": { "const": "b" }, "data": { "type": "string" } } }
            ] } }),
            "data a $ref",
        );
    }

    #[test]
    fn time_is_the_two_named_definitions() {
        refused(
            json!({ "A": { "type": "string", "format": "date-time" } }),
            "a date-time is a $ref to the Timestamp definition",
        );
        refused(
            json!({ "A": { "type": "string", "format": "date" } }),
            "a date is a $ref to the CivilDate definition",
        );
        refused(
            json!({ "Timestamp": { "type": "string", "format": "date-time", "pattern": "Z$" } }),
            "maps to a jiff type",
        );
        refused(
            json!({ "CivilDate": { "type": "string" } }),
            "maps to a jiff type",
        );
    }

    #[test]
    fn the_fail_closed_mark_is_only_true() {
        refused(
            json!({ "A": { "type": "string", "x-strait-fail-closed": false } }),
            "only ever `true`",
        );
    }

    #[test]
    fn an_optional_list_reads_null_as_empty() {
        let list = json!({ "type": "array", "items": { "type": "string" } });
        let nullable = json!({ "anyOf": [list, { "type": "null" }] });
        refused(
            json!({ "A": { "type": "object", "properties": { "tags": list } } }),
            "an optional list reads null as empty",
        );
        refused(
            json!({ "A": { "type": "object", "required": ["tags"], "properties": { "tags": nullable } } }),
            "a nullable list is only an optional property",
        );
        refused(
            json!({ "A": nullable }),
            "a nullable list is only an optional property",
        );
        refused(
            json!({ "A": { "type": "array", "items": nullable } }),
            "a nullable list is only an optional property",
        );
        assert_eq!(
            problems_of(json!({ "A": {
                "type": "object",
                "required": ["roles"],
                "properties": { "roles": list, "tags": nullable }
            } })),
            Vec::<String>::new()
        );
    }

    #[test]
    fn items_is_one_schema() {
        refused(
            json!({ "A": { "type": "array", "items": [{ "type": "string" }] } }),
            "a tuple is outside the profile",
        );
    }
}
