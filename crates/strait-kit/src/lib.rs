// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The conformance kit for Strait connectors (KIT-1): one suite that drives a connector only
//! through the protocol's operations, in process or over the wire, against a live forge.
//!
//! It runs live because no forge's description of its API can be trusted. A connector pins the
//! facts it relies on in its own code ([`Pins`](strait_sdk::pins::Pins)), and each case asserts
//! that the instance still answers so (KIT-3).
//!
//! To run it on a connector of your own:
//!
//! 1. Write a [`Stage`] for your forge: what a person does there and no connector does.
//! 2. Start the connector with a transport that a [`Traffic`] records, once per credential, as
//!    a [`Party`] each.
//! 3. Describe the instance as a [`Subject`], and [`run`] the kit on it.
//!
//! The run makes repositories in the namespaces the subject names, under names that start with
//! [`PREFIX`], and deletes every repository so named there, whoever left it, and no other. In the
//! scratch namespace, it deletes every issue of `strait-scratch` too, where connectors prove their
//! techniques. Give it namespaces of its own all the same (KIT-16).
//!
//! The [`Report`] is made for a public log (KIT-5), and what it records of the techniques
//! becomes the [`Table`](table::Table) a connector ships (KIT-4).
//!
//! The kit's own tests run it on the example connector, `strait-fake-forge`, with no network
//! (KIT-2): `tests/kit/fake.rs` is the shortest account of all of the above.

mod cases;
mod report;
mod run;
mod stage;
mod subject;
pub mod table;
mod traffic;

pub use cases::CaseId;
pub use report::{
    Announced, CaseReport, CaseResult, Fact, Flaw, Part, Proof, Reason, Recorded, Report, Verdict,
};
pub use run::{PREFIX, names_a_run, run};
pub use stage::{
    Change, Fetched, KnownAccount, Made, Page, Push, Runs, Stage, StageError, Staged, Tag, shown,
};
pub use subject::{Party, Personal, Subject};
pub use traffic::{Exchange, Traffic};
