// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Strait's schema: the canonical model, the connector protocol and the control messages
//! (ADR 0004, ADR 0011, ADR 0012).
//!
//! The JSON Schema files in `schema/` are the contract (PROTO-1). The Rust here is
//! generated from them by `cargo xtask schema`, with typify pinned to an exact version,
//! and checked in (PROTO-3): never edit `generated.rs` or `bundle.json` by hand.
//!
//! Each surface is a module with its own version (PROTO-4): [`model`], [`protocol`] and
//! [`control`].
//!
//! Absent and null read the same for every optional field, and for a list so does empty:
//! nothing may depend on telling them apart (PROTO-9). The schema accepts `null` for an
//! optional list, never for another field, and the types never write `null`: an empty
//! list and a field with no value are written as absent.

#[rustfmt::skip]
mod generated;
mod methods;
mod outcome;
mod values;
mod versions;

pub use generated::{control, model, protocol, round_trip};

/// The schema's files bundled into one document, every reference local to it: what
/// validators load (PROTO-7, PROTO-8).
pub const BUNDLE: &str = include_str!("bundle.json");

/// A surface's semver version (PROTO-4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}
