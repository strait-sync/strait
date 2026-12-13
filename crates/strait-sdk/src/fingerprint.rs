// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Fingerprints: a hash that stands for a value in the sync state, which never holds the
//! value's text (ADR 0006, ST-5).

use std::collections::BTreeMap;

use serde::Serialize;
use sha2::{Digest, Sha256};

/// The fingerprint of a value: SHA-256 over its JSON, in lowercase hex. The JSON of a
/// generated type is canonical, its fields in schema order, so equal values hash equal.
/// A source fingerprint is taken with times truncated to seconds, which the caller does
/// (ENG-17); a written one over the fields the destination connector normalised (ST-6).
pub fn of(value: &impl Serialize) -> String {
    let json = serde_json::to_vec(value).expect("a schema value always serializes");
    let digest = Sha256::digest(&json);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The fingerprint of an object's fields in a write's mask, and of nothing else: a written
/// fingerprint covers the fields the write set (PROTO-29). A field in the mask with no value
/// counts as null, since the write cleared it; the mask's order doesn't matter.
pub fn of_fields(value: &impl Serialize, mask: &[String]) -> String {
    let value = serde_json::to_value(value).expect("a schema value always serializes");
    let fields: BTreeMap<&str, &serde_json::Value> = mask
        .iter()
        .map(|field| {
            (
                field.as_str(),
                value.get(field).unwrap_or(&serde_json::Value::Null),
            )
        })
        .collect();
    of(&fields)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn equal_values_hash_equal_and_any_change_moves_the_hash() {
        let one = super::of(&json!({ "title": "a", "state": "open" }));
        assert_eq!(one, super::of(&json!({ "title": "a", "state": "open" })));
        assert_ne!(one, super::of(&json!({ "title": "a", "state": "closed" })));
        assert_eq!(one.len(), 64);
        assert!(one.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }

    #[test]
    fn a_masked_fingerprint_covers_the_fields_in_the_mask_only() {
        let mask = ["title".to_string(), "locked".to_string()];
        let one = super::of_fields(
            &json!({ "title": "a", "locked": true, "lock_reason": "x" }),
            &mask,
        );
        // A field outside the mask doesn't move it, nor does the mask's order.
        assert_eq!(
            one,
            super::of_fields(
                &json!({ "title": "a", "locked": true, "lock_reason": "y" }),
                &["locked".to_string(), "title".to_string()],
            )
        );
        // A field in the mask does, and one in it with no value is cleared, not left out.
        assert_ne!(
            one,
            super::of_fields(&json!({ "title": "a", "locked": false }), &mask)
        );
        assert_ne!(
            super::of_fields(&json!({ "title": "a" }), &mask),
            super::of_fields(&json!({ "title": "a" }), &["title".to_string()])
        );
    }
}
