// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What a run is of: a connector started for an instance, with each credential the cases need,
//! and what the instance was set up with (KIT-6 to KIT-11).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use strait_sdk::Connector;
use strait_sdk::pins::Pins;
use strait_sdk::protocol::{BlobUpload, Namespace, Outcome, Probe, ReplicaKey, WriteItem, Written};

use crate::stage::Stage;
use crate::traffic::Traffic;

/// One instance, and the connector under test for it.
pub struct Subject {
    /// What the connector's code pins (KIT-3).
    pub pins: Pins,
    /// Whether the instance is a source, a destination or both to the kit.
    pub source: bool,
    pub destination: bool,
    /// The connector with the credential most cases use: one that owns `namespace`.
    pub main: Party,
    /// The kit's own organization or group. Every repository of the kit is made in it, but
    /// where a case says otherwise.
    pub namespace: Namespace,
    /// Another namespace of the kit's, which a repository may be transferred to.
    pub second: Option<Namespace>,
    /// The login of the scratch namespace, outside every destination.
    pub scratch: Option<String>,
    /// The connector with each other credential.
    pub others: Vec<Party>,
    /// The kit's user, whose personal namespace is a source or a destination too.
    pub personal: Option<Personal>,
    /// A private repository none of the credentials can read, by the key and the path it has.
    pub unreadable: Option<ReplicaKey>,
    pub stage: Arc<dyn Stage>,
}

/// The personal namespace of the kit's user.
pub struct Personal {
    /// The connector with that user's own credential.
    pub party: Party,
    /// The connector with each other credential of theirs.
    pub others: Vec<Party>,
    pub namespace: Namespace,
    /// How many repositories the instance lets the user create.
    pub limit: Option<usize>,
}

/// The connector with one credential.
pub struct Party {
    pub connector: Arc<dyn Connector>,
    pub traffic: Traffic,
    /// The role its account has in the subject's namespace, as the instance was set up and as
    /// a probe names it.
    pub role: Option<&'static str>,
    /// Whether the credential was given an expiry.
    pub expires: bool,
    scope_missing: AtomicBool,
}

impl Party {
    /// `connector`, started with a transport `traffic` records.
    pub fn new(connector: Arc<dyn Connector>, traffic: Traffic) -> Party {
        Party {
            connector,
            traffic,
            role: None,
            expires: false,
            scope_missing: AtomicBool::new(false),
        }
    }

    pub fn with_role(mut self, role: &'static str) -> Party {
        self.role = Some(role);
        self
    }

    pub fn expiring(mut self) -> Party {
        self.expires = true;
        self
    }

    pub(crate) async fn probe(&self, namespace: &Namespace) -> Result<Probe, Outcome> {
        self.watched(self.connector.probe(namespace).await)
    }

    /// Writes a batch, one result an item.
    pub(crate) async fn write(&self, batch: Vec<WriteItem>) -> Vec<Result<Written, Outcome>> {
        let results = self.connector.write(batch).await;
        results.into_iter().map(|one| self.watched(one)).collect()
    }

    pub(crate) async fn upload(&self, upload: BlobUpload) -> Result<Written, Outcome> {
        self.watched(self.connector.blob_upload(upload).await)
    }

    /// Whether the forge ever refused this credential for a scope it lacks.
    pub(crate) fn scope_missing(&self) -> bool {
        self.scope_missing.load(Ordering::Relaxed)
    }

    fn watched<T>(&self, result: Result<T, Outcome>) -> Result<T, Outcome> {
        if let Err(Outcome::Refused { token_scopes, .. }) = &result
            && !token_scopes.is_empty()
        {
            self.scope_missing.store(true, Ordering::Relaxed);
        }
        result
    }
}
