// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The SDK for writing Strait connectors, core connectors and plugins alike (ADR 0011).
//!
//! A connector implements [`Connector`]: it builds requests and reads responses, and the
//! engine sends them through the [`transport::HttpService`] it hands the connector
//! (PROTO-22). A connector never holds a token (PROTO-23).
//!
//! The model and protocol types are generated from the schema in `strait-schema`
//! (PROTO-1 to PROTO-3) and re-exported here.

pub mod batch;
pub mod blob;
mod connector;
pub mod date;
pub mod dialect;
pub mod emoji;
pub mod field_mask;
pub mod fingerprint;
pub mod marker;
pub mod model;
pub mod pins;
pub mod protocol;
pub mod request;
pub mod techniques;
#[cfg(feature = "testing")]
pub mod testing;
pub mod transport;
pub mod wire;

pub use connector::{Connector, ConnectorContext};
