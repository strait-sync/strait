// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! The fake forge's REST API: its routes and the JSON each one takes and answers. A real
//! forge's API is its own; this one is small on purpose, so the connector shows the
//! protocol and not a forge's quirks.
//!
//! Every API request carries `Authorization: Bearer <token>`, and Git over HTTP takes the
//! token as the password of basic auth, under any username. Every answer carries `Date`,
//! the forge's time when the request arrived, which the connector's cursors keep in place
//! of the local clock. A repository the token lost answers `401` on every route under
//! `/api/repositories/{owner}/{name}`: unlike Forgejo, the fake forge tells lost access
//! from a missing object.
//!
//! | Route | Answers |
//! |---|---|
//! | `GET /api/account` | the token's [`Account`] |
//! | `GET /api/limits` | the forge's [`Limits`], and its version |
//! | `GET /api/fields` | the [`Fields`] it serves of each object it holds |
//! | `GET /api/namespaces/{login}` | the [`Namespace`] answering to `login`, or `404` |
//! | `GET /api/namespaces/{login}/role` | the token's account's [`Role`] there, or `404` |
//! | `GET /api/namespaces/{login}/repositories` | [`Repositories`]: those it owns |
//! | `POST /api/namespaces/{login}/repositories` | [`CreateRepository`] → `201` [`Repository`], `409` path taken, `403` another user's namespace, an organization whose [`Role`] doesn't let the account create, or the namespace full with a [`Refusal`] naming [`NAMESPACE_FULL`], `422` a name it refuses or an object format it can't create |
//! | `GET /api/namespaces/{login}/search?kind=…&updated_since=…&text=…` | [`Found`]: the issues, the comments or the releases its repositories hold, updated since then, whose body holds the text |
//! | `GET /api/repository-ids/{id}` | the [`Repository`] with that id, wherever its path is now, or `404` |
//! | `GET /api/repositories/{owner}/{name}` | the [`Repository`], or `404` |
//! | `GET /api/repositories/{owner}/{name}/permissions` | [`Access`]: the repository's id, whether its tracker is on, and the token's account's [`Permissions`] there; or `404` |
//! | `GET /api/repositories/{owner}/{name}/commit?ref=…` | the [`Commit`] that ref points at, or `404` |
//! | `PATCH /api/repositories/{owner}/{name}` | [`EditRepository`] → `200` [`Repository`]; a website longer than [`WEBSITE_LIMIT`] and a topic [`valid_topic`] refuses are dropped; `409` a name another repository holds, `422` a name it refuses, a default branch the repository doesn't hold, or any change but its unarchiving to an archived repository |
//! | `GET /api/repositories/{owner}/{name}/issues?since=…&page=…` | an [`IssuePage`]: the issues updated at or after `since`, oldest update first, a page at a time |
//! | `POST /api/repositories/{owner}/{name}/issues` | [`CreateIssue`] → `201` [`Issue`], by the token's account |
//! | `GET /api/repositories/{owner}/{name}/issues/{number}` | the [`Issue`], or `404` |
//! | `PATCH /api/repositories/{owner}/{name}/issues/{number}` | [`EditIssue`] → `200` [`Issue`] |
//! | `GET /api/repositories/{owner}/{name}/rendered?text=…` | the [`Rendered`] text, as the repository would show it, or `404` where a test has the forge serve none |
//! | `GET /api/repositories/{owner}/{name}/issues/{number}/rendered` | the [`RenderedIssue`], as its page shows it, or `404` |
//! | `PUT /api/repositories/{owner}/{name}/issues/{number}/lock` | [`Lock`] → `204`; `422` with no reason, as Forgejo answers |
//! | `DELETE /api/repositories/{owner}/{name}/issues/{number}/lock` | `204`: the issue unlocked |
//! | `GET /api/repositories/{owner}/{name}/keys?kind=…` | the [`Key`] of every object of a kind it holds, by id |
//! | `GET /api/repositories/{owner}/{name}/issues/{number}/comments` | the issue's [`Comment`]s, oldest first |
//! | `POST /api/repositories/{owner}/{name}/issues/{number}/comments` | [`CreateComment`] → `201` [`Comment`], by the token's account |
//! | `GET /api/repositories/{owner}/{name}/comments/{id}` | the [`Comment`], or `404` |
//! | `PATCH /api/repositories/{owner}/{name}/comments/{id}` | [`EditComment`] → `200` [`Comment`] |
//! | `GET /api/repositories/{owner}/{name}/labels` | every [`Label`], by id |
//! | `POST /api/repositories/{owner}/{name}/labels` | [`CreateLabel`] → `201` [`Label`] |
//! | `GET /api/repositories/{owner}/{name}/labels/{id}` | the [`Label`], or `404` |
//! | `PATCH /api/repositories/{owner}/{name}/labels/{id}` | [`EditLabel`] → `200` [`Label`] |
//! | `GET /api/repositories/{owner}/{name}/milestones` | every [`Milestone`], by number |
//! | `POST /api/repositories/{owner}/{name}/milestones` | [`CreateMilestone`] → `201` [`Milestone`] |
//! | `GET /api/repositories/{owner}/{name}/milestones/{id}` | the [`Milestone`], or `404` |
//! | `PATCH /api/repositories/{owner}/{name}/milestones/{id}` | [`EditMilestone`] → `200` [`Milestone`]; a milestone closed takes the forge's time as its `closed_at`, as on Forgejo |
//! | `GET /api/repositories/{owner}/{name}/releases` | every [`Release`] with its assets, newest first; drafts to an account with `push` alone, as on GitHub |
//! | `POST /api/repositories/{owner}/{name}/releases` | [`CreateRelease`] → `201` [`Release`], by the token's account; `409` a tag another release has, `422` a tag the repository doesn't hold, or with a [`Refusal`] naming [`TITLE_TOO_LONG`] a name over [`Limits::title`] |
//! | `GET /api/repositories/{owner}/{name}/releases/{id}` | the [`Release`], or `404` |
//! | `PATCH /api/repositories/{owner}/{name}/releases/{id}` | [`EditRelease`] → `200` [`Release`]; `422` as at a create for a name too long |
//! | `DELETE /api/repositories/{owner}/{name}/releases/{id}` | `204`: the release deleted with its assets, its tag kept |
//! | `POST /api/repositories/{owner}/{name}/releases/{id}/assets?name=…&label=…` | the asset's bytes, or `url=…` and none → `201` [`Asset`]; `413` over [`Limits::asset_size`], `409` a name another asset of the release has, `422` with a [`Refusal`] naming [`ASSET_TYPE`] a type it refuses, or bytes to a forge that takes links alone |
//! | `GET /api/repositories/{owner}/{name}/releases/{id}/assets/{asset}` | the [`Asset`], or `404` |
//! | `PATCH /api/repositories/{owner}/{name}/releases/{id}/assets/{asset}` | [`EditAsset`] → `200` [`Asset`] |
//! | `DELETE /api/repositories/{owner}/{name}/releases/{id}/assets/{asset}` | `204` |
//! | `GET /api/repositories/{owner}/{name}/assets/{asset}` | `302` to the asset's bytes on the storage, another origin, at a signed URL: a request there that carries an `Authorization` is `400`, as S3 answers one |
//! | `POST /api/repositories/{owner}/{name}/attachments?name=…`, or under `…/issues/{number}/` or `…/comments/{id}/`, whose list then holds it | the file's bytes → `201` [`Attachment`]; `413` over [`Limits::attachment_size`], `422` with a [`Refusal`] naming [`ATTACHMENT_TYPE`] a type it refuses, or any file to a forge that takes none |
//! | `GET` on the same three | the [`Attachment`]s it holds, oldest first; a repository's own to an owner of its namespace alone, `403` to another account |
//! | `GET /api/repositories/{owner}/{name}/issues/{number}/attachments/{id}`, or `…/comments/{id}/…` | the [`SignedAttachment`] of a file that issue's or comment's body embeds, or `404`: its bytes on the storage, as an asset's are |
//! | `/{owner}/{name}/releases/download/{tag}/{asset}`, `/attachments/{id}` | a file by its link, wherever its repository moved: a public one's to anyone, a private one's to no token |
//! | `/git/{owner}/{name}.git/…` | Git's smart HTTP; `403` a push to an archived repository or one the account has no push to |
//!
//! Every other write under `/api/repositories/{owner}/{name}/…`, to an issue, a comment, a
//! label, a milestone or a release, answers `423 Locked` while the repository is archived, as
//! Forgejo answers it, and `403` with a [`Refusal`] naming [`MISSING_SCOPE`] while the token
//! lacks a scope. Without `push` on a repository, every write inside it answers `403`; without
//! `admin`, every change to the repository itself.
//! | `/{owner}/{name}` | a repository's page, never served |

use jiff::Timestamp;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use strait_sdk::model::{IssueState, MilestoneState, ObjectFormat, RelationKind, Visibility};
use strait_sdk::protocol::NamespaceKind;

mod attachments;
mod limits;
mod search;

pub use attachments::{Attachment, CreateAttachment, SignedAttachment};
pub use limits::{
    ASSET_TYPE, ATTACHMENT_TYPE, Limits, MISSING_SCOPE, NAMESPACE_FULL, Refusal, TITLE_TOO_LONG,
    TOKEN_SCOPES,
};
pub use search::{Commit, Found};

/// The longest website a repository keeps, in characters. A longer one is dropped: the
/// repository keeps none.
pub const WEBSITE_LIMIT: usize = 64;

/// A name the forge takes: letters, digits, `.`, `-` and `_`, never `.` or `..` alone, and
/// not ending in `.git`.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.ends_with(".git")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// The longest topic a repository keeps, in characters, as on Forgejo.
pub const TOPIC_LIMIT: usize = 35;

/// Whether the forge keeps a topic: lowercase letters, digits and `-`, starting with a
/// letter or a digit, at most [`TOPIC_LIMIT`] characters. Another is dropped, and the
/// repository keeps the rest.
pub fn valid_topic(topic: &str) -> bool {
    topic.len() <= TOPIC_LIMIT
        && topic
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && topic
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The tier whose labels exclude each other by what is before their last `::`, as GitLab's
/// scoped labels do from Premium on.
pub const SCOPING_TIER: &str = "premium";

/// An account's role in a namespace: whether it owns it, as its personal namespace or as an
/// owner of the organization, and whether it may create repositories there, as Forgejo's
/// `can_create_repository`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Role {
    pub owner: bool,
    #[serde(default)]
    pub can_create: bool,
    /// Whether the forge lets it change no repository's visibility, as GitLab lets an owner
    /// alone.
    #[serde(default)]
    pub cannot_change_visibility: bool,
    /// The organization's tier, where the forge has one and tells it to the account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
}

/// The token's account's permissions on one repository: `push` to write inside it, `admin`
/// to change the repository itself, as on Forgejo; and whether its tracker takes issue
/// dependencies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permissions {
    pub push: bool,
    pub admin: bool,
    #[serde(default)]
    pub issue_dependencies: bool,
}

/// What the forge answers about the token's account on one repository: the repository's
/// id, whether its issue tracker is on, and the account's permissions there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Access {
    pub id: u64,
    pub issues: bool,
    #[serde(flatten)]
    pub permissions: Permissions,
}

impl Permissions {
    /// The forge's name for the role they make.
    pub fn role(&self) -> &'static str {
        if self.admin {
            "Admin"
        } else if self.push {
            "Write"
        } else {
            "Read"
        }
    }
}

impl Default for Permissions {
    fn default() -> Self {
        Permissions {
            push: true,
            admin: true,
            issue_dependencies: true,
        }
    }
}

/// The fields of each object the forge serves, by their names in the canonical model: what
/// the connector declares it reads. A field left out stands for one a source can't read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fields {
    pub issue: Vec<String>,
    #[serde(default)]
    pub comment: Vec<String>,
    #[serde(default)]
    pub label: Vec<String>,
    #[serde(default)]
    pub milestone: Vec<String>,
    #[serde(default)]
    pub release: Vec<String>,
    #[serde(default)]
    pub asset: Vec<String>,
}

impl Default for Fields {
    /// Every field the connector reads of each kind.
    fn default() -> Self {
        Fields {
            release: [
                "tag",
                "name",
                "body",
                "author",
                "draft",
                "prerelease",
                "latest",
                "published_at",
            ]
            .map(String::from)
            .to_vec(),
            asset: [
                "name",
                "label",
                "content_type",
                "size",
                "digest",
                "created_at",
            ]
            .map(String::from)
            .to_vec(),
            label: ["name", "color", "description"].map(String::from).to_vec(),
            milestone: [
                "number",
                "title",
                "description",
                "state",
                "due",
                "created_at",
                "updated_at",
                "closed_at",
            ]
            .map(String::from)
            .to_vec(),
            comment: [
                "body",
                "author",
                "created_at",
                "updated_at",
                "minimized",
                "reactions",
            ]
            .map(String::from)
            .to_vec(),
            issue: [
                "number",
                "title",
                "body",
                "author",
                "assignees",
                "state",
                "created_at",
                "updated_at",
                "closed_at",
                "closed_by",
                "locked",
                "lock_reason",
                "labels",
                "milestone",
                "reactions",
            ]
            .map(String::from)
            .to_vec(),
        }
    }
}

/// The account a token is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: u64,
    pub login: String,
    /// When the token presented expires, if it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Timestamp>,
}

/// An organization or a user's personal namespace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Namespace {
    pub kind: NamespaceKind,
    pub id: u64,
    pub login: String,
}

/// One repository, as the forge holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repository {
    pub id: u64,
    pub owner: String,
    pub name: String,
    pub visibility: Visibility,
    pub archived: bool,
    pub object_format: ObjectFormat,
    pub default_branch: Option<String>,
    pub description: Option<String>,
    pub created_at: Timestamp,
    /// The account that created it through the API, by its id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator: Option<u64>,
    /// The last push, or none for a repository never pushed to.
    pub pushed_at: Option<Timestamp>,
    /// The size the forge reports for it, in bytes, as GitHub's `size`: whatever a test
    /// sets, none until it does.
    #[serde(default)]
    pub size: Option<u64>,
    /// Every feature but the code switched off.
    pub features_off: bool,
    pub website: Option<String>,
    /// Its LFS switched off, as GitLab's per-project `lfs_enabled`: its LFS requests are
    /// then `404`, and a push holds LFS pointers as plain files (ENG-67).
    #[serde(default)]
    pub lfs_off: bool,
    /// The id of the repository it was forked from, for a fork.
    #[serde(default)]
    pub fork_of: Option<u64>,
    #[serde(default)]
    pub template: bool,
    #[serde(default)]
    pub topics: Vec<String>,
    /// How many issues it holds, and when the newest update to one was: what a source's
    /// detection compares.
    #[serde(default)]
    pub issue_count: u64,
    #[serde(default)]
    pub issues_updated_at: Option<Timestamp>,
    /// How many labels and milestones it holds, and when the newest update to one was; of the
    /// labels past the first 100, apart.
    #[serde(default)]
    pub label_count: u64,
    #[serde(default)]
    pub labels_updated_at: Option<Timestamp>,
    #[serde(default)]
    pub labels_updated_beyond: Option<Timestamp>,
    #[serde(default)]
    pub milestone_count: u64,
    #[serde(default)]
    pub milestones_updated_at: Option<Timestamp>,
    /// The same of its releases, drafts included; a change of an asset is one of its release.
    #[serde(default)]
    pub release_count: u64,
    #[serde(default)]
    pub releases_updated_at: Option<Timestamp>,
    /// The newest change of a relation of one of its issues, 0 before the first.
    #[serde(default)]
    pub relation_change: u64,
}

/// The repositories a namespace owns, with the namespace they were listed for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repositories {
    pub namespace: Namespace,
    pub repositories: Vec<Repository>,
}

/// A repository to create: empty, in the given object format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateRepository {
    pub name: String,
    pub private: bool,
    pub object_format: ObjectFormat,
    pub default_branch: Option<String>,
}

/// The settings to change; a field left out is left alone. An archived repository takes
/// nothing but its `archived`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditRepository {
    /// A new name: the repository moves there, its id and its Git side with it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A new description; an empty one clears it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Its topics, all of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topics: Option<Vec<String>>,
    /// A branch the repository holds, made its default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub features_off: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub website: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lfs_off: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub private: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
}

/// The id of the account every deleted one's objects are credited to: no account's own.
pub const GHOST: u64 = 0;

/// An account, as an issue credits it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    pub id: u64,
    pub login: String,
}

/// One issue, as the forge holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    pub id: u64,
    pub number: u64,
    pub title: String,
    pub body: Option<String>,
    /// Absent when the forge can't say who opened it, as a test scripts to stand for an
    /// issue a source can't read whole.
    pub author: Option<User>,
    #[serde(default)]
    pub assignees: Vec<User>,
    pub state: IssueState,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub closed_at: Option<Timestamp>,
    #[serde(default)]
    pub closed_by: Option<User>,
    /// Whether its conversation is locked, and the reason the lock gave: on a source, one of
    /// GitHub's words (`off-topic`, `too heated`, `resolved`, `spam`) or none.
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub lock_reason: Option<String>,
    /// Counts per emoji, in the order the forge shows them.
    #[serde(default)]
    pub reactions: Vec<Reaction>,
    /// How many comments it has, as the forge serves it: none, and a source reads none.
    #[serde(default)]
    pub comments: u64,
    /// The ids of its labels, and its milestone's, with that milestone's title as the
    /// forge serves it.
    #[serde(default)]
    pub labels: Vec<u64>,
    #[serde(default)]
    pub milestone: Option<u64>,
    #[serde(default)]
    pub milestone_title: Option<String>,
    /// Whether the forge ran a line of the body last written as a command, and stripped it.
    #[serde(default)]
    pub ran_command: bool,
    /// Its relations, from its side, as the forge serves them: none in what it stores.
    #[serde(default)]
    pub relations: Vec<IssueRelation>,
}

/// One relation of an issue, from its side, with where the issue at the other end is: its
/// parent, the original it duplicates, what it relates to, or for `blocks` what blocks it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueRelation {
    pub kind: RelationKind,
    /// The id of the issue at the other end.
    pub issue: u64,
    pub number: u64,
    /// Its repository's id, owner and name.
    pub repository: u64,
    pub owner: String,
    pub name: String,
}

/// One issue's relations, answered on their own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueRelations {
    /// The issue's id.
    pub issue: u64,
    /// None for an issue a test made unreadable.
    pub relations: Option<Vec<IssueRelation>>,
}

/// An object by its key, with nothing else of it than when it was last updated, and an issue's
/// number and relations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Key {
    pub id: u64,
    /// An issue's number; none for an object of another kind.
    pub number: Option<u64>,
    pub updated_at: Timestamp,
    /// An issue's relations from its side; none for one a test made unreadable, nor for an
    /// object of another kind.
    pub relations: Option<Vec<IssueRelation>>,
}

/// One change of a relation, recorded on the repository of each end: no issue's update date
/// shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelationChange {
    pub id: u64,
    /// The id of the issue at that end.
    pub issue: u64,
}

/// A merge or pull request, of which the forge holds what a label or a milestone is carried
/// by, and nothing more. It takes its number from the issues' (as on Forgejo).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeRequest {
    pub id: u64,
    pub number: u64,
    pub open: bool,
    pub labels: Vec<u64>,
    pub milestone: Option<u64>,
}

/// An issue or a change request that carries a label or a milestone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carrier {
    pub id: u64,
    pub number: u64,
    pub change_request: bool,
}

/// One label of a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Label {
    pub id: u64,
    pub name: String,
    /// `#rrggbb`.
    pub color: String,
    pub description: Option<String>,
    pub updated_at: Timestamp,
}

/// A label to create.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateLabel {
    pub name: String,
    pub color: String,
    pub description: Option<String>,
}

/// The fields of a label to change; a field left out is left alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditLabel {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// One milestone of a repository, numbered in the order it was created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Milestone {
    pub id: u64,
    pub number: u64,
    pub title: String,
    pub description: Option<String>,
    pub state: MilestoneState,
    pub due: Option<Date>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    /// When it was closed, by the forge's clock: never a date a client gives.
    pub closed_at: Option<Timestamp>,
}

/// A milestone to create.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateMilestone {
    pub title: String,
    pub description: Option<String>,
    pub state: MilestoneState,
    pub due: Option<Date>,
}

/// The fields of a milestone to change; a field left out is left alone, and `clear_due`
/// clears its due date.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditMilestone {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<MilestoneState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due: Option<Date>,
    #[serde(default)]
    pub clear_due: bool,
}

/// One release of a repository, on one of its tags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub id: u64,
    /// Its tag's name, without `refs/tags/`.
    pub tag: String,
    pub name: Option<String>,
    pub body: Option<String>,
    /// Absent when the forge can't say who made it.
    pub author: Option<User>,
    pub draft: bool,
    pub prerelease: bool,
    /// Whether it is the repository's latest: the one a test chose, or else the one last
    /// published that is no prerelease. Computed as it is served.
    #[serde(default)]
    pub latest: bool,
    /// When it was made public, kept when it goes back to draft, as on GitHub.
    pub published_at: Option<Timestamp>,
    pub updated_at: Timestamp,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

/// A release to create. With no `published_at`, it takes the forge's time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateRelease {
    pub tag: String,
    pub name: Option<String>,
    pub body: Option<String>,
    pub draft: bool,
    pub prerelease: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<Timestamp>,
}

/// The fields of a release to change; a field left out is left alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditRelease {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prerelease: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_at: Option<Timestamp>,
}

/// One asset of a release: a file whose bytes the forge holds, or a link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asset {
    pub id: u64,
    pub name: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub content_type: Option<String>,
    /// In bytes; none for a link.
    #[serde(default)]
    pub size: Option<u64>,
    /// The SHA-256 of its bytes, in lowercase hexadecimal; none for a link.
    #[serde(default)]
    pub digest: Option<String>,
    pub created_at: Timestamp,
    /// What a link points at.
    #[serde(default)]
    pub url: Option<String>,
}

/// What an asset is created with, in the query of its upload: its bytes are the body, unless
/// it is a link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateAsset {
    pub name: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
}

/// The fields of an asset to change; a field left out is left alone, and an empty label clears
/// it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditAsset {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// What a link points at.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// How many reacted with one emoji.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reaction {
    pub emoji: String,
    pub count: u64,
}

/// One comment on an issue, as the forge holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    pub id: u64,
    /// The number of the issue it is on.
    pub issue: u64,
    /// Absent when the forge can't say who wrote it.
    pub author: Option<User>,
    pub body: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    /// Why it is hidden, in the model's words or any other; none when it isn't.
    #[serde(default)]
    pub minimized: Option<String>,
    #[serde(default)]
    pub reactions: Vec<Reaction>,
    /// Whether the forge ran a line of the body last written as a command, and stripped it.
    #[serde(default)]
    pub ran_command: bool,
}

/// A comment to create, by the token's account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateComment {
    pub body: String,
    /// Its date, which the forge takes from an owner of the organization alone and drops
    /// without a word from anyone else, as GitLab does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<Timestamp>,
}

/// A comment's new body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditComment {
    pub body: String,
}

/// One page of a listing of issues, and the next page's number if there is one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssuePage {
    pub issues: Vec<Issue>,
    pub next_page: Option<u32>,
}

/// An issue to create, by the token's account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateIssue {
    pub title: String,
    pub body: Option<String>,
    pub state: IssueState,
    /// Its labels and milestone, by id.
    #[serde(default)]
    pub labels: Vec<u64>,
    #[serde(default)]
    pub milestone: Option<u64>,
    /// Its number and its date, which the forge takes from an owner of the organization
    /// alone and drops without a word from anyone else, as GitLab does. A number another
    /// issue holds is `409`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<Timestamp>,
}

/// A text as the forge shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rendered {
    pub html: String,
}

/// An issue's title and body as its page shows them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderedIssue {
    pub title: String,
    pub body: String,
}

/// A lock: its reason, which the forge requires, as Forgejo does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lock {
    pub reason: Option<String>,
}

/// The fields of an issue to change; a field left out is left alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditIssue {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<IssueState>,
    /// Its labels, all of them, by id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<u64>>,
    /// Its milestone by id, `0` for none, as on Forgejo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone: Option<u64>,
}
