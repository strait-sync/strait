// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Absent and null read the same for every optional field, and absent and empty for every
//! list; the types write each of them as absent (PROTO-9, ADR 0012).

use serde_json::{Value, json};
use strait_schema::model::Repository;
use strait_schema::protocol::{Known, WriteItem};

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
    assert_eq!(nulls, absent);
    assert_eq!(empty, absent);
    assert_eq!(absent.description, None);
    assert!(absent.topics.is_empty());

    let item = json!({
        "action": "create",
        "object": { "tag": "repository", "data": {
            "organization": "acme-mirror", "name": "widgets", "private": true, "object_format": "sha1"
        } }
    });
    let mut with_null = item.clone();
    with_null["replica"] = Value::Null;
    assert_eq!(read::<WriteItem>(with_null), read::<WriteItem>(item));

    assert_eq!(
        read::<Known>(json!({ "counts": [] })),
        read::<Known>(json!({}))
    );
}

#[test]
fn no_value_is_written_as_absent() {
    let repository: Repository = read(repository(json!({
        "description": null,
        "topics": []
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
}
