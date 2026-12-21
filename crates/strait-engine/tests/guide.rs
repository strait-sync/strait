// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The user guide's configuration page lists every key the configuration parses, and only
//! those; and every TOML example in the guide parses.
//!
//! The parsed keys come from the configuration's own `Deserialize` impls, walked by a
//! deserializer that answers each struct with all its fields, each map with one entry and
//! each sequence with one element, recording the dotted path of every leaf: `<>` stands for
//! a map key, `[]` for a sequence element, which a leaf drops. The guide's keys are the first
//! cell of each table row of `configuration.md` that is a code span, each `<name>` in it
//! read as `<>`.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::value::{Error, StrDeserializer};
use serde::de::{self, DeserializeSeed, IntoDeserializer, MapAccess, SeqAccess, Visitor};
use strait_engine::config::Config;

fn guide() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/guide/src")
}

#[test]
fn the_guide_lists_every_configuration_key_and_only_those() {
    let parsed = parsed_keys();
    let page = std::fs::read_to_string(guide().join("configuration.md")).unwrap();
    let listed = listed_keys(&page);
    let unlisted: Vec<_> = parsed.difference(&listed).collect();
    let unparsed: Vec<_> = listed.difference(&parsed).collect();
    assert!(
        unlisted.is_empty() && unparsed.is_empty(),
        "docs/guide/src/configuration.md and the configuration disagree.\n\
         Parsed but not in the guide: {unlisted:#?}\n\
         In the guide but not parsed: {unparsed:#?}"
    );
}

/// A block whose first line is `# strait.toml` is a whole file, and is validated as one;
/// any other `toml` block is a fragment, which must still have the configuration's shape.
#[test]
fn every_toml_example_in_the_guide_parses() {
    let mut checked = 0;
    for page in pages(&guide()) {
        let text = std::fs::read_to_string(&page).unwrap();
        for block in toml_blocks(&text) {
            let shown = page.strip_prefix(guide()).unwrap().display();
            if block.starts_with("# strait.toml\n") {
                if let Err(error) = Config::parse(&block) {
                    panic!("{shown}: a whole file doesn't load: {error}\n{block}");
                }
            } else if let Err(error) = toml::from_str::<Config>(&block) {
                panic!("{shown}: a fragment doesn't parse: {error}\n{block}");
            }
            checked += 1;
        }
    }
    assert!(checked > 0, "no TOML example found in the guide");
}

#[test]
fn the_walk_records_leaves_by_path() {
    #[derive(Deserialize)]
    #[allow(dead_code)]
    struct Inner {
        a: u64,
        b: Option<String>,
    }
    #[derive(Deserialize)]
    #[allow(dead_code)]
    struct Outer {
        top: bool,
        map: std::collections::BTreeMap<String, Inner>,
        list: Vec<Inner>,
        names: Vec<String>,
    }
    let keys = RefCell::new(BTreeSet::new());
    Outer::deserialize(Walk::root(&keys)).unwrap();
    let expected = [
        "list[].a", "list[].b", "map.<>.a", "map.<>.b", "names", "top",
    ];
    assert_eq!(
        keys.into_inner(),
        expected.into_iter().map(String::from).collect()
    );
}

#[test]
fn a_guide_row_is_read_with_its_placeholders_as_one() {
    let page = "| Key | Default |\n| --- | --- |\n| `instances.<id>.kind` | required |\n\
                | `syncs.<name>.destinations.<name>.org` | none |\nprose `not.a.row`\n";
    assert_eq!(
        listed_keys(page),
        BTreeSet::from([
            "instances.<>.kind".to_string(),
            "syncs.<>.destinations.<>.org".to_string(),
        ])
    );
}

fn parsed_keys() -> BTreeSet<String> {
    let keys = RefCell::new(BTreeSet::new());
    if let Err(error) = Config::deserialize(Walk::root(&keys)) {
        panic!("the walk didn't reach every key: {error}; it recorded {keys:#?}");
    }
    keys.into_inner()
}

fn listed_keys(page: &str) -> BTreeSet<String> {
    page.lines()
        .filter_map(|line| line.strip_prefix("| `"))
        .filter_map(|rest| rest.split_once('`'))
        .map(|(key, _)| placeholders_as_one(key))
        .collect()
}

/// `instances.<id>.kind` as `instances.<>.kind`.
fn placeholders_as_one(key: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for c in key.chars() {
        match c {
            '<' => {
                inside = true;
                out.push_str("<>");
            }
            '>' => inside = false,
            _ if inside => {}
            _ => out.push(c),
        }
    }
    out
}

fn pages(dir: &Path) -> Vec<PathBuf> {
    let mut pages = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            pages.extend(self::pages(&path));
        } else if path.extension().is_some_and(|extension| extension == "md") {
            pages.push(path);
        }
    }
    pages.sort();
    pages
}

fn toml_blocks(text: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        match &mut current {
            None if line.trim_end() == "```toml" => current = Some(String::new()),
            Some(_) if line.trim_end() == "```" => blocks.extend(current.take()),
            Some(block) => {
                block.push_str(line);
                block.push('\n');
            }
            None => {}
        }
    }
    blocks
}

/// A deserializer that visits every key of a type and records the path of each leaf. A leaf
/// gets a value its type takes: a string is a duration (`1s`), except where a URL is read
/// with `deserialize_str`, which `url::Url` does.
struct Walk<'k> {
    path: String,
    keys: &'k RefCell<BTreeSet<String>>,
}

impl<'k> Walk<'k> {
    fn root(keys: &'k RefCell<BTreeSet<String>>) -> Self {
        Walk {
            path: String::new(),
            keys,
        }
    }

    fn child(&self, segment: &str) -> Walk<'k> {
        let path = match (self.path.is_empty(), segment) {
            (true, _) => segment.to_string(),
            (false, "[]") => format!("{}[]", self.path),
            (false, _) => format!("{}.{segment}", self.path),
        };
        Walk {
            path,
            keys: self.keys,
        }
    }

    fn leaf(&self) {
        let path = self.path.strip_suffix("[]").unwrap_or(&self.path);
        self.keys.borrow_mut().insert(path.to_string());
    }
}

macro_rules! leaf {
    ($($method:ident => $visit:ident($($value:expr)?)),* $(,)?) => {
        $(
            fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
                self.leaf();
                visitor.$visit($($value)?)
            }
        )*
    };
}

impl<'de> de::Deserializer<'de> for Walk<'_> {
    type Error = Error;

    leaf! {
        deserialize_any => visit_bool(true),
        deserialize_bool => visit_bool(true),
        deserialize_i8 => visit_i64(1),
        deserialize_i16 => visit_i64(1),
        deserialize_i32 => visit_i64(1),
        deserialize_i64 => visit_i64(1),
        deserialize_u8 => visit_u64(1),
        deserialize_u16 => visit_u64(1),
        deserialize_u32 => visit_u64(1),
        deserialize_u64 => visit_u64(1),
        deserialize_f32 => visit_f64(0.1),
        deserialize_f64 => visit_f64(0.1),
        deserialize_char => visit_char('x'),
        deserialize_str => visit_str("https://example.com/"),
        // A duration and a size alike.
        deserialize_string => visit_str("0"),
        deserialize_bytes => visit_bytes(&[]),
        deserialize_byte_buf => visit_bytes(&[]),
        deserialize_unit => visit_unit(),
        deserialize_identifier => visit_str("<>"),
        deserialize_ignored_any => visit_unit(),
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_some(self)
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_seq(One {
            walk: Some(self.child("[]")),
        })
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_map(Fields {
            fields: &["<>"],
            next: 0,
            walk: self,
        })
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        visitor.visit_map(Fields {
            fields,
            next: 0,
            walk: self,
        })
    }

    /// An enum of unit variants, such as `log_format`, is a leaf written as its first
    /// variant's name; one whose variants carry fields the walk doesn't know how to visit.
    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.leaf();
        let first: StrDeserializer<'_, Error> = variants[0].into_deserializer();
        visitor.visit_enum(first).map_err(|error: Error| {
            de::Error::custom(format!(
                "{}: an enum the walk can't visit as a name: {error}",
                self.path
            ))
        })
    }
}

/// A sequence of one element.
struct One<'k> {
    walk: Option<Walk<'k>>,
}

impl<'de> SeqAccess<'de> for One<'_> {
    type Error = Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Error> {
        self.walk
            .take()
            .map(|walk| seed.deserialize(walk))
            .transpose()
    }
}

/// A struct's fields in turn, or a map's one entry, keyed `<>`.
struct Fields<'k> {
    fields: &'static [&'static str],
    next: usize,
    walk: Walk<'k>,
}

impl<'de> MapAccess<'de> for Fields<'_> {
    type Error = Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Error> {
        let Some(field) = self.fields.get(self.next) else {
            return Ok(None);
        };
        let key: StrDeserializer<'_, Error> = field.into_deserializer();
        seed.deserialize(key).map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Error> {
        let field = self.fields[self.next];
        self.next += 1;
        seed.deserialize(self.walk.child(field))
    }
}
