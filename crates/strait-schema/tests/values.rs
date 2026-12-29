// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Absent and null read the same for every optional field, and for a list so does empty;
//! the types write each of them as absent, never as null (PROTO-9, ADR 0012).

use serde_json::{Value, json};
use strait_schema::model::Repository;
use strait_schema::protocol::{Detection, Known, Manifest, WriteItem};

fn repository(extra: Value) -> Value {
    let mut value = json!({
        "origin": { "instance": "github", "kind": "repository", "key": "1" },
        "owner": "acme",
        "name": "widgets",
        "visibility": "private",
        "archived": false,
        "template": false,
        "features": { "issues": true, "wiki": false, "projects": false, "discussions": false },
        "object_format": "sha1",
        "created_at": "2024-01-02T03:04:05Z"
    });
    for (key, field) in extra.as_object().unwrap() {
        value[key] = field.clone();
    }
    value
}

fn read<T: serde::de::DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

#[test]
fn a_null_an_absent_field_and_an_empty_list_read_the_same() {
    let absent: Repository = read(repository(json!({})));
    let nulls: Repository = read(repository(json!({
        "default_branch": null,
        "fork_of": null,
        "description": null,
        "homepage": null
    })));
    let empty: Repository = read(repository(json!({ "topics": [] })));
    let null_list: Repository = read(repository(json!({ "topics": null })));
    assert_eq!(nulls, absent);
    assert_eq!(empty, absent);
    assert_eq!(null_list, absent);
    assert_eq!(absent.description, None);
    assert!(absent.topics.is_empty());

    let item = json!({
        "action": "create",
        "object": { "tag": "repository", "data": {
            "namespace": { "kind": "organization", "login": "acme-mirror" }, "name": "widgets", "visibility": "private", "object_format": "sha1"
        } }
    });
    let mut with_null = item.clone();
    with_null["replica"] = Value::Null;
    assert_eq!(read::<WriteItem>(with_null), read::<WriteItem>(item));

    for counts in [json!([]), Value::Null] {
        assert_eq!(
            read::<Known>(json!({ "counts": counts })),
            read::<Known>(json!({}))
        );
    }
    let detection = |repositories: Option<Value>| {
        let mut value = json!({ "namespace_id": 7, "cursor": "opaque" });
        if let Some(repositories) = repositories {
            value["repositories"] = repositories;
        }
        read::<Detection>(value)
    };
    assert_eq!(detection(Some(Value::Null)), detection(None));
    assert_eq!(detection(Some(json!([]))), detection(None));
}

#[test]
fn no_value_is_written_as_absent_never_as_null() {
    let repository: Repository = read(repository(json!({
        "description": null,
        "topics": null
    })));
    let written = serde_json::to_value(&repository).unwrap();
    let written = written.as_object().unwrap();
    for key in [
        "default_branch",
        "fork_of",
        "topics",
        "description",
        "homepage",
    ] {
        assert!(!written.contains_key(key), "{key} is written: {written:?}");
    }
    assert_eq!(serde_json::to_value(Known::default()).unwrap(), json!({}));
    let versions = json!({
        "model": [{ "major": 1, "minor": 0 }],
        "protocol": [{ "major": 1, "minor": 2 }]
    });
    let manifest: Manifest = read(json!({
        "id": "org.example.forge",
        "version": "0.1.0",
        "versions": versions,
        "roles": ["source"],
        "credential_kinds": null,
        "buckets": null
    }));
    assert_eq!(
        serde_json::to_value(&manifest).unwrap(),
        json!({
            "id": "org.example.forge",
            "version": "0.1.0",
            "versions": versions,
            "roles": ["source"]
        })
    );
}

#[test]
fn a_required_list_is_never_null() {
    let manifest = |roles: Value| {
        serde_json::from_value::<Manifest>(json!({
            "id": "github",
            "version": "0.1.0",
            "versions": {
                "model": [{ "major": 1, "minor": 0 }],
                "protocol": [{ "major": 1, "minor": 2 }]
            },
            "roles": roles
        }))
    };
    assert!(manifest(json!(["source"])).is_ok());
    assert!(manifest(Value::Null).is_err());
}
