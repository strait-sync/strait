// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The SDK for writing Strait connectors, core connectors and plugins alike (ADR 0011).
//!
//! A connector implements [`Connector`]: it builds requests and reads responses, and the
//! engine sends them through the [`transport::HttpService`] it hands the connector
//! (PROTO-22). A connector never holds a token (PROTO-23).
//!
//! The types here are hand-written for the first tracer; they move into the schema, and
//! become generated, with the schema-first protocol (PROTO-1 to PROTO-3).

mod connector;
pub mod model;
pub mod protocol;
pub mod request;
pub mod transport;

pub use connector::{Connector, ConnectorContext};
