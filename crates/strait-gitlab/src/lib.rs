// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Strait's GitLab destination connector, a core connector: replicas are projects of one
//! group, on GitLab.com or self-managed.
//!
//! It uses the `gitlab` crate's endpoint layer on the engine's transport, with response
//! structs written by hand and endpoints of its own where the crate has none (GL-1).
//! GitLab's own API description, pinned in the NOTICE, checks both; nothing is generated
//! from it, and none of its text is here (GL-2).
//!
//! It writes repositories, their settings and their refs, issues, comments, labels,
//! milestones, and releases with their assets.

mod assets;
mod attachments;
mod carriers;
mod client;
mod comments;
mod compose;
mod cost;
mod find;
mod instance;
mod issues;
mod keys;
mod labels;
mod listing;
mod milestones;
mod outcome;
mod pages;
mod pins;
mod probe;
mod projects;
mod protections;
mod read;
mod releases;
mod repositories;
mod techniques;
mod uploads;
mod written;

use async_trait::async_trait;
use strait_sdk::batch::Moves;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::protocol::{
    Action, AttachmentHolder, BlobUpload, CandidatesFound, CapabilityDeclaration,
    CapabilityScopeKind, Carriers, CarriersFound, Compose, Composed, CredentialKind, DerivePath,
    DerivedPath, Find, GitRemote, KeysFound, KeysIn, Manifest, Namespace, ObjectPath, Outcome,
    Presentation, Probe, ProbeContainer, ProbeTechniques, ProbedContainer, ProbedTechniques,
    ReadCopy, ReplicaKey, ReplicaObject, RepositoryPath, Role, Side, SurfaceVersions, WriteItem,
    Written,
};
use strait_sdk::techniques::{InUse, KitProofs, NEUTRALISATION};
use strait_sdk::transport::Bucket;
use strait_sdk::{Connector, ConnectorContext};
use url::Url;

use assets::AssetCopies;
use client::Client;
pub use pins::pins;
use probe::Groups;

/// The `kind` of a GitLab instance.
pub const KIND: &str = "gitlab";

/// GitLab's API bucket (GL-5).
pub const API: Bucket = Bucket("api");
/// GitLab's Git and LFS bucket (GL-5).
pub const GIT: Bucket = Bucket("git");
/// GitLab's bucket for attachment and asset uploads (GL-5).
pub const UPLOADS: Bucket = Bucket("uploads");

/// The header GitLab takes a token in, whatever its kind (GL-4).
const TOKEN_HEADER: &str = "PRIVATE-TOKEN";

/// What the GitLab connector declares it can ever do. A personal access token of a dedicated
/// user, one of a group's service account and a group access token are one credential kind:
/// GitLab takes them alike, in one header (GL-4).
pub fn manifest() -> Manifest {
    Manifest {
        id: KIND.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        versions: SurfaceVersions::current(),
        name: Some("GitLab".to_string()),
        roles: vec![Role::Destination],
        credential_kinds: vec![CredentialKind {
            name: "token".to_string(),
            presentation: Presentation::Header {
                name: TOKEN_HEADER.to_string(),
            },
        }],
        buckets: [API, GIT, UPLOADS]
            .map(|bucket| bucket.0.to_string())
            .to_vec(),
        capabilities: capabilities(),
        attachments: Some(AttachmentHolder::Repository),
    }
}

/// The scope each capability the connector names varies at (PROTO-30, ADR 0014): what takes
/// Owner, per group; a replica's settings, per project, those only GitLab takes named each
/// (GL-15), which are the protections it has for one (GL-12); and what depends on the version
/// (SCOPE-11) or on GitLab itself (GL-37), per instance.
fn capabilities() -> Vec<CapabilityDeclaration> {
    let owners = probe::TAKING_OWNER.map(|(name, _)| (name, CapabilityScopeKind::Organization));
    let settings = [
        ("replica_settings", CapabilityScopeKind::Repository),
        (
            "replica_settings.forking_off",
            CapabilityScopeKind::Repository,
        ),
        (
            "replica_settings.protected_branch",
            CapabilityScopeKind::Repository,
        ),
        (
            "replica_settings.issue_tracker",
            CapabilityScopeKind::Repository,
        ),
    ];
    let versions = [
        instance::ASSET_BYTES,
        instance::ATTACHMENTS,
        instance::UPLOAD_DELETE,
        instance::UPLOAD_LIST,
        instance::CLOSED_MILESTONE,
        NEUTRALISATION,
    ]
    .map(|name| (name, CapabilityScopeKind::Instance));
    owners
        .into_iter()
        .chain(settings)
        .chain(versions)
        .map(|(name, scope)| CapabilityDeclaration {
            name: name.to_string(),
            scope,
        })
        .collect()
}

/// The GitLab connector for one instance and credential.
pub struct GitLab {
    client: Client,
    groups: Groups,
    /// What the kit proved of the techniques (NEU-17).
    proven: KitProofs,
}

impl GitLab {
    pub fn new(context: ConnectorContext) -> Self {
        GitLab {
            client: Client::new(&context.url, context.transport),
            groups: Groups::default(),
            proven: techniques::PROVEN,
        }
    }

    /// Writes one item. A `404` on a copy is `not_found` only while the replica answers
    /// (GL-41), one that a create meets after it made the copy included.
    async fn item(&self, item: WriteItem) -> Result<Written, Outcome> {
        let copies = matches!(
            item.object,
            ReplicaObject::Issue(_)
                | ReplicaObject::Comment(_)
                | ReplicaObject::Label(_)
                | ReplicaObject::Milestone(_)
                | ReplicaObject::Release(_)
                | ReplicaObject::Asset(_)
                | ReplicaObject::Attachment(_)
        );
        let replica = item.replica.clone().filter(|_| copies);
        let result = self.write_item(item).await;
        match replica {
            Some(replica) => self.copy_written(result, &replica).await,
            None => result,
        }
    }

    /// The result of a copy's write, a `404` of its own told from its replica's (GL-41).
    async fn copy_written(
        &self,
        result: Result<Written, Outcome>,
        replica: &ReplicaKey,
    ) -> Result<Written, Outcome> {
        match result {
            Err(Outcome::NotFound) => {
                Err(read::not_found_or_no_access(&self.client, replica).await)
            }
            Ok(mut written) if written.unfinished == Some(Outcome::NotFound) => {
                let outcome = read::not_found_or_no_access(&self.client, replica).await;
                written.unfinished = Some(outcome);
                Ok(written)
            }
            result => result,
        }
    }

    async fn write_item(&self, item: WriteItem) -> Result<Written, Outcome> {
        let mask = FieldMask::new(&item.mask);
        match (item.action, item.object, item.replica) {
            (Action::Create, ReplicaObject::Repository(repository), None) => {
                repositories::create(&self.client, &self.groups, repository).await
            }
            (Action::Update, ReplicaObject::Repository(repository), Some(replica)) => {
                repositories::update(&self.client, replica, repository, &item.mask).await
            }
            (Action::Delete, ReplicaObject::Repository(_), Some(replica)) => {
                repositories::delete(&self.client, replica).await
            }
            (Action::Update, ReplicaObject::ReplicaSettings(settings), Some(replica)) => {
                protections::write_settings(&self.client, replica, settings).await
            }
            (Action::Create, ReplicaObject::Issue(issue), Some(replica)) => {
                issues::create(&self.client, replica, issue, mask).await
            }
            (Action::Update, ReplicaObject::Issue(issue), Some(replica)) => {
                issues::update(&self.client, replica, item.copy, issue, mask).await
            }
            (Action::Create, ReplicaObject::Comment(comment), Some(replica)) => {
                comments::create(&self.client, replica, item.parent, comment, mask).await
            }
            (Action::Update, ReplicaObject::Comment(comment), Some(replica)) => {
                comments::update(&self.client, replica, item.copy, comment, mask).await
            }
            (Action::Delete, ReplicaObject::Comment(_), Some(replica)) => {
                comments::delete(&self.client, replica, item.copy).await
            }
            (Action::Create, ReplicaObject::Label(label), Some(replica)) => {
                labels::create(&self.client, replica, label, mask).await
            }
            (Action::Update, ReplicaObject::Label(label), Some(replica)) => {
                labels::update(&self.client, replica, item.copy, label, mask).await
            }
            (Action::Delete, ReplicaObject::Label(_), Some(replica)) => {
                labels::delete(&self.client, replica, item.copy).await
            }
            (Action::Create, ReplicaObject::Milestone(milestone), Some(replica)) => {
                milestones::create(&self.client, replica, milestone, mask).await
            }
            (Action::Update, ReplicaObject::Milestone(milestone), Some(replica)) => {
                milestones::update(&self.client, replica, item.copy, milestone, mask).await
            }
            (Action::Delete, ReplicaObject::Milestone(_), Some(replica)) => {
                milestones::delete(&self.client, replica, item.copy).await
            }
            (Action::Create, ReplicaObject::Release(release), Some(replica)) => {
                releases::create(&self.client, replica, release, mask).await
            }
            (Action::Update, ReplicaObject::Release(release), Some(replica)) => {
                releases::update(&self.client, replica, item.copy, release, mask).await
            }
            (Action::Delete, ReplicaObject::Release(_), Some(replica)) => {
                releases::delete(&self.client, replica, item.copy).await
            }
            (Action::Create, ReplicaObject::Asset(asset), Some(replica)) => {
                assets::create(&self.client, replica, item.parent, asset, mask).await
            }
            (Action::Update, ReplicaObject::Asset(asset), Some(replica)) => {
                let copies = AssetCopies {
                    release: item.parent,
                    asset: item.copy,
                };
                assets::update(&self.client, replica, copies, asset, mask).await
            }
            (Action::Delete, ReplicaObject::Asset(_), Some(replica)) => {
                let copies = AssetCopies {
                    release: item.parent,
                    asset: item.copy,
                };
                assets::delete(&self.client, replica, copies).await
            }
            (Action::Delete, ReplicaObject::Attachment(_), Some(replica)) => {
                attachments::delete(&self.client, replica, item.copy).await
            }
            _ => Err(Outcome::ProtocolError {
                detail: "a write item the GitLab connector doesn't take".into(),
            }),
        }
    }
}

#[async_trait]
impl Connector for GitLab {
    fn manifest(&self) -> Manifest {
        manifest()
    }

    async fn probe(&self, namespace: &Namespace) -> Result<Probe, Outcome> {
        probe::probe(&self.client, &self.groups, namespace).await
    }

    async fn probe_container(&self, arguments: ProbeContainer) -> Result<ProbedContainer, Outcome> {
        probe::container(&self.client, arguments).await
    }

    async fn probe_techniques(
        &self,
        arguments: ProbeTechniques,
    ) -> Result<ProbedTechniques, Outcome> {
        let proofs = techniques::Proofs(&self.client);
        strait_sdk::techniques::probe(&proofs, &self.proven, arguments).await
    }

    async fn read_copy(&self, arguments: ReadCopy) -> Result<ReplicaObject, Outcome> {
        read::copy(&self.client, arguments).await
    }

    /// The issues and merge requests that carry a label or a milestone, in every state (GL-38).
    async fn carriers(&self, arguments: Carriers) -> Result<CarriersFound, Outcome> {
        carriers::list(&self.client, arguments).await
    }

    /// The keys of what a replica holds, native objects among them (GL-44).
    async fn keys_in(&self, arguments: KeysIn) -> Result<KeysFound, Outcome> {
        keys::list(&self.client, arguments).await
    }

    /// What Strait may have written in a group, each marker checked where Strait puts it (GL-43).
    async fn find(&self, arguments: Find) -> Result<CandidatesFound, Outcome> {
        find::find(&self.client, &self.groups, arguments).await
    }

    async fn write(&self, batch: Vec<WriteItem>) -> Vec<Result<Written, Outcome>> {
        let mut results = Vec::with_capacity(batch.len());
        let mut moves = Moves::default();
        for item in batch {
            let result = self.item(moves.follow(item)).await;
            moves.record(&result);
            results.push(result);
        }
        results
    }

    /// Adds an asset to a release's copy: its bytes, which are the engine's, then a link to
    /// them (GL-30, PROTO-24).
    async fn blob_upload(&self, arguments: BlobUpload) -> Result<Written, Outcome> {
        let replica = arguments.replica.clone();
        let result = match arguments.object {
            ReplicaObject::Attachment(_) => attachments::upload(&self.client, arguments).await,
            _ => assets::upload(&self.client, arguments).await,
        };
        self.copy_written(result, &replica).await
    }

    async fn compose(&self, arguments: Compose) -> Result<Vec<Composed>, Outcome> {
        let options = compose::Options {
            techniques: &InUse::proven(&arguments.techniques),
            external_tracker: arguments.external_tracker.unwrap_or(false),
            command_ran: arguments.command_ran.unwrap_or(false),
        };
        let texts = arguments.texts.iter();
        texts.map(|text| compose::compose(text, options)).collect()
    }

    /// The path a source repository takes on GitLab: its name, or one derived by the pinned
    /// rule when GitLab refuses it (GL-18).
    async fn derive_path(&self, arguments: DerivePath) -> Result<DerivedPath, Outcome> {
        let name = repositories::derive_path(&arguments.name)?;
        Ok(DerivedPath { name })
    }

    /// The page of a replica, or of what one holds (CLI-21, ENG-43).
    async fn url_of(&self, object: &ObjectPath) -> Result<Url, Outcome> {
        pages::url_of(&self.client, object)
    }

    /// A replica's Git remote, under its group's full path. GitLab takes a token as the
    /// password of basic auth, under any username.
    async fn git_remote(
        &self,
        repository: &RepositoryPath,
        side: Side,
    ) -> Result<GitRemote, Outcome> {
        if side != Side::Destination {
            return Err(Outcome::refused("the source role"));
        }
        let name = format!("{}.git", repository.name);
        let segments = repository.owner.split('/').chain([name.as_str()]);
        Ok(GitRemote {
            url: self.client.under(segments).to_string(),
            presentation: Presentation::Basic {
                username: "strait".into(),
            },
        })
    }
}

#[cfg(test)]
mod tests;
