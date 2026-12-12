// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The connector protocol's arguments and results (ADR 0011).

use std::collections::BTreeMap;
use std::time::Duration;

use jiff::Timestamp;
use url::Url;

use crate::model::{ObjectFormat, ObjectKind, Repository};

/// A connector's role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Source,
    Destination,
}

/// How the engine presents a credential, from a closed set (PROTO-23). The connector
/// declares it; the engine fills in the secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Presentation {
    /// `Authorization: Bearer <token>`.
    Bearer,
    /// Basic auth with a fixed username and the token as the password.
    Basic { username: String },
}

/// One credential kind a connector accepts, and how its API requests present it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialKind {
    /// The `kind` of a `[credentials.<key>]` table.
    pub name: &'static str,
    pub presentation: Presentation,
}

/// What a connector declares it can ever do (PROTO-30). Static.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    /// The `kind` of the instances it serves.
    pub id: &'static str,
    pub roles: Vec<Role>,
    pub credential_kinds: Vec<CredentialKind>,
    /// The budget buckets its requests name.
    pub buckets: Vec<&'static str>,
}

impl Manifest {
    /// The credential kind with this name, if the connector accepts it.
    pub fn credential_kind(&self, name: &str) -> Option<&CredentialKind> {
        self.credential_kinds.iter().find(|kind| kind.name == name)
    }
}

/// A source connector's cursor: an opaque, versioned blob that only the connector reads.
/// The engine stores it and passes it back (ST-14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor(pub Vec<u8>);

/// What the engine knows of an organization, passed into `detect`, since a connector
/// never reads the sync state (ENG-16).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Known {
    /// Object counts per repository key and kind.
    pub counts: BTreeMap<String, BTreeMap<ObjectKind, u64>>,
}

/// What `detect` found in one organization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    /// Every repository the sweep read, with its snapshot.
    pub repositories: Vec<Swept>,
    /// The cursor to pass to the next `detect`, once the engine has recorded what this one
    /// reported.
    pub cursor: Cursor,
}

/// One repository as the sweep saw it, with the facts outside the model the engine needs
/// (GH-12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Swept {
    pub repository: Repository,
    pub pushed_at: Option<Timestamp>,
    /// Whether the repository's refs may have moved since the cursor: a moved `pushedAt`,
    /// or a repository the cursor doesn't know (GH-17, GIT-6).
    pub refs_moved: bool,
}

/// The side of a sync a repository is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Source,
    Destination,
}

/// A repository by its path on its forge, for Git remotes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryPath {
    pub owner: String,
    pub name: String,
}

/// A Git remote and how to present the credential to it (GIT-3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRemote {
    pub url: Url,
    pub presentation: Presentation,
}

/// What a write does to its object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Create,
    Update,
}

/// A replica repository, as Strait creates it (FJ-14, GIT-25).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplicaRepository {
    /// The destination organization.
    pub organization: String,
    pub name: String,
    pub private: bool,
    pub object_format: ObjectFormat,
    pub default_branch: Option<String>,
}

/// Replica administration, computed by the engine from policy (ENG-67). The connector
/// picks the calls that reach it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplicaSettings {
    /// CI, Pages, packages, the container registry, the wiki and merge or pull requests
    /// turned off.
    pub features_off: bool,
    /// The source's URL, written where the destination shows a link (the website field).
    pub signpost: Option<Url>,
}

/// A replica object: what the engine writes to one destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplicaObject {
    Repository(ReplicaRepository),
    ReplicaSettings(ReplicaSettings),
}

/// A replica already on the destination, by its native key and its path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplicaKey {
    pub key: String,
    pub path: RepositoryPath,
}

/// One item of a write batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteItem {
    pub action: Action,
    /// The replica the item writes to; `None` only for a repository create.
    pub replica: Option<ReplicaKey>,
    pub object: ReplicaObject,
}

/// What a successful write item returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub key: ReplicaKey,
}

/// The closed set of outcomes a read, a write item or a find returns instead of a result
/// (PROTO-27). None of them carries a forge's text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Outcome {
    #[error("not found")]
    NotFound,
    #[error("no access")]
    NoAccess,
    #[error("moved")]
    Moved,
    #[error("deleted")]
    Deleted,
    #[error("incomplete: {reason}")]
    Incomplete { reason: String },
    #[error("validation failed{}", field.as_deref().map(|f| format!(" on {f}")).unwrap_or_default())]
    Validation { field: Option<String> },
    #[error("rate limited")]
    RateLimited { retry_after: Option<Duration> },
    #[error("cursor unusable")]
    CursorUnusable,
    #[error("path taken")]
    PathTaken,
    /// The role the account lacks, or an operation outside the connector's roles.
    #[error("refused: {lacking} lacking")]
    Refused { lacking: String },
    /// A forge response the connector can't read (PROTO-36). The engine records it as
    /// `unavailable`.
    #[error("unreadable response: {0}")]
    UnreadableResponse(Unreadable),
    /// Only the engine assigns it: a protocol message the types can't read. Never a forge
    /// response (PROTO-36).
    #[error("protocol error: {detail}")]
    ProtocolError { detail: String },
    /// Only the engine assigns it: a `5xx`, a timeout or a network error.
    #[error("unavailable")]
    Unavailable,
}

/// What a connector couldn't read in a forge's response, typed so that it can't carry the
/// forge's text (PROTO-36, ADR 0016).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unreadable {
    /// The body doesn't decode into the forge's types; where decoding stopped.
    #[error("the body doesn't decode (line {line}, column {column})")]
    Body { line: usize, column: usize },
    /// The body couldn't be read whole.
    #[error("the body couldn't be read whole")]
    Truncated,
    /// A field the connector needs is missing.
    #[error("the field {field} is missing")]
    MissingField { field: &'static str },
    /// A status the connector gives no meaning.
    #[error("the status {status} means nothing to the connector")]
    Status { status: u16 },
}
