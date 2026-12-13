// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Fingerprints: a hash that stands for a value in the sync state, which never holds the
//! value's text (ADR 0006, ST-5).

use serde::Serialize;
use sha2::{Digest, Sha256};

/// The fingerprint of a value: SHA-256 over its JSON, in lowercase hex. The JSON of a
/// generated type is canonical, its fields in schema order, so equal values hash equal.
/// A source fingerprint is taken with times truncated to seconds, which the caller does
/// (ENG-17); a written one over the fields of its mask the destination connector
/// normalised, which [`FieldMask::fingerprint`](crate::field_mask::FieldMask::fingerprint)
/// takes (ST-6).
pub fn of(value: &impl Serialize) -> String {
    let json = serde_json::to_vec(value).expect("a schema value always serializes");
    let digest = Sha256::digest(&json);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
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
}
