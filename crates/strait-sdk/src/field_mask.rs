// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! A write item's field mask: the fields a write sets, every other left alone on the
//! destination (ENG-26, PROTO-28). A destination connector reads it to build its calls,
//! fingerprints what it wrote over it, and names the fields the destination didn't keep.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

use crate::fingerprint;

/// The fields a copy takes at its create alone, the source's number and date (GL-21, GL-26):
/// no later write sets them, so none is held to them. They are in a create's mask only, and
/// in no written fingerprint.
pub const SET_AT_CREATE: [&str; 2] = ["number", "created_at"];

/// The fields of a write's mask, by their names in the replica object's schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldMask<'a>(&'a [String]);

impl<'a> FieldMask<'a> {
    pub fn new(fields: &'a [String]) -> Self {
        FieldMask(fields)
    }

    /// Whether the write sets `field`.
    pub fn has(self, field: &str) -> bool {
        self.0.iter().any(|masked| masked == field)
    }

    /// The written fingerprint of `value`: its fields in the mask but [`SET_AT_CREATE`], and
    /// nothing else (PROTO-29). A field in the mask with no value counts as null, since the
    /// write cleared it; the mask's order doesn't matter.
    pub fn fingerprint(self, value: &impl Serialize) -> String {
        let value = json(value);
        let fields: BTreeMap<&str, &Value> = self
            .0
            .iter()
            .filter(|field| !SET_AT_CREATE.contains(&field.as_str()))
            .map(|field| (field.as_str(), value.get(field).unwrap_or(&Value::Null)))
            .collect();
        fingerprint::of(&fields)
    }

    /// The fields of the mask whose value the destination didn't store as it was sent, in
    /// the mask's order (FJ-35, ENG-39).
    pub fn differing(self, sent: &impl Serialize, stored: &impl Serialize) -> Vec<String> {
        let (sent, stored) = (json(sent), json(stored));
        self.0
            .iter()
            .filter(|field| sent.get(field.as_str()) != stored.get(field.as_str()))
            .cloned()
            .collect()
    }
}

fn json(value: &impl Serialize) -> Value {
    serde_json::to_value(value).expect("a schema value always serializes")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn mask(fields: &[&str]) -> Vec<String> {
        fields.iter().map(|field| field.to_string()).collect()
    }

    #[test]
    fn a_mask_has_its_fields_only() {
        let fields = mask(&["title", "locked"]);
        let mask = FieldMask::new(&fields);
        assert!(mask.has("title") && mask.has("locked"));
        assert!(!mask.has("body") && !mask.has("lock_reason"));
    }

    #[test]
    fn a_fingerprint_covers_the_fields_in_the_mask_only() {
        let fields = mask(&["title", "locked"]);
        let one = FieldMask::new(&fields)
            .fingerprint(&json!({ "title": "a", "locked": true, "lock_reason": "x" }));
        // A field outside the mask doesn't move it, nor does the mask's order.
        assert_eq!(
            one,
            FieldMask::new(&mask(&["locked", "title"]))
                .fingerprint(&json!({ "title": "a", "locked": true, "lock_reason": "y" }))
        );
        // A field in the mask does, and one in it with no value is cleared, not left out.
        assert_ne!(
            one,
            FieldMask::new(&fields).fingerprint(&json!({ "title": "a", "locked": false }))
        );
        assert_ne!(
            FieldMask::new(&fields).fingerprint(&json!({ "title": "a" })),
            FieldMask::new(&mask(&["title"])).fingerprint(&json!({ "title": "a" }))
        );
    }

    /// GL-21: no later write sets a number or a date, so a fingerprint taken at the create is
    /// the one an update's mask gives.
    #[test]
    fn a_fingerprint_leaves_out_what_only_a_create_sets() {
        let created = json!({ "title": "a", "number": 5, "created_at": "2026-05-01T09:30:00Z" });
        let fields = mask(&["title", "number", "created_at"]);
        assert_eq!(
            FieldMask::new(&fields).fingerprint(&created),
            FieldMask::new(&mask(&["title"])).fingerprint(&json!({ "title": "a" }))
        );
        // They are named still when the destination didn't keep them.
        let stored = json!({ "title": "a", "number": 6, "created_at": "2026-12-23T10:00:00Z" });
        assert_eq!(
            FieldMask::new(&fields).differing(&created, &stored),
            ["number", "created_at"]
        );
    }

    #[test]
    fn the_differing_fields_are_those_of_the_mask_stored_otherwise() {
        let fields = mask(&["title", "body", "locked"]);
        let sent = json!({ "title": "a", "body": "b", "locked": true, "lock_reason": "x" });
        let stored = json!({ "title": "a…", "body": "b", "locked": false, "lock_reason": null });
        assert_eq!(
            FieldMask::new(&fields).differing(&sent, &stored),
            ["title", "locked"]
        );
        assert!(
            FieldMask::new(&mask(&["body"]))
                .differing(&sent, &stored)
                .is_empty()
        );
    }
}
