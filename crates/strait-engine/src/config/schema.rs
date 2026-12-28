// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The configuration's JSON Schema, generated from the types that parse the file (CLI-3,
//! ADR 0010), for editors to complete and check it. The one published is
//! `docs/guide/src/strait.schema.json`, which the `config_schema` test keeps at what this
//! module generates.
//!
//! A key's description is its doc comment, less the requirements it cites. What the types
//! can't say of a value written as text, its form, the types here do.

use std::borrow::Cow;

use schemars::generate::SchemaSettings;
use schemars::transform::{Transform, transform_subschemas};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde_json::Value;

use super::Config;

/// The schema of `strait.toml`.
pub fn schema() -> Value {
    let settings = SchemaSettings::draft2020_12().with_transform(AsWritten);
    let mut schema = settings.into_generator().into_root_schema_for::<Config>();
    schema.insert("title".into(), "strait.toml".into());
    schema.to_value()
}

/// Makes a schema say what a person writing TOML may write and should read: TOML has no
/// null, and a description cites no requirement.
#[derive(Clone)]
struct AsWritten;

impl Transform for AsWritten {
    fn transform(&mut self, schema: &mut Schema) {
        if let Some(Value::Array(types)) = schema.get_mut("type") {
            types.retain(|of| of != "null");
            if let [only] = types.as_slice() {
                let only = only.clone();
                schema.insert("type".into(), only);
            }
        }
        if let Some(Value::Array(of)) = schema.get_mut("anyOf") {
            of.retain(|of| of.get("type").is_none_or(|of| of != "null"));
            if let [Value::Object(only)] = of.as_slice() {
                let only = only.clone();
                schema.remove("anyOf");
                for (key, value) in only {
                    schema.ensure_object().entry(key).or_insert(value);
                }
            }
        }
        if let Some(Value::Array(values)) = schema.get_mut("enum") {
            values.retain(|of| !of.is_null());
        }
        // An option's stands for a default the description gives, a table's for its keys' own.
        if schema.get("default").is_some_and(says_nothing) {
            schema.remove("default");
        }
        if let Some(Value::String(description)) = schema.get_mut("description") {
            *description = uncited(&description.replace('\n', " "));
        }
        transform_subschemas(self, schema);
    }
}

/// Whether a default tells a reader nothing: no value, a table, or an empty list.
fn says_nothing(default: &Value) -> bool {
    default.is_null() || default.is_object() || default.as_array().is_some_and(Vec::is_empty)
}

/// A doc comment without the requirements it cites in parentheses, `(ENG-9, ADR 0016)`.
fn uncited(text: &str) -> String {
    let cites = |of: &str| {
        of.split(", ").all(|cited| {
            let (series, number) = cited
                .rsplit_once('-')
                .or_else(|| cited.split_once(' '))
                .unwrap_or_default();
            !series.is_empty()
                && series.bytes().all(|b| b.is_ascii_uppercase())
                && !number.is_empty()
                && number.bytes().all(|b| b.is_ascii_digit())
        })
    };
    let mut kept = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once(" (") {
        let Some((inside, after)) = after.split_once(')') else {
            break;
        };
        kept.push_str(before);
        if !cites(inside) {
            kept.push_str(&format!(" ({inside})"));
        }
        rest = after;
    }
    kept + rest
}

/// Implements [`JsonSchema`] for a form values are written in, where it is used.
macro_rules! written_as {
    ($($(#[$doc:meta])* $form:ident: $schema:tt;)*) => {$(
        $(#[$doc])*
        pub(super) struct $form;

        impl JsonSchema for $form {
            fn inline_schema() -> bool {
                true
            }

            fn schema_name() -> Cow<'static, str> {
                stringify!($form).into()
            }

            fn json_schema(_: &mut SchemaGenerator) -> Schema {
                json_schema!($schema)
            }
        }
    )*};
}

written_as! {
    /// What [`parse_duration`](super::parse_duration) reads (CLI-4), longer than 0.
    Duration: { "type": "string", "pattern": "^0*[1-9][0-9]*[smhd]$" };
    /// A [`Duration`] of a minute or more (ENG-9).
    Cycle: {
        "type": "string",
        "pattern": "^0*([1-9][0-9]*[mhd]|([6-9][0-9]|[1-9][0-9]{2,})s)$"
    };
    /// What [`parse_size`](super::parse_size) reads (CLI-4).
    Size: { "type": "string", "pattern": "^(0|[0-9]+(B|KiB|MiB|GiB|TiB))$" };
    /// What [`KeepTips`](super::KeepTips) reads: a duration of 0 keeps none.
    Keep: {
        "anyOf": [
            { "type": "string", "pattern": "^(0|[0-9]+[smhd])$" },
            { "type": "boolean" },
            { "const": 0 }
        ]
    };
    /// What [`Reserve`](crate::budget::Reserve) takes.
    Share: { "type": "number", "minimum": 0, "exclusiveMaximum": 1 };
    /// A visibility, as the canonical model names them.
    Level: { "type": "string", "enum": ["private", "internal", "public"] };
    /// An absolute URL.
    BaseUrl: { "type": "string", "format": "uri" };
    /// A table whose keys the engine leaves to whoever owns it.
    AnyTable: { "type": "object" };
}

/// Exactly one of `org` and `user` names a namespace (ADR 0017).
pub(super) fn one_namespace() -> Value {
    serde_json::json!([{ "required": ["org"] }, { "required": ["user"] }])
}

#[cfg(test)]
mod tests {
    use super::uncited;

    #[test]
    fn a_description_loses_the_requirements_it_cites_and_keeps_the_rest() {
        assert_eq!(
            uncited("How often (at most) it runs (ENG-9, ADR 0008). Never below `1m` (CLI-4)."),
            "How often (at most) it runs. Never below `1m`."
        );
        assert_eq!(uncited("A share (0.2)"), "A share (0.2)");
        assert_eq!(uncited("Unclosed (ENG-9"), "Unclosed (ENG-9");
    }
}
