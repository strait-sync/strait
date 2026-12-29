// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Connectors over the wire (ADR 0011, ADR 0012): JSON-RPC 2.0, one message to a line, over a
//! connector's standard input and output.
//!
//! [`serve`] runs a [`crate::Connector`] behind the protocol: a Rust plugin's `main` is that
//! one call. The `client` feature adds the engine's end, `Session`, whose connectors implement
//! the same trait: every message is validated there, whatever the connector is written in.
//!
//! The method names are the operations' ([`crate::protocol::Call::METHODS`]), and the
//! connector calls back with [`HTTP_REQUEST`] for each request to the forge, and
//! [`HTTP_COST`] for what an answer says about its cost. `unavailable` never crosses: a
//! request the forge left unanswered is `unanswered`, and the engine, which sent it, assigns
//! the outcome (PROTO-25).

#[cfg(feature = "client")]
mod client;
#[cfg(feature = "client")]
mod contract;
#[cfg(feature = "client")]
pub mod control;
mod http;
mod message;
mod serve;
#[cfg(feature = "client")]
mod versions;

#[cfg(feature = "client")]
pub use client::{ConnectError, Session};
pub use message::Crash;
pub use serve::serve;
#[cfg(feature = "client")]
pub use versions::{Agreed, Deprecation, Settled, Surface};

/// The method either end of a stream opens it with (PROTO-11).
pub(crate) const HANDSHAKE: &str = "handshake";
/// The method the connector sends a request to the forge with (PROTO-22).
pub const HTTP_REQUEST: &str = "http.request";
/// The notification that reports what an answer says about its cost (PROTO-22).
pub const HTTP_COST: &str = "http.cost";
