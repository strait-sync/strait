// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A sync state to resolve texts against, for the render tests: what the source has and what
//! one destination holds of it, recorded through the store as a sync records it.

use std::sync::Arc;

use bytes::Bytes;
use http::Request;
use jiff::Timestamp;
use strait_sdk::model::Visibility;
use strait_sdk::protocol::{CopyKey, ReplicaKey};
use strait_sdk::transport::{HttpService, TransportError};
use strait_sdk::{Connector, ConnectorContext};
use tower::service_fn;
use tower::util::BoxCloneSyncService;

use super::*;
use crate::store::{CopyRecord, Gap, GapStore, ObjectRecord, Refs};

/// `parse`, `compose` and `url_of` send nothing: a transport that answers nothing proves it.
fn context(instance: &str, url: &str) -> ConnectorContext {
    let offline: HttpService = BoxCloneSyncService::new(service_fn(|_: Request<Bytes>| async {
        Err::<http::Response<Bytes>, _>(TransportError::Unavailable)
    }));
    ConnectorContext {
        instance: instance.into(),
        url: url.parse().unwrap(),
        transport: offline,
    }
}

pub(crate) fn github() -> Arc<dyn Connector> {
    Arc::new(strait_github::GitHub::new(context(
        "github",
        "https://github.com",
    )))
}

pub(crate) fn forgejo() -> Arc<dyn Connector> {
    Arc::new(strait_forgejo::Forgejo::new(context(
        "home",
        "https://forgejo.example",
    )))
}

pub(crate) fn gitlab() -> Arc<dyn Connector> {
    Arc::new(strait_gitlab::GitLab::new(context(
        "lab",
        "https://gitlab.example",
    )))
}

pub(crate) fn origin(kind: ObjectKind, key: &str) -> Origin {
    Origin {
        instance: "github".into(),
        kind,
        key: key.into(),
    }
}

pub(crate) struct State {
    store: Sqlite,
    id: DestinationId,
    _dir: tempfile::TempDir,
}

impl State {
    /// A state that knows nothing.
    pub(crate) fn empty() -> State {
        let dir = tempfile::tempdir().unwrap();
        State {
            store: Sqlite::open(&dir.path().join("state.sqlite")).unwrap(),
            id: DestinationId {
                sync: "main".into(),
                destination: "home".into(),
            },
            _dir: dir,
        }
    }

    /// The source has the repository `name`, whose key is `key`.
    pub(super) fn repository(&mut self, key: &str, name: &str) {
        let repository = origin(ObjectKind::Repository, key);
        let (public, at) = (Visibility::Public, Timestamp::UNIX_EPOCH);
        self.store
            .record_repository(&repository, name, public, at)
            .unwrap();
    }

    /// The repository `key` has a replica at `owner/name`.
    pub(super) fn replica(&mut self, key: &str, owner: &str, name: &str) {
        let replica = replica_key(owner, name);
        self.store
            .record_replica(
                &origin(ObjectKind::Repository, key),
                &self.id,
                "home",
                &replica,
                name,
                Visibility::Private,
                true,
                Timestamp::UNIX_EPOCH,
            )
            .unwrap();
    }

    /// The repository `key` has these refs.
    pub(super) fn refs(&mut self, key: &str, names: &[&str]) {
        let refs: Refs = names
            .iter()
            .map(|name| (name.to_string(), "a5c3785".to_string()))
            .collect();
        let repository = origin(ObjectKind::Repository, key);
        self.store
            .set_source_refs(&repository, &refs, Timestamp::UNIX_EPOCH)
            .unwrap();
    }

    /// The repository has the issue `number`, whose key is `issue`.
    pub(super) fn issue(&mut self, repository: &str, issue: &str, number: u64) {
        let record = ObjectRecord {
            origin: &origin(ObjectKind::Issue, issue),
            repository: &origin(ObjectKind::Repository, repository),
            number: Some(number),
            parent: None,
            created_at: None,
            fingerprint: "f",
            actors: Vec::new(),
        };
        self.store
            .record_object(&record, Timestamp::UNIX_EPOCH)
            .unwrap();
    }

    /// `of` has a copy with `key`, and for an issue `number`.
    pub(super) fn copy(&mut self, of: &Origin, key: &str, number: Option<u64>) {
        let record = CopyRecord {
            instance: "home",
            replica: &replica_key("replicas", "widgets"),
            copy: &CopyKey {
                key: key.into(),
                number,
            },
            written_fingerprint: Some("w"),
            field_mask: "body".into(),
            source_fingerprint: "f",
            rendering_version: 1,
            rejection_stub: false,
            uses: &Uses::default(),
        };
        self.store.record_copy(of, &self.id, &record).unwrap();
    }

    /// The source deleted the issue before any copy of it.
    pub(super) fn deleted(&mut self, issue: &str) {
        let issue = origin(ObjectKind::Issue, issue);
        self.store
            .leave_gap(&issue, &self.id, Gap::Deleted)
            .unwrap();
    }

    /// Resolves the texts of an object of `path`, the repository whose key is 4242.
    pub(crate) fn resolve(
        &self,
        source: &dyn Connector,
        destination: &dyn Connector,
        path: &RepositoryPath,
        texts: Vec<SourceText>,
    ) -> (Vec<Resolved>, Uses) {
        let mut resolver = Resolver {
            store: &self.store,
            source,
            destination,
            id: &self.id,
            repository: &origin(ObjectKind::Repository, "4242"),
            path,
            uses: Uses::default(),
        };
        let resolved = resolver.texts(texts).unwrap();
        (resolved, resolver.uses)
    }
}

fn replica_key(owner: &str, name: &str) -> ReplicaKey {
    ReplicaKey {
        key: format!("{owner}/{name}"),
        path: RepositoryPath {
            owner: owner.into(),
            name: name.into(),
        },
    }
}
