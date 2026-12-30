// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A sync state to resolve texts against, for the render tests: what the source has and what
//! one destination holds of it, recorded through the store as a sync records it.

use std::sync::Arc;

use bytes::Bytes;
use http::Request;
use jiff::Timestamp;
use strait_sdk::model::{Relation, Visibility};
use strait_sdk::protocol::{CopyKey, IssueRelations, RelationEnd, ReplicaKey};
use strait_sdk::transport::{HttpService, TransportError};
use strait_sdk::{Connector, ConnectorContext};
use tower::service_fn;
use tower::util::BoxCloneSyncService;

use super::*;
use crate::git::Git;
use crate::render::ShownRelation;
use crate::replicate::cache_of;
use crate::store::{CopyRecord, ObjectRecord, Place, RelationStore, Tombstone, TombstoneStore};

/// `parse`, `compose` and `url_of` send nothing: a transport that answers nothing proves it.
fn context(instance: &str, url: &str) -> ConnectorContext {
    let offline: HttpService = BoxCloneSyncService::new(service_fn(|_: Request<Bytes>| async {
        Err::<http::Response<Bytes>, _>(TransportError::Unavailable)
    }));
    ConnectorContext {
        instance: instance.into(),
        url: url.parse().unwrap(),
        credential: "test".into(),
        credential_kind: "token".into(),
        engine: Default::default(),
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
    git: Git,
    dir: tempfile::TempDir,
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
            git: Git::new(),
            dir,
        }
    }

    /// The source has the repository `name`, whose key is `key`.
    pub(crate) fn repository(&mut self, key: &str, name: &str) {
        let repository = origin(ObjectKind::Repository, key);
        let (public, at) = (Visibility::Public, Timestamp::UNIX_EPOCH);
        self.store
            .record_repository(&repository, name, public, at)
            .unwrap();
    }

    /// The repository `key` has a replica at `owner/name`.
    pub(crate) fn replica(&mut self, key: &str, owner: &str, name: &str) {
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

    /// The replica of the repository `key` holds these refs, at `tip`.
    pub(super) fn refs(&mut self, key: &str, tip: &str, names: &[&str]) {
        let repository = origin(ObjectKind::Repository, key);
        for name in names {
            self.store
                .record_push(&repository, &self.id, name, Some(tip))
                .unwrap();
        }
    }

    /// The Git cache of the repository `key` holds a commit: its id, always the same.
    pub(super) fn commit(&self, key: &str) -> String {
        let cache = cache_of(self.dir.path(), &origin(ObjectKind::Repository, key));
        std::fs::create_dir_all(&cache).unwrap();
        let script = "git init -q --bare . &&
             git commit-tree -m one $(git hash-object -t tree -w --stdin </dev/null)";
        let committed = std::process::Command::new("sh")
            .args(["-c", script])
            .current_dir(&cache)
            .envs(["AUTHOR", "COMMITTER"].into_iter().flat_map(|who| {
                [
                    (format!("GIT_{who}_NAME"), "ada"),
                    (format!("GIT_{who}_EMAIL"), "ada@example.org"),
                    (format!("GIT_{who}_DATE"), "1780000000 +0000"),
                ]
            }))
            .output()
            .unwrap();
        String::from_utf8(committed.stdout).unwrap().trim().into()
    }

    /// The repository has the issue `number`, whose key is `issue`.
    pub(crate) fn issue(&mut self, repository: &str, issue: &str, number: u64) {
        let issue = origin(ObjectKind::Issue, issue);
        self.object(repository, &issue, Some(number), None);
    }

    /// The repository has a release on `tag`, a full ref name, whose key is `release`.
    pub(super) fn release(&mut self, repository: &str, release: &str, tag: &str) {
        let release = origin(ObjectKind::Release, release);
        self.object(repository, &release, None, Some(tag));
    }

    fn object(&mut self, repository: &str, of: &Origin, number: Option<u64>, tag: Option<&str>) {
        let record = ObjectRecord {
            origin: of,
            repository: &origin(ObjectKind::Repository, repository),
            number,
            parent: None,
            tag,
            created_at: None,
            fingerprint: "f",
            actors: Vec::new(),
        };
        self.store
            .record_object(&record, Timestamp::UNIX_EPOCH)
            .unwrap();
    }

    /// `of` has a copy with `key`, and for an issue `number`.
    pub(crate) fn copy(&mut self, of: &Origin, key: &str, number: Option<u64>) {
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
            header_alone: false,
            closed: None,
            uses: &Uses::default(),
        };
        self.store.record_copy(of, &self.id, &record).unwrap();
    }

    /// The source deleted the issue.
    pub(crate) fn deleted(&mut self, issue: &str) {
        self.tombstone(issue, &Tombstone::Deleted);
    }

    /// The source transferred the issue: it is `successor` now, `number` of the repository
    /// `key`, at `acme/<name>`.
    pub(crate) fn moved(
        &mut self,
        issue: &str,
        successor: &str,
        (key, name, number): (&str, &str, u64),
    ) {
        let place = Place {
            repository: origin(ObjectKind::Repository, key),
            path: RepositoryPath {
                owner: "acme".into(),
                name: name.into(),
            },
            number,
        };
        let successor = origin(ObjectKind::Issue, successor);
        self.tombstone(issue, &Tombstone::Moved(successor, place));
    }

    fn tombstone(&mut self, issue: &str, tombstone: &Tombstone) {
        let issue = origin(ObjectKind::Issue, issue);
        let recorded = self
            .store
            .record_tombstone(&issue, tombstone, Timestamp::UNIX_EPOCH);
        assert!(recorded.unwrap());
    }

    /// `issue` was read with `relations`, and where the issues at their other ends are.
    pub(crate) fn relations(&mut self, issue: &str, relations: &[Relation], ends: &[RelationEnd]) {
        let read = IssueRelations {
            issue: origin(ObjectKind::Issue, issue),
            relations: relations.to_vec(),
            ends: ends.to_vec(),
        };
        self.store.record_relations(&self.id.sync, &read).unwrap();
    }

    /// The relations an issue of `path`, the repository whose key is 4242, shows.
    pub(crate) async fn shown(
        &self,
        source: &dyn Connector,
        destination: &dyn Connector,
        path: &RepositoryPath,
        issue: &Origin,
    ) -> (Vec<ShownRelation>, Uses) {
        let repository = origin(ObjectKind::Repository, "4242");
        let mut resolver = self.resolver(source, destination, issue, (&repository, path));
        let relations = resolver.relations(issue).await.unwrap();
        (relations, resolver.uses)
    }

    fn resolver<'a>(
        &'a self,
        source: &'a dyn Connector,
        destination: &'a dyn Connector,
        object: &'a Origin,
        (repository, path): (&'a Origin, &'a RepositoryPath),
    ) -> Resolver<'a> {
        Resolver {
            store: &self.store,
            git: &self.git,
            cache_root: self.dir.path(),
            source,
            destination,
            id: &self.id,
            object,
            waiting: Default::default(),
            repository,
            path,
            uses: Uses::default(),
        }
    }

    /// Resolves the texts of an object of `path`, the repository whose key is 4242.
    pub(crate) async fn resolve(
        &self,
        source: &dyn Connector,
        destination: &dyn Connector,
        path: &RepositoryPath,
        texts: Vec<SourceText>,
    ) -> (Vec<Resolved>, Uses) {
        let repository = origin(ObjectKind::Repository, "4242");
        // An object the state doesn't know, and which nothing here depends on.
        let object = origin(ObjectKind::Issue, "embedding");
        let mut resolver = self.resolver(source, destination, &object, (&repository, path));
        let parsed = parse(source, path, texts).await.unwrap();
        let resolved = resolver.texts(parsed).await.unwrap();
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
