// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The configuration's JSON Schema, generated from the types that parse the file (CLI-3): it
//! states each default as the engine takes it, says of a file what the engine says, and is
//! the one published.

use std::path::Path;

use jiff::SignedDuration;
use jsonschema::Validator;
use serde_json::{Value, json};
use strait_engine::config::{self, Config};
use strait_sdk::model::Visibility;

/// A file with the required keys alone, one table of each kind.
const LEFT_OUT: &str = r#"
[instances.github]
kind = "github"
url = "https://github.com"

[instances.home]
kind = "forgejo"
url = "https://forgejo.example"

[credentials.gh]
instance = "github"
kind = "github-pat"
token_file = "/run/secrets/gh"

[credentials.fj]
instance = "home"
kind = "token"
token_env = "FORGEJO_TOKEN"

[syncs.main]
source = { credential = "gh", org = "acme" }

[syncs.main.destinations.home]
credential = "fj"
org = "replicas"
"#;

/// The defaults CLI-5 to CLI-9 state, by the table and the key each is for. One that follows
/// another key or the forge is in its key's description, and has none here.
fn stated() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        ("", "cycle", json!("5m")),
        ("", "attribution_bound", json!("1h")),
        ("", "relation_probe_interval", json!("1h")),
        ("", "collection_listing_interval", json!("1h")),
        ("", "rejected_retry_interval", json!("24h")),
        ("", "escalate_after", json!("24h")),
        ("", "expiry_warning", json!("30d")),
        ("", "log_retention", json!("90d")),
        ("", "log_content_retention", json!("30d")),
        ("", "log_format", json!("text")),
        ("instances.home", "reserve", json!(0.2)),
        ("instances.home.backoff", "initial", json!("30s")),
        ("instances.home.backoff", "max", json!("30m")),
        ("syncs.main", "lfs_allowance", json!("5GiB")),
        ("syncs.main.destinations.home", "ceiling", json!("private")),
        ("syncs.main.destinations.home", "auto_join", json!(true)),
        ("syncs.main.destinations.home", "lfs", json!(true)),
        (
            "syncs.main.destinations.home",
            "keep_overwritten_tips",
            json!("90d"),
        ),
        (
            "syncs.main.destinations.home",
            "keep_rewritten_tips",
            json!(false),
        ),
        (
            "syncs.main.destinations.home",
            "archive_orphaned",
            json!(false),
        ),
        (PROTECTIONS, "lock_issues", json!(true)),
        (PROTECTIONS, "signposting", json!(true)),
        (PROTECTIONS, "features_off", json!(true)),
        (PROTECTIONS, "forking_off", json!(true)),
        (PROTECTIONS, "branch_protection", json!(true)),
        (PROTECTIONS, "create_private", json!(true)),
    ]
}

const PROTECTIONS: &str = "syncs.main.destinations.home.protections";

/// Every property the schema gives, by its dotted path: `<>` stands for a key the file
/// chooses, `[]` for an element of a list.
fn properties(schema: &Value) -> Vec<(String, Value)> {
    fn walk(root: &Value, at: &Value, path: &str, found: &mut Vec<(String, Value)>) {
        if let Some(of) = at["$ref"].as_str() {
            let of = root.pointer(of.trim_start_matches('#')).unwrap();
            walk(root, of, path, found);
        }
        for (key, property) in at["properties"].as_object().into_iter().flatten() {
            let path = match path {
                "" => key.clone(),
                _ => format!("{path}.{key}"),
            };
            found.push((path.clone(), property.clone()));
            walk(root, property, &path, found);
        }
        if at["additionalProperties"].is_object() {
            walk(
                root,
                &at["additionalProperties"],
                &format!("{path}.<>"),
                found,
            );
        }
        if at["items"].is_object() {
            walk(root, &at["items"], &format!("{path}[]"), found);
        }
    }
    let mut found = Vec::new();
    walk(schema, schema, "", &mut found);
    found
}

/// The path of a table's key among [`properties`].
fn property_of(table: &str, key: &str) -> String {
    let table = table
        .replace("instances.home", "instances.<>")
        .replace("syncs.main", "syncs.<>")
        .replace("destinations.home", "destinations.<>");
    if table.is_empty() {
        key.to_string()
    } else {
        format!("{table}.{key}")
    }
}

/// What a file comes to once each key left out took its default.
fn effective(text: &str) -> Vec<String> {
    let config = Config::parse(text).unwrap_or_else(|error| panic!("{error}\n{text}"));
    let home = &config.instances["home"];
    let sync = &config.syncs["main"];
    let destination = &sync.destinations["home"];
    let protections = &destination.protections;
    vec![
        format!("cycle {:?}", config.cycle()),
        format!("actors {:?}", config.actor_check_interval()),
        format!("relations {:?}", config.relation_probe_interval()),
        format!("collections {:?}", config.collection_listing_interval()),
        format!("rejected {:?}", config.rejected_retry_interval()),
        format!("stale {:?}", config.stale_after()),
        format!("escalate {:?}", config.escalate_after()),
        format!("expiry {:?}", config.expiry_warning()),
        format!("log {:?}", config.log_retention()),
        format!("content {:?}", config.log_content_retention()),
        format!("format {:?}", config.log_format),
        format!("reserve {:?}", home.reserve),
        format!("backoff {:?}", home.backoff()),
        format!("lfs allowance {}", sync.lfs_allowance),
        format!("ceiling {:?}", destination.ceiling()),
        format!("auto_join {}", destination.auto_join),
        format!("lfs {}", destination.lfs),
        format!("overwritten {:?}", destination.keep_overwritten_tips),
        format!("rewritten {:?}", destination.keep_rewritten_tips),
        format!("orphaned {}", destination.archive_orphaned),
        format!("lock {}", protections.lock_issues),
        format!("signposting {}", protections.signposting),
        format!("features {}", protections.features_off),
        format!("forking {}", protections.forking_off),
        format!("branch {}", protections.branch_protection),
        format!("private {}", destination.create_private(false)),
    ]
}

/// `LEFT_OUT` with one key set in one of its tables.
fn with(table: &str, key: &str, value: &Value) -> String {
    let set = format!("{key} = {value}\n");
    if table.is_empty() {
        return format!("{set}{LEFT_OUT}");
    }
    let header = format!("[{table}]\n");
    if LEFT_OUT.contains(&header) {
        LEFT_OUT.replace(&header, &format!("{header}{set}"))
    } else {
        format!("{LEFT_OUT}\n{header}{set}")
    }
}

/// CLI-A7 (part): each key of CLI-5 to CLI-9 left out takes the default the spec states,
/// which the schema states too.
#[test]
fn a_key_left_out_takes_the_default_the_schema_states() {
    let schema = config::schema();
    let properties = properties(&schema);
    let stated = stated();
    let left_out = effective(LEFT_OUT);
    for (table, key, default) in &stated {
        let path = property_of(table, key);
        let (_, property) = properties
            .iter()
            .find(|(of, _)| *of == path)
            .unwrap_or_else(|| panic!("the schema has no {path}"));
        assert_eq!(property["default"], *default, "{path}");
        assert_eq!(effective(&with(table, key, default)), left_out, "{path}");
    }
    // The schema states no default the spec doesn't.
    let known: Vec<String> = stated
        .iter()
        .map(|(table, key, _)| property_of(table, key))
        .collect();
    for (path, property) in &properties {
        assert!(
            property.get("default").is_none() || known.contains(path),
            "{path} has the default {}",
            property["default"]
        );
    }
}

/// CLI-A7 (part): a default that follows another key, the forge or the data directory is no
/// single value for the schema to state: its description says it, and the engine takes it.
#[test]
fn a_default_that_follows_something_is_described_and_taken() {
    let properties = properties(&config::schema());
    let says = |path: &str, what: &str| {
        let (_, property) = properties.iter().find(|(of, _)| of == path).unwrap();
        let description = property["description"].as_str().unwrap();
        assert!(description.contains(what), "{path}: {description}");
    };
    let config = Config::parse(LEFT_OUT).unwrap();
    let on = |url: &str| {
        let moved = LEFT_OUT.replace("https://forgejo.example", url);
        let moved = moved.replace(
            "org = \"replicas\"",
            "org = \"replicas\"\nceiling = \"public\"",
        );
        Config::parse(&moved).unwrap()
    };

    says("stale_after", "three times `cycle`");
    assert_eq!(config.stale_after(), SignedDuration::from_mins(15));
    let slower = Config::parse(&with("", "cycle", &json!("10m"))).unwrap();
    assert_eq!(slower.stale_after(), SignedDuration::from_mins(30));
    says("control_socket", "`control.sock` in the data directory");
    let socket = config.control_socket(Path::new("/data"));
    assert_eq!(socket, Path::new("/data/control.sock"));
    says("git_cache_dir", "`git` in the data directory");
    assert_eq!(config.git_cache_dir, None);

    says("instances.<>.origins", "github.com's three");
    let origins = |config: &Config, id: &str| -> Vec<String> {
        let origins = config.instances[id].origins().unwrap();
        origins.iter().map(|of| of.ascii_serialization()).collect()
    };
    assert_eq!(
        origins(&config, "github"),
        [
            "https://github.com",
            "https://api.github.com",
            "https://uploads.github.com"
        ]
    );
    assert_eq!(origins(&config, "home"), ["https://forgejo.example"]);

    says(
        "instances.<>.repeated_listings",
        "not on GitLab.com and Codeberg",
    );
    says(
        "syncs.<>.destinations.<>.protections.create_private",
        "but on Codeberg",
    );
    says(
        "syncs.<>.destinations.<>.include",
        "on Codeberg public repositories only",
    );
    for (url, listed, codeberg) in [
        ("https://forgejo.example", true, false),
        ("https://gitlab.com", false, false),
        ("https://codeberg.org", false, true),
    ] {
        let config = on(url);
        let home = &config.instances["home"];
        assert_eq!(home.repeated_listings(), listed, "{url}");
        assert_eq!(home.is_codeberg(), codeberg, "{url}");
        let destination = &config.syncs["main"].destinations["home"];
        assert_eq!(destination.create_private(codeberg), !codeberg, "{url}");
        let selection = destination.selection(codeberg);
        let public = codeberg.then_some(Visibility::Public);
        assert_eq!(selection.include.len(), 1, "{url}");
        assert_eq!(selection.include[0].visibility, public, "{url}");
        assert_eq!(selection.exclude.len(), 1, "{url}");
        assert_eq!(selection.exclude[0].fork, Some(true), "{url}");
    }
}

/// Each key says what it is for, in a user's words: neither a requirement nor a Rust path.
#[test]
fn every_key_is_described() {
    for (path, property) in properties(&config::schema()) {
        let description = property["description"].as_str().unwrap_or_default();
        assert!(!description.is_empty(), "{path} has no description");
        for unwanted in ["[`", "::", "ENG-", "CLI-", "ADR "] {
            assert!(!description.contains(unwanted), "{path}: {description}");
        }
    }
}

fn validator() -> Validator {
    jsonschema::validator_for(&config::schema()).unwrap()
}

/// What the schema finds wrong with a file.
fn refusals(validator: &Validator, text: &str) -> Vec<String> {
    let file: Value = toml::from_str(text).unwrap_or_else(|error| panic!("{error}\n{text}"));
    validator
        .iter_errors(&file)
        .map(|error| format!("{}: {}", error.instance_path(), error.masked()))
        .collect()
}

/// CLI-3: a file is validated against the schema as it is parsed, since the types that parse
/// it make the schema: each refuses a key, a form or a value that the other does. What a rule
/// on two keys or the longest duration refuses, the engine alone does.
#[test]
fn the_schema_and_the_engine_say_the_same_of_a_file() {
    let validator = validator();
    let of = |from: &str, to: &str| {
        assert!(LEFT_OUT.contains(from), "{from}");
        LEFT_OUT.replace(from, to)
    };
    let destination = |keys: &str| of("org = \"replicas\"", keys);
    let instance = |keys: &str| {
        let url = "url = \"https://forgejo.example\"";
        of(url, &format!("{url}\n{keys}"))
    };
    let token = "kind = \"github-pat\"\ntoken_file = \"/run/secrets/gh\"";
    let app = "kind = \"github-app\"\napp_id = 1\ninstallation_id = 2\n\
               private_key_file = \"/run/key.pem\"";
    let protections = |keys: &str| format!("{LEFT_OUT}\n[{PROTECTIONS}]\n{keys}\n");

    let accepted = [
        String::new(),
        LEFT_OUT.to_string(),
        of(token, app),
        destination("user = \"ada\""),
        destination("org = \"replicas\"\nkeep_overwritten_tips = 0"),
        destination("org = \"replicas\"\nkeep_rewritten_tips = true"),
        destination("org = \"replicas\"\nkeep_rewritten_tips = \"30d\""),
        destination("org = \"replicas\"\nceiling = \"internal\""),
        destination("org = \"replicas\"\ninclude = [{ visibility = \"public\", fork = false }]"),
        destination("org = \"replicas\"\nexclude = [{ name = \"tmp-*\", topics = [\"old\"] }]"),
        destination("org = \"replicas\"\npaths = { \"acme/widgets\" = \"tools\" }"),
        instance("reserve = 0"),
        instance("budgets.api = { windows = [{ limit = 5, period = \"1s\" }], serial = true }"),
        instance("settings = { anything = [1, 2] }"),
        with("syncs.main", "lfs_allowance", &json!("500MiB")),
        with("syncs.main", "lfs_allowance", &json!("0")),
        with("", "cycle", &json!("90s")),
        with("", "cycle", &json!("60s")),
        with("", "cycle", &json!("0100s")),
        with("", "cycle", &json!("1m")),
        with("", "log_retention", &json!("1s")),
        with("", "log_retention", &json!("010d")),
        destination("org = \"replicas\"\nkeep_rewritten_tips = \"0d\""),
        protections("create_private = false"),
    ];
    for text in &accepted {
        assert_eq!(refusals(&validator, text), Vec::<String>::new(), "{text}");
        assert!(Config::parse(text).is_ok(), "{text}");
    }

    let refused = [
        // A key nothing knows, an inline secret among them.
        with("", "cicle", &json!("5m")),
        instance("token = \"SENTINEL\""),
        of("token_env = \"FORGEJO_TOKEN\"", "token = \"SENTINEL\""),
        of(token, &app.replace("private_key_file", "private_key")),
        destination("org = \"replicas\"\nmirror = true"),
        protections("locks = false"),
        // A required key left out.
        of("kind = \"forgejo\"\n", ""),
        of("url = \"https://github.com\"\n", ""),
        of("instance = \"home\"\n", ""),
        of("source = { credential = \"gh\", org = \"acme\" }\n", ""),
        of("credential = \"fj\"\n", ""),
        // Another form than the value's.
        with("", "cycle", &json!(300)),
        with("", "cycle", &json!("5 minutes")),
        with("", "log_retention", &json!("90")),
        with("syncs.main", "lfs_allowance", &json!("5GB")),
        with("syncs.main", "lfs_allowance", &json!(5)),
        with("", "log_format", &json!("xml")),
        instance("reserve = 1"),
        instance("budgets.api = { windows = [{ limit = 0, period = \"1h\" }] }"),
        instance("budgets.api = { windows = [{ limit = 5 }] }"),
        destination("org = \"replicas\"\nkeep_rewritten_tips = 90"),
        destination("org = \"replicas\"\nceiling = \"secret\""),
        destination("org = \"replicas\"\nauto_join = \"yes\""),
        // A duration of none, or a cycle below a minute.
        with("", "cycle", &json!("30s")),
        with("", "cycle", &json!("059s")),
        with("", "cycle", &json!("0")),
        with("", "cycle", &json!("0m")),
        with("", "attribution_bound", &json!("0")),
        with("", "relation_probe_interval", &json!("0")),
        with("", "collection_listing_interval", &json!("0h")),
        with("", "rejected_retry_interval", &json!("0")),
        with("", "stale_after", &json!("0")),
        with("", "escalate_after", &json!("00s")),
        with("", "expiry_warning", &json!("0")),
        with("", "log_retention", &json!("0")),
        with("", "log_content_retention", &json!("0")),
        instance("budgets.api = { windows = [{ limit = 5, period = \"0\" }] }"),
        instance("backoff = { initial = \"0\" }"),
        instance("backoff = { max = \"0\" }"),
        // Not exactly one of the keys of which one is needed.
        destination(""),
        destination("org = \"replicas\"\nuser = \"ada\""),
        of("org = \"acme\" }", "org = \"acme\", user = \"ada\" }"),
        of("credential = \"gh\", org = \"acme\"", "credential = \"gh\""),
        of("token_env = \"FORGEJO_TOKEN\"\n", ""),
        of("token_env = ", "token_file = \"/x\"\ntoken_env = "),
        of(token, &app.replace("app_id = 1\n", "")),
        of(token, &format!("{app}\ntoken_env = \"X\"")),
        of("token_env = ", "app_id = 1\ntoken_env = "),
    ];
    for text in &refused {
        assert_ne!(refusals(&validator, text), Vec::<String>::new(), "{text}");
        let error = Config::parse(text).expect_err(text).to_string();
        assert!(!error.contains("SENTINEL"), "{error}");
    }

    let by_the_engine_alone = [
        with("", "cycle", &json!("3651d")),
        with("", "relation_probe_interval", &json!("2m")),
        instance("backoff = { initial = \"1h\", max = \"1m\" }"),
        of("credential = \"fj\"", "credential = \"unknown\""),
    ];
    for text in &by_the_engine_alone {
        assert_eq!(refusals(&validator, text), Vec::<String>::new(), "{text}");
        assert!(Config::parse(text).is_err(), "{text}");
    }
}

/// CLI-3: the schema is published with the guide, and editors take it from there. Set
/// `STRAIT_BLESS=1` to write what the types make now, then review the diff.
#[test]
fn the_published_schema_is_the_engines() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/guide/src/strait.schema.json");
    let generated = format!(
        "{}\n",
        serde_json::to_string_pretty(&config::schema()).unwrap()
    );
    if std::env::var_os("STRAIT_BLESS").is_some() {
        std::fs::write(&path, &generated).unwrap();
    }
    let published = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        published == generated,
        "{} isn't what the configuration's types make: run this test with STRAIT_BLESS=1 and \
         review the diff",
        path.display()
    );
}
