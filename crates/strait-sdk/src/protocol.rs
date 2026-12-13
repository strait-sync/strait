// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The connector protocol's arguments and results (ADR 0011), generated from the schema
//! (PROTO-1 to PROTO-3).

pub use strait_schema::protocol::*;

/// The reason a destination's lock gives for a replica issue with no `lock_reason`: under
/// the lock protection, and for a source locked with no reason (FJ-22, ADR 0014).
pub const LOCK_SIGNPOST: &str = "Replica: comment on the source";
