// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What the engine holds every message to (PROTO-7): the schema, formats included, then the
//! types generated from it. A message either rejects names the field at fault, and never what
//! the field holds, which may be a forge's text (ADR 0016).

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use jsonschema::{Draft, Validator};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

/// The schema's bundle, with the validators made of it so far.
pub(crate) struct Contract {
    bundle: Value,
    /// A validator for each definition or part of one asked for, by its text.
    validators: Mutex<HashMap<String, Arc<Validator>>>,
}

/// The field a message was rejected for, and what rejected it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Misread {
    /// Its path, such as `snapshots[0].data.number`; empty for the whole value.
    field: String,
    by: By,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum By {
    Schema,
    /// The schema accepts it: the two disagree, which the fixture corpus is to record.
    Types,
}

impl Misread {
    /// `field`, which the schema takes for any string and which holds something else.
    pub(crate) fn undecoded(field: &str) -> Self {
        Misread {
            field: field.to_string(),
            by: By::Types,
        }
    }

    /// What was wrong with `message`, such as "its answer to `list`".
    pub(crate) fn of(&self, message: &str) -> String {
        let at = match &self.field[..] {
            "" => message.to_string(),
            field => format!("`{field}` in {message}"),
        };
        match self.by {
            By::Schema => format!("{at} isn't what the schema takes"),
            By::Types => {
                format!("{at} is what the schema takes, and not the types generated from it")
            }
        }
    }
}

/// The half of a call a definition is asked for.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Half {
    Arguments,
    Answer,
}

pub(crate) static CONTRACT: LazyLock<Contract> = LazyLock::new(|| Contract {
    bundle: serde_json::from_str(strait_schema::BUNDLE).expect("the bundle is JSON"),
    validators: Mutex::default(),
});

impl Contract {
    /// The definition of an operation's arguments or of its answer.
    pub(crate) fn operation(&self, method: &str, half: Half) -> &str {
        let union = match half {
            Half::Arguments => "Call",
            Half::Answer => "CallAnswer",
        };
        let variants = self.bundle["$defs"][union]["oneOf"].as_array();
        variants
            .into_iter()
            .flatten()
            .map(|variant| &variant["properties"])
            .find(|properties| properties["tag"]["const"] == method)
            .and_then(|properties| referred(&properties["data"]))
            .expect("the schema defines every operation the trait has")
    }

    /// Whether `value` is a `definition`, formats included.
    pub(crate) fn check(&self, definition: &str, value: &Value) -> Result<(), Misread> {
        let node = json!({ "$ref": format!("{DEFINITIONS}{definition}") });
        if self.takes(&node, value) {
            return Ok(());
        }
        let field = self.rejected(&node, value, String::new());
        Err(Misread {
            field: field.unwrap_or_default(),
            by: By::Schema,
        })
    }

    /// `value` read as a `definition`.
    pub(crate) fn read<T: DeserializeOwned>(
        &self,
        definition: &str,
        value: &Value,
    ) -> Result<T, Misread> {
        self.check(definition, value)?;
        T::deserialize(value).map_err(|_| {
            let node = json!({ "$ref": format!("{DEFINITIONS}{definition}") });
            Misread {
                field: self.unread(&node, value, String::new()).unwrap_or_default(),
                by: By::Types,
            }
        })
    }

    /// `value` without the fields a `definition` has none of, at every depth: a newer minor
    /// version adds some.
    pub(crate) fn known(&self, definition: &str, value: &Value) -> Value {
        self.pruned(&self.bundle["$defs"][definition], value)
    }

    fn pruned(&self, node: &Value, value: &Value) -> Value {
        if let Some(name) = referred(node) {
            return self.known(name, value);
        }
        if let Some(list) = node["anyOf"].get(0) {
            return self.pruned(list, value);
        }
        if let Some(variants) = node["oneOf"].as_array() {
            return match variant(variants, value) {
                Ok(variant) => self.pruned(variant, value),
                Err(_) => value.clone(),
            };
        }
        match value {
            Value::Object(fields) => {
                let closed = node["additionalProperties"] == false;
                let known = fields.iter().filter_map(|(name, value)| {
                    let value = match node["properties"].get(name) {
                        Some(node) => self.pruned(node, value),
                        None if closed => return None,
                        None => value.clone(),
                    };
                    Some((name.clone(), value))
                });
                Value::Object(known.collect())
            }
            Value::Array(items) => {
                let items = items.iter().map(|item| self.pruned(&node["items"], item));
                Value::Array(items.collect())
            }
            _ => value.clone(),
        }
    }

    fn takes(&self, node: &Value, value: &Value) -> bool {
        self.validator(node).is_valid(value)
    }

    fn validator(&self, node: &Value) -> Arc<Validator> {
        let key = node.to_string();
        let mut validators = self
            .validators
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        validators
            .entry(key)
            .or_insert_with(|| {
                let mut schema = node.as_object().cloned().unwrap_or_default();
                schema.insert("$schema".into(), self.bundle["$schema"].clone());
                schema.insert("$defs".into(), self.bundle["$defs"].clone());
                let validator = jsonschema::options()
                    .with_draft(Draft::Draft202012)
                    .should_validate_formats(true)
                    .build(&Value::Object(schema));
                Arc::new(validator.expect("the bundle is a schema"))
            })
            .clone()
    }

    /// The path of the deepest field of `value` the schema at `node` rejects, if it does.
    fn rejected(&self, node: &Value, value: &Value, path: String) -> Option<String> {
        if self.takes(node, value) {
            return None;
        }
        for part in self.parts(node, value) {
            let at = part.step.after(&path);
            let found = match part.value {
                Some(value) => match part.node {
                    Some(node) => self.rejected(node, value, at),
                    // No property of that name.
                    None => Some(at),
                },
                None => Some(at),
            };
            if found.is_some() {
                return found;
            }
        }
        Some(path)
    }

    /// The path of the deepest field of `value` the types generated for `node` don't read.
    fn unread(&self, node: &Value, value: &Value, path: String) -> Option<String> {
        if let Some(name) = referred(node)
            && strait_schema::round_trip(name, value.clone()).is_some_and(|read| read.is_ok())
        {
            return None;
        }
        if node["type"] == "integer" && !(value.is_u64() || value.is_i64()) {
            return Some(path);
        }
        let deeper = self.parts(node, value).into_iter().find_map(|part| {
            let at = part.step.after(&path);
            self.unread(part.node?, part.value?, at)
        });
        deeper.or_else(|| referred(node).map(|_| path))
    }

    /// What `value` is made of, each part with the schema `node` has for it.
    fn parts<'a>(&'a self, node: &'a Value, value: &'a Value) -> Vec<Part<'a>> {
        let whole = |node| {
            vec![Part {
                step: Step::None,
                node: Some(node),
                value: Some(value),
            }]
        };
        if let Some(name) = referred(node) {
            return whole(&self.bundle["$defs"][name]);
        }
        // An optional list, the only form `anyOf` takes: the array, or null.
        if let Some(list) = node["anyOf"].get(0) {
            return whole(list);
        }
        if let Some(variants) = node["oneOf"].as_array() {
            return match variant(variants, value) {
                Ok(variant) => whole(variant),
                Err(tag) => vec![Part {
                    step: Step::Field(tag),
                    node: None,
                    value: None,
                }],
            };
        }
        match value {
            Value::Object(fields) => object(node, fields),
            Value::Array(items) if node["items"].is_object() => {
                let part = |(index, value)| Part {
                    step: Step::Item(index),
                    node: Some(&node["items"]),
                    value: Some(value),
                };
                items.iter().enumerate().map(part).collect()
            }
            _ => Vec::new(),
        }
    }
}

const DEFINITIONS: &str = "#/$defs/";

/// The definition `node` refers to, when that is all it is.
fn referred(node: &Value) -> Option<&str> {
    node["$ref"].as_str()?.strip_prefix(DEFINITIONS)
}

struct Part<'a> {
    step: Step<'a>,
    /// None for a field the schema doesn't have.
    node: Option<&'a Value>,
    /// None for a field that is missing.
    value: Option<&'a Value>,
}

/// How a part is reached from the value that holds it.
enum Step<'a> {
    None,
    Field(&'a str),
    Item(usize),
}

impl Step<'_> {
    fn after(&self, path: &str) -> String {
        match self {
            Step::None => path.to_string(),
            Step::Field(name) if path.is_empty() => shown(name).to_string(),
            Step::Field(name) => format!("{path}.{}", shown(name)),
            Step::Item(index) => format!("{path}[{index}]"),
        }
    }
}

/// A field's name, unless it is no name the schema could have: a peer writes what it wants
/// there.
fn shown(name: &str) -> &str {
    let named = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
    match name.len() <= 64 && name.chars().all(named) {
        true => name,
        false => "?",
    }
}

/// The variant of a union `value` is tagged as, or the name of the tag that says none of them.
fn variant<'a>(variants: &'a [Value], value: &Value) -> Result<&'a Value, &'static str> {
    let tag = match variants.first() {
        Some(variant) if variant["properties"].get("tag").is_some() => "tag",
        _ => "kind",
    };
    variants
        .iter()
        .find(|variant| value.get(tag) == Some(&variant["properties"][tag]["const"]))
        .ok_or(tag)
}

fn object<'a>(node: &'a Value, fields: &'a Map<String, Value>) -> Vec<Part<'a>> {
    let known = node["properties"].as_object();
    let present = fields.iter().map(|(name, value)| Part {
        step: Step::Field(name),
        node: known.and_then(|known| known.get(name)),
        value: Some(value),
    });
    let required = node["required"].as_array().into_iter().flatten();
    let missing = required
        .filter_map(Value::as_str)
        .filter(|name| !fields.contains_key(*name))
        .map(|name| Part {
            step: Step::Field(name),
            node: None,
            value: None,
        });
    present.chain(missing).collect()
}
