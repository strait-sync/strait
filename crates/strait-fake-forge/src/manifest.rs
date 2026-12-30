// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What the connector declares it can ever do, for each of the two flavours of the fake forge.

use strait_sdk::protocol::{
    AttachmentHolder, CapabilityDeclaration, CapabilityScopeKind, CredentialKind, Manifest,
    Presentation, Role, SurfaceVersions,
};
use strait_sdk::techniques::NEUTRALISATION;

#[cfg(doc)]
use crate::FakeForge;
use crate::{API, GIT, KIND};

/// What the example connector declares it can ever do: both roles, one credential kind, a
/// token in the `Authorization` header, and two buckets, its API's and Git's.
pub fn manifest() -> Manifest {
    Manifest {
        id: KIND.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        versions: SurfaceVersions::current(),
        name: Some("Fake Forge".to_string()),
        roles: vec![Role::Source, Role::Destination],
        credential_kinds: vec![CredentialKind {
            name: "token".to_string(),
            presentation: Presentation::Bearer,
        }],
        buckets: vec![API.0.to_string(), GIT.0.to_string()],
        capabilities: [
            (VISIBILITY, CapabilityScopeKind::Instance),
            (DELETE, CapabilityScopeKind::Organization),
            (SETTINGS, CapabilityScopeKind::Repository),
            (ARCHIVING, CapabilityScopeKind::Repository),
            (MILESTONE, CapabilityScopeKind::Repository),
        ]
        .into_iter()
        .map(|(name, scope)| CapabilityDeclaration {
            name: name.to_string(),
            scope,
        })
        .collect(),
        attachments: Some(AttachmentHolder::Object),
    }
}

/// What the connector declares for a forge that takes an issue's number and an object's date
/// from an owner of the organization alone, links the source's issues as a replica's tracker
/// and may take a release's assets as links alone, as GitLab does (see [`FakeForge::numbering`]).
pub fn numbering_manifest() -> Manifest {
    let mut manifest = manifest();
    let named = FROM_OWNERS.map(|name| CapabilityDeclaration {
        name: name.to_string(),
        scope: CapabilityScopeKind::Organization,
    });
    manifest.capabilities.extend(named);
    manifest.capabilities.push(CapabilityDeclaration {
        name: ISSUE_TRACKER.to_string(),
        scope: CapabilityScopeKind::Repository,
    });
    manifest.capabilities.push(CapabilityDeclaration {
        name: ASSET_BYTES.to_string(),
        scope: CapabilityScopeKind::Instance,
    });
    manifest.capabilities.push(CapabilityDeclaration {
        name: ATTACHMENTS.to_string(),
        scope: CapabilityScopeKind::Instance,
    });
    manifest.capabilities.push(CapabilityDeclaration {
        name: CLOSED_MILESTONE.to_string(),
        scope: CapabilityScopeKind::Instance,
    });
    manifest.capabilities.push(CapabilityDeclaration {
        name: NEUTRALISATION.to_string(),
        scope: CapabilityScopeKind::Instance,
    });
    manifest.attachments = Some(AttachmentHolder::Repository);
    manifest
}

/// The capabilities the connector names, each with the scope it varies at (PROTO-30):
/// widening for the instance, deletion by the account's role in an organization, a
/// replica's settings and archiving by `admin` on it, and an issue's milestone, which a
/// repository may drop.
pub(crate) const VISIBILITY: &str = "repository.visibility";
pub(crate) const DELETE: &str = "repository.delete";
pub(crate) const SETTINGS: &str = "replica_settings";
pub(crate) const ARCHIVING: &str = "repository.archived";
const MILESTONE: &str = "issue.milestone";
/// What [`numbering_manifest`] adds: what a copy takes at its create from an owner alone.
pub(crate) const FROM_OWNERS: [&str; 3] =
    ["issue.number", "issue.created_at", "comment.created_at"];
/// And a replica's external tracker, which it declares so that `compose` is told of one: the
/// forge holds none.
const ISSUE_TRACKER: &str = "replica_settings.issue_tracker";
/// And the bytes of a release's assets, which such a forge may take as links alone.
pub(crate) const ASSET_BYTES: &str = "asset.bytes";
/// And the attachments of bodies, which its repository holds, and which such a forge may not
/// take.
pub(crate) const ATTACHMENTS: &str = "attachment";
/// And a closed milestone put on an issue, which such a forge may ignore.
pub(crate) const CLOSED_MILESTONE: &str = "issue.closed_milestone";
