// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! A connector over the wire (PROTO-6, PROTO-21): the harness that serves one and the client
//! that calls it, over an in-memory stream, and a client facing a peer that sends the lines a
//! test gives it.

mod answers;
mod control;
mod forge;
mod framing;
mod handshake;
mod harness;
mod support;
