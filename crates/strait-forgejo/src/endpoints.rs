// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Forgejo endpoints Strait calls, from a closed list of route templates (FJ-41).
//!
//! A personal destination's token reaches its owner's whole account, so what the connector
//! can do with it holds by construction: every request is built from a [`Route`], and every
//! route is one of [`ROUTES`], or of [`PAGES`] outside the API. Under `/user`, the list holds
//! exactly `GET /user` and `POST /user/repos`, for any credential: never the account's
//! settings, keys, emails, applications or hooks (ADR 0017). Every value from a source goes
//! into its own path segment (FJ-2).

use bytes::Bytes;
use http::{Method, Request, StatusCode};
use strait_sdk::marker;
use strait_sdk::pins::{Template, template_of};
use strait_sdk::protocol::RepositoryPath;
use strait_sdk::request::url_with_segments;
use strait_sdk::transport::{Check, RefusedBody};
use url::Url;

use crate::API;

/// A route template, its path under the API root. That of [`PAGES`] is under the instance's own.
const fn template(method: &'static str, path: &'static str) -> Template {
    Template::new(method, path)
}

const CURRENT_USER: Template = template("GET", "/user");
const REPOSITORY_SETTINGS: Template = template("GET", "/settings/repository");
const ATTACHMENT_SETTINGS: Template = template("GET", "/settings/attachment");
const VERSION: Template = template("GET", "/version");
const CREATE_USER_REPOSITORY: Template = template("POST", "/user/repos");
const USER: Template = template("GET", "/users/{username}");
const ORGANIZATION: Template = template("GET", "/orgs/{org}");
const ORGANIZATION_PERMISSIONS: Template =
    template("GET", "/users/{username}/orgs/{org}/permissions");
const CREATE_ORGANIZATION_REPOSITORY: Template = template("POST", "/orgs/{org}/repos");
const ORGANIZATION_REPOSITORIES: Template = template("GET", "/orgs/{org}/repos");
const USER_REPOSITORIES: Template = template("GET", "/users/{username}/repos");
const USER_FEED: Template = template("GET", "/users/{username}/activities/feeds");
const REPOSITORY: Template = template("GET", "/repos/{owner}/{repo}");
const REPOSITORY_BY_ID: Template = template("GET", "/repositories/{id}");
const EDIT_REPOSITORY: Template = template("PATCH", "/repos/{owner}/{repo}");
const DELETE_REPOSITORY: Template = template("DELETE", "/repos/{owner}/{repo}");
const REPLACE_TOPICS: Template = template("PUT", "/repos/{owner}/{repo}/topics");
const REPOSITORY_FEED: Template = template("GET", "/repos/{owner}/{repo}/activities/feeds");
const REPLICA_REF: Template = template("GET", "/repos/{owner}/{repo}/git/refs/strait/replica");
const COMMIT: Template = template("GET", "/repos/{owner}/{repo}/git/commits/{sha}");
const SEARCH_ISSUES: Template = template("GET", "/repos/issues/search");
const RENDER: Template = template("POST", "/repos/{owner}/{repo}/markdown");
const ISSUE_PAGE: Template = template("GET", "/{owner}/{repo}/issues/{index}");
const ISSUES: Template = template("GET", "/repos/{owner}/{repo}/issues");
const CREATE_ISSUE: Template = template("POST", "/repos/{owner}/{repo}/issues");
const ISSUE: Template = template("GET", "/repos/{owner}/{repo}/issues/{index}");
const EDIT_ISSUE: Template = template("PATCH", "/repos/{owner}/{repo}/issues/{index}");
const LOCK_ISSUE: Template = template("PUT", "/repos/{owner}/{repo}/issues/{index}/lock");
const UNLOCK_ISSUE: Template = template("DELETE", "/repos/{owner}/{repo}/issues/{index}/lock");
const COMMENTS: Template = template("GET", "/repos/{owner}/{repo}/issues/comments");
const CREATE_COMMENT: Template = template("POST", "/repos/{owner}/{repo}/issues/{index}/comments");
const COMMENT: Template = template("GET", "/repos/{owner}/{repo}/issues/comments/{id}");
const EDIT_COMMENT: Template = template("PATCH", "/repos/{owner}/{repo}/issues/comments/{id}");
const DELETE_COMMENT: Template = template("DELETE", "/repos/{owner}/{repo}/issues/comments/{id}");
const REPLACE_ISSUE_LABELS: Template =
    template("PUT", "/repos/{owner}/{repo}/issues/{index}/labels");
const ISSUE_ATTACHMENTS: Template = template("GET", "/repos/{owner}/{repo}/issues/{index}/assets");
const CREATE_ISSUE_ATTACHMENT: Template =
    template("POST", "/repos/{owner}/{repo}/issues/{index}/assets");
const DELETE_ISSUE_ATTACHMENT: Template = template(
    "DELETE",
    "/repos/{owner}/{repo}/issues/{index}/assets/{attachment_id}",
);
const DELETE_COMMENT_ATTACHMENT: Template = template(
    "DELETE",
    "/repos/{owner}/{repo}/issues/comments/{id}/assets/{attachment_id}",
);
const COMMENT_ATTACHMENTS: Template =
    template("GET", "/repos/{owner}/{repo}/issues/comments/{id}/assets");
const CREATE_COMMENT_ATTACHMENT: Template =
    template("POST", "/repos/{owner}/{repo}/issues/comments/{id}/assets");
const LABELS: Template = template("GET", "/repos/{owner}/{repo}/labels");
const CREATE_LABEL: Template = template("POST", "/repos/{owner}/{repo}/labels");
const LABEL: Template = template("GET", "/repos/{owner}/{repo}/labels/{id}");
const EDIT_LABEL: Template = template("PATCH", "/repos/{owner}/{repo}/labels/{id}");
const DELETE_LABEL: Template = template("DELETE", "/repos/{owner}/{repo}/labels/{id}");
const MILESTONES: Template = template("GET", "/repos/{owner}/{repo}/milestones");
const CREATE_MILESTONE: Template = template("POST", "/repos/{owner}/{repo}/milestones");
const MILESTONE: Template = template("GET", "/repos/{owner}/{repo}/milestones/{id}");
const EDIT_MILESTONE: Template = template("PATCH", "/repos/{owner}/{repo}/milestones/{id}");
const DELETE_MILESTONE: Template = template("DELETE", "/repos/{owner}/{repo}/milestones/{id}");

const RELEASES: Template = template("GET", "/repos/{owner}/{repo}/releases");
const CREATE_RELEASE: Template = template("POST", "/repos/{owner}/{repo}/releases");
const RELEASE: Template = template("GET", "/repos/{owner}/{repo}/releases/{id}");
const LATEST_RELEASE: Template = template("GET", "/repos/{owner}/{repo}/releases/latest");
const EDIT_RELEASE: Template = template("PATCH", "/repos/{owner}/{repo}/releases/{id}");
const DELETE_RELEASE: Template = template("DELETE", "/repos/{owner}/{repo}/releases/{id}");
const ASSETS: Template = template("GET", "/repos/{owner}/{repo}/releases/{id}/assets");
const CREATE_ASSET: Template = template("POST", "/repos/{owner}/{repo}/releases/{id}/assets");
const ASSET: Template = template(
    "GET",
    "/repos/{owner}/{repo}/releases/{id}/assets/{attachment_id}",
);
const EDIT_ASSET: Template = template(
    "PATCH",
    "/repos/{owner}/{repo}/releases/{id}/assets/{attachment_id}",
);
const DELETE_ASSET: Template = template(
    "DELETE",
    "/repos/{owner}/{repo}/releases/{id}/assets/{attachment_id}",
);

/// The one route outside the API: an issue of the scratch namespace, since nothing in the API
/// answers a stored text as rendered (NEU-19).
pub const PAGES: [Template; 1] = [ISSUE_PAGE];

/// Every API route the connector can build, and nothing else (FJ-41).
pub const ROUTES: [Template; 61] = [
    CURRENT_USER,
    REPOSITORY_SETTINGS,
    ATTACHMENT_SETTINGS,
    VERSION,
    CREATE_USER_REPOSITORY,
    USER,
    ORGANIZATION,
    ORGANIZATION_PERMISSIONS,
    CREATE_ORGANIZATION_REPOSITORY,
    ORGANIZATION_REPOSITORIES,
    USER_REPOSITORIES,
    USER_FEED,
    // Before the repository by its path, which its own matches too.
    SEARCH_ISSUES,
    REPOSITORY,
    REPOSITORY_BY_ID,
    EDIT_REPOSITORY,
    DELETE_REPOSITORY,
    REPLACE_TOPICS,
    REPOSITORY_FEED,
    REPLICA_REF,
    COMMIT,
    RENDER,
    ISSUES,
    CREATE_ISSUE,
    // Before the issue by its number, which its path matches too.
    COMMENTS,
    ISSUE,
    EDIT_ISSUE,
    LOCK_ISSUE,
    UNLOCK_ISSUE,
    CREATE_COMMENT,
    COMMENT,
    EDIT_COMMENT,
    DELETE_COMMENT,
    REPLACE_ISSUE_LABELS,
    ISSUE_ATTACHMENTS,
    CREATE_ISSUE_ATTACHMENT,
    DELETE_ISSUE_ATTACHMENT,
    COMMENT_ATTACHMENTS,
    CREATE_COMMENT_ATTACHMENT,
    DELETE_COMMENT_ATTACHMENT,
    LABELS,
    CREATE_LABEL,
    LABEL,
    EDIT_LABEL,
    DELETE_LABEL,
    MILESTONES,
    CREATE_MILESTONE,
    MILESTONE,
    EDIT_MILESTONE,
    DELETE_MILESTONE,
    RELEASES,
    CREATE_RELEASE,
    // Before the release by its id, which its path matches too.
    LATEST_RELEASE,
    RELEASE,
    EDIT_RELEASE,
    DELETE_RELEASE,
    ASSETS,
    CREATE_ASSET,
    ASSET,
    EDIT_ASSET,
    DELETE_ASSET,
];

/// Both lists, the API's first.
pub(crate) const LISTED: [Template; ROUTES.len() + PAGES.len()] = {
    let mut listed = [ISSUE_PAGE; ROUTES.len() + PAGES.len()];
    let mut at = 0;
    while at < ROUTES.len() {
        listed[at] = ROUTES[at];
        at += 1;
    }
    listed
};

/// The template on the list a request's method and path, under the API root, match.
pub fn route_of(method: &str, path: &str) -> Option<Template> {
    template_of(&ROUTES, method, path)
}

/// One request the connector makes, by its route on the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Route<'a> {
    /// `GET /user`: the token's own account.
    CurrentUser,
    /// `GET /settings/repository`: the instance's repository settings, `lfs_disabled` among
    /// them (FJ-10).
    RepositorySettings,
    /// `GET /settings/attachment`: what the instance takes as attachments (FJ-10).
    AttachmentSettings,
    /// `GET /version`: the instance's version, which reruns the probe when it changes
    /// (FJ-6, ENG-36).
    Version,
    /// `POST /user/repos`: a repository in the token's own namespace.
    CreateUserRepository,
    /// `GET /users/{username}`.
    User(&'a str),
    /// `GET /orgs/{org}`.
    Organization(&'a str),
    /// `GET /users/{username}/orgs/{org}/permissions`: the account's role in an
    /// organization (FJ-6).
    OrganizationPermissions(&'a str, &'a str),
    /// `POST /orgs/{org}/repos`.
    CreateOrganizationRepository(&'a str),
    /// `GET /orgs/{org}/repos`: the repositories of a namespace, for `find` (FJ-38).
    OrganizationRepositories(&'a str),
    /// `GET /users/{username}/repos`: the same, of a personal one.
    UserRepositories(&'a str),
    /// `GET /users/{username}/activities/feeds`: what an account did, its comments among it
    /// (FJ-38).
    UserFeed(&'a str),
    /// `GET /repos/{owner}/{repo}`: the access check of read before write (FJ-36), and the
    /// container probe of a replica, its `permissions` and `internal_tracker` (FJ-6, FJ-13).
    Repository(&'a RepositoryPath),
    /// `GET /repositories/{id}`: a replica by its id, wherever its path is now (FJ-17).
    RepositoryById(&'a str),
    /// `PATCH /repos/{owner}/{repo}`.
    EditRepository(&'a RepositoryPath),
    /// `DELETE /repos/{owner}/{repo}`: a replica a person decided to delete, which only an
    /// Owner of its organization may (CLI-22, FJ-6).
    DeleteRepository(&'a RepositoryPath),
    /// `PUT /repos/{owner}/{repo}/topics`: a replica's topics, all of them (FJ-19).
    ReplaceTopics(&'a RepositoryPath),
    /// `GET /repos/{owner}/{repo}/activities/feeds`: who created a repository, which nothing
    /// else says (FJ-38).
    RepositoryFeed(&'a RepositoryPath),
    /// `GET /repos/{owner}/{repo}/git/refs/strait/replica`: the ref that marks a replica
    /// (GIT-20).
    ReplicaRef(&'a RepositoryPath),
    /// `GET /repos/{owner}/{repo}/git/commits/{sha}`: that ref's commit, for its message.
    Commit(&'a RepositoryPath, &'a str),
    /// `GET /repos/issues/search`: the issues of a whole namespace (FJ-38).
    SearchIssues,
    /// `POST /repos/{owner}/{repo}/markdown`: a text as the repository renders it, which writes
    /// nothing (NEU-16).
    Render(&'a RepositoryPath),
    /// `GET /{owner}/{repo}/issues/{index}`, outside the API: the page of an issue of the
    /// scratch namespace (NEU-19).
    IssuePage(&'a RepositoryPath, u64),
    /// `GET /repos/{owner}/{repo}/issues`: the issues and pull requests that carry a label or a
    /// milestone, before it is deleted (FJ-34), and the keys of the issues (FJ-39).
    Issues(&'a RepositoryPath),
    /// `POST /repos/{owner}/{repo}/issues`.
    CreateIssue(&'a RepositoryPath),
    /// `GET /repos/{owner}/{repo}/issues/{index}`: the read before a write and the re-read
    /// after it (FJ-35).
    Issue(&'a RepositoryPath, u64),
    /// `PATCH /repos/{owner}/{repo}/issues/{index}`.
    EditIssue(&'a RepositoryPath, u64),
    /// `PUT /repos/{owner}/{repo}/issues/{index}/lock`, with the reason Forgejo requires
    /// (FJ-22).
    LockIssue(&'a RepositoryPath, u64),
    /// `DELETE /repos/{owner}/{repo}/issues/{index}/lock`.
    UnlockIssue(&'a RepositoryPath, u64),
    /// `GET /repos/{owner}/{repo}/issues/comments`: the keys of the comments, on whatever they
    /// are (FJ-39).
    Comments(&'a RepositoryPath),
    /// `POST /repos/{owner}/{repo}/issues/{index}/comments`: by Strait's account (FJ-24).
    CreateComment(&'a RepositoryPath, u64),
    /// `GET /repos/{owner}/{repo}/issues/comments/{id}`: the read before a write and the
    /// re-read after it (FJ-35).
    Comment(&'a RepositoryPath, u64),
    /// `PATCH /repos/{owner}/{repo}/issues/comments/{id}`.
    EditComment(&'a RepositoryPath, u64),
    /// `DELETE /repos/{owner}/{repo}/issues/comments/{id}`.
    DeleteComment(&'a RepositoryPath, u64),
    /// `PUT /repos/{owner}/{repo}/issues/{index}/labels`: an issue's labels, all of them,
    /// by id (FJ-23).
    ReplaceIssueLabels(&'a RepositoryPath, u64),
    /// `GET /repos/{owner}/{repo}/issues/{index}/assets`: where an upload may have landed
    /// (FJ-31).
    IssueAttachments(&'a RepositoryPath, u64),
    /// `POST /repos/{owner}/{repo}/issues/{index}/assets`: one file its body embeds (FJ-30).
    CreateIssueAttachment(&'a RepositoryPath, u64),
    /// `DELETE /repos/{owner}/{repo}/issues/{index}/assets/{attachment_id}`: one no text
    /// embeds any more (FJ-30).
    DeleteIssueAttachment(&'a RepositoryPath, u64, u64),
    /// `GET /repos/{owner}/{repo}/issues/comments/{id}/assets`: where one may have landed, for
    /// a comment (FJ-31).
    CommentAttachments(&'a RepositoryPath, u64),
    /// `POST /repos/{owner}/{repo}/issues/comments/{id}/assets`: the same, for a comment
    /// (FJ-30).
    CreateCommentAttachment(&'a RepositoryPath, u64),
    /// `DELETE /repos/{owner}/{repo}/issues/comments/{id}/assets/{attachment_id}`: the same,
    /// or before its comment's own deletion (FJ-30).
    DeleteCommentAttachment(&'a RepositoryPath, u64, u64),
    /// `GET /repos/{owner}/{repo}/labels`: the keys of the repository's own, and none of its
    /// organization's (FJ-39).
    Labels(&'a RepositoryPath),
    /// `POST /repos/{owner}/{repo}/labels`.
    CreateLabel(&'a RepositoryPath),
    /// `GET /repos/{owner}/{repo}/labels/{id}`: the read before a write and the re-read after
    /// it (FJ-35).
    Label(&'a RepositoryPath, u64),
    /// `PATCH /repos/{owner}/{repo}/labels/{id}`.
    EditLabel(&'a RepositoryPath, u64),
    /// `DELETE /repos/{owner}/{repo}/labels/{id}`: one nothing native carries (FJ-34).
    DeleteLabel(&'a RepositoryPath, u64),
    /// `GET /repos/{owner}/{repo}/milestones`: the keys of the milestones (FJ-39).
    Milestones(&'a RepositoryPath),
    /// `POST /repos/{owner}/{repo}/milestones`.
    CreateMilestone(&'a RepositoryPath),
    /// `GET /repos/{owner}/{repo}/milestones/{id}`: by id, never by title (FJ-33).
    Milestone(&'a RepositoryPath, u64),
    /// `PATCH /repos/{owner}/{repo}/milestones/{id}`.
    EditMilestone(&'a RepositoryPath, u64),
    /// `DELETE /repos/{owner}/{repo}/milestones/{id}`: one nothing native belongs to (FJ-34).
    DeleteMilestone(&'a RepositoryPath, u64),
    /// `GET /repos/{owner}/{repo}/releases`: the keys of the releases, drafts included (FJ-39).
    Releases(&'a RepositoryPath),
    /// `POST /repos/{owner}/{repo}/releases`: published, never a draft (FJ-26).
    CreateRelease(&'a RepositoryPath),
    /// `GET /repos/{owner}/{repo}/releases/{id}`: the read before a write and the re-read
    /// after it (FJ-35).
    Release(&'a RepositoryPath, u64),
    /// `GET /repos/{owner}/{repo}/releases/latest`: the one Forgejo shows as the latest
    /// (FJ-27).
    LatestRelease(&'a RepositoryPath),
    /// `PATCH /repos/{owner}/{repo}/releases/{id}`.
    EditRelease(&'a RepositoryPath, u64),
    /// `DELETE /repos/{owner}/{repo}/releases/{id}`: the release and its assets, never its
    /// tag, which another route deletes (FJ-26).
    DeleteRelease(&'a RepositoryPath, u64),
    /// `GET /repos/{owner}/{repo}/releases/{id}/assets`: where an asset may have landed
    /// (FJ-31).
    Assets(&'a RepositoryPath, u64),
    /// `POST /repos/{owner}/{repo}/releases/{id}/assets`: one file (FJ-29).
    CreateAsset(&'a RepositoryPath, u64),
    /// `GET /repos/{owner}/{repo}/releases/{id}/assets/{attachment_id}`.
    Asset(&'a RepositoryPath, u64, u64),
    /// `PATCH /repos/{owner}/{repo}/releases/{id}/assets/{attachment_id}`: its name.
    EditAsset(&'a RepositoryPath, u64, u64),
    /// `DELETE /repos/{owner}/{repo}/releases/{id}/assets/{attachment_id}`.
    DeleteAsset(&'a RepositoryPath, u64, u64),
}

impl Route<'_> {
    /// The `5xx` answers the conformance kit pins as Forgejo refusing the body sent to this
    /// route, which are `validation` and not `unavailable` (FJ-37). KIT-C5 has pinned none
    /// so far: a status is added here, on its route alone, with the case that produces it. A
    /// `500` Forgejo gives without a word is told by the read after it instead.
    pub(crate) fn refused_body(&self) -> &'static [StatusCode] {
        &[]
    }

    /// Whether a request to this route writes: any but a `GET`, and the rendering of a text.
    fn writes(&self) -> bool {
        self.template().method != "GET" && !matches!(self, Route::Render(_))
    }

    pub(crate) fn template(&self) -> Template {
        match self {
            Route::CurrentUser => CURRENT_USER,
            Route::RepositorySettings => REPOSITORY_SETTINGS,
            Route::AttachmentSettings => ATTACHMENT_SETTINGS,
            Route::Version => VERSION,
            Route::CreateUserRepository => CREATE_USER_REPOSITORY,
            Route::User(_) => USER,
            Route::Organization(_) => ORGANIZATION,
            Route::OrganizationPermissions(..) => ORGANIZATION_PERMISSIONS,
            Route::CreateOrganizationRepository(_) => CREATE_ORGANIZATION_REPOSITORY,
            Route::OrganizationRepositories(_) => ORGANIZATION_REPOSITORIES,
            Route::UserRepositories(_) => USER_REPOSITORIES,
            Route::UserFeed(_) => USER_FEED,
            Route::Repository(_) => REPOSITORY,
            Route::RepositoryById(_) => REPOSITORY_BY_ID,
            Route::EditRepository(_) => EDIT_REPOSITORY,
            Route::DeleteRepository(_) => DELETE_REPOSITORY,
            Route::ReplaceTopics(_) => REPLACE_TOPICS,
            Route::RepositoryFeed(_) => REPOSITORY_FEED,
            Route::ReplicaRef(_) => REPLICA_REF,
            Route::Commit(..) => COMMIT,
            Route::SearchIssues => SEARCH_ISSUES,
            Route::Render(_) => RENDER,
            Route::IssuePage(..) => ISSUE_PAGE,
            Route::Issues(_) => ISSUES,
            Route::CreateIssue(_) => CREATE_ISSUE,
            Route::Issue(..) => ISSUE,
            Route::EditIssue(..) => EDIT_ISSUE,
            Route::LockIssue(..) => LOCK_ISSUE,
            Route::UnlockIssue(..) => UNLOCK_ISSUE,
            Route::Comments(_) => COMMENTS,
            Route::CreateComment(..) => CREATE_COMMENT,
            Route::Comment(..) => COMMENT,
            Route::EditComment(..) => EDIT_COMMENT,
            Route::DeleteComment(..) => DELETE_COMMENT,
            Route::ReplaceIssueLabels(..) => REPLACE_ISSUE_LABELS,
            Route::IssueAttachments(..) => ISSUE_ATTACHMENTS,
            Route::CreateIssueAttachment(..) => CREATE_ISSUE_ATTACHMENT,
            Route::DeleteIssueAttachment(..) => DELETE_ISSUE_ATTACHMENT,
            Route::CommentAttachments(..) => COMMENT_ATTACHMENTS,
            Route::CreateCommentAttachment(..) => CREATE_COMMENT_ATTACHMENT,
            Route::DeleteCommentAttachment(..) => DELETE_COMMENT_ATTACHMENT,
            Route::Labels(_) => LABELS,
            Route::CreateLabel(_) => CREATE_LABEL,
            Route::Label(..) => LABEL,
            Route::EditLabel(..) => EDIT_LABEL,
            Route::DeleteLabel(..) => DELETE_LABEL,
            Route::Milestones(_) => MILESTONES,
            Route::CreateMilestone(_) => CREATE_MILESTONE,
            Route::Milestone(..) => MILESTONE,
            Route::EditMilestone(..) => EDIT_MILESTONE,
            Route::DeleteMilestone(..) => DELETE_MILESTONE,
            Route::Releases(_) => RELEASES,
            Route::CreateRelease(_) => CREATE_RELEASE,
            Route::Release(..) => RELEASE,
            Route::LatestRelease(_) => LATEST_RELEASE,
            Route::EditRelease(..) => EDIT_RELEASE,
            Route::DeleteRelease(..) => DELETE_RELEASE,
            Route::Assets(..) => ASSETS,
            Route::CreateAsset(..) => CREATE_ASSET,
            Route::Asset(..) => ASSET,
            Route::EditAsset(..) => EDIT_ASSET,
            Route::DeleteAsset(..) => DELETE_ASSET,
        }
    }

    /// The path's segments under the API root, or the instance's own for a page.
    fn segments(&self) -> Vec<String> {
        let repository = |repository: &RepositoryPath| {
            vec![
                "repos".to_string(),
                repository.owner.clone(),
                repository.name.clone(),
            ]
        };
        let strings = |segments: &[&str]| segments.iter().map(|s| s.to_string()).collect();
        match self {
            Route::CurrentUser => strings(&["user"]),
            Route::RepositorySettings => strings(&["settings", "repository"]),
            Route::AttachmentSettings => strings(&["settings", "attachment"]),
            Route::Version => strings(&["version"]),
            Route::CreateUserRepository => strings(&["user", "repos"]),
            Route::User(username) => strings(&["users", username]),
            Route::Organization(org) => strings(&["orgs", org]),
            Route::OrganizationPermissions(username, org) => {
                strings(&["users", username, "orgs", org, "permissions"])
            }
            Route::CreateOrganizationRepository(org) | Route::OrganizationRepositories(org) => {
                strings(&["orgs", org, "repos"])
            }
            Route::UserRepositories(username) => strings(&["users", username, "repos"]),
            Route::UserFeed(username) => strings(&["users", username, "activities", "feeds"]),
            Route::SearchIssues => strings(&["repos", "issues", "search"]),
            Route::Repository(path)
            | Route::EditRepository(path)
            | Route::DeleteRepository(path) => repository(path),
            Route::RepositoryById(id) => strings(&["repositories", id]),
            Route::ReplaceTopics(path) => {
                let mut segments = repository(path);
                segments.push("topics".into());
                segments
            }
            Route::RepositoryFeed(path) => {
                let mut segments = repository(path);
                segments.extend(["activities".to_string(), "feeds".into()]);
                segments
            }
            Route::ReplicaRef(path) => {
                let mut segments = repository(path);
                segments.push("git".into());
                segments.extend(marker::REPLICA_REF.split('/').map(str::to_string));
                segments
            }
            Route::Commit(path, sha) => {
                let mut segments = repository(path);
                segments.extend(["git".to_string(), "commits".into(), sha.to_string()]);
                segments
            }
            Route::Render(path) => {
                let mut segments = repository(path);
                segments.push("markdown".to_string());
                segments
            }
            Route::IssuePage(path, index) => {
                strings(&[&path.owner, &path.name, "issues", &index.to_string()])
            }
            Route::Issues(path) | Route::CreateIssue(path) => {
                let mut segments = repository(path);
                segments.push("issues".into());
                segments
            }
            Route::Issue(path, index) | Route::EditIssue(path, index) => {
                let mut segments = repository(path);
                segments.extend(["issues".to_string(), index.to_string()]);
                segments
            }
            Route::LockIssue(path, index) | Route::UnlockIssue(path, index) => {
                let mut segments = repository(path);
                segments.extend(["issues".to_string(), index.to_string(), "lock".into()]);
                segments
            }
            Route::Comments(path) => {
                let mut segments = repository(path);
                segments.extend(["issues".to_string(), "comments".into()]);
                segments
            }
            Route::CreateComment(path, index) => {
                let mut segments = repository(path);
                segments.extend(["issues".to_string(), index.to_string(), "comments".into()]);
                segments
            }
            Route::Comment(path, id)
            | Route::EditComment(path, id)
            | Route::DeleteComment(path, id) => {
                let mut segments = repository(path);
                segments.extend(["issues".to_string(), "comments".into(), id.to_string()]);
                segments
            }
            Route::ReplaceIssueLabels(path, index) => {
                let mut segments = repository(path);
                segments.extend(["issues".to_string(), index.to_string(), "labels".into()]);
                segments
            }
            Route::IssueAttachments(path, index) | Route::CreateIssueAttachment(path, index) => {
                let mut segments = repository(path);
                segments.extend(["issues".to_string(), index.to_string(), "assets".into()]);
                segments
            }
            Route::DeleteIssueAttachment(path, index, attachment) => {
                let mut segments = repository(path);
                segments.extend(["issues".to_string(), index.to_string(), "assets".into()]);
                segments.push(attachment.to_string());
                segments
            }
            Route::DeleteCommentAttachment(path, id, attachment) => {
                let mut segments = repository(path);
                segments.extend(["issues".to_string(), "comments".into(), id.to_string()]);
                segments.extend(["assets".to_string(), attachment.to_string()]);
                segments
            }
            Route::CommentAttachments(path, id) | Route::CreateCommentAttachment(path, id) => {
                let mut segments = repository(path);
                segments.extend(["issues".to_string(), "comments".into(), id.to_string()]);
                segments.push("assets".into());
                segments
            }
            Route::Labels(path) | Route::CreateLabel(path) => {
                let mut segments = repository(path);
                segments.push("labels".into());
                segments
            }
            Route::Label(path, id) | Route::EditLabel(path, id) | Route::DeleteLabel(path, id) => {
                let mut segments = repository(path);
                segments.extend(["labels".to_string(), id.to_string()]);
                segments
            }
            Route::Milestones(path) | Route::CreateMilestone(path) => {
                let mut segments = repository(path);
                segments.push("milestones".into());
                segments
            }
            Route::Milestone(path, id)
            | Route::EditMilestone(path, id)
            | Route::DeleteMilestone(path, id) => {
                let mut segments = repository(path);
                segments.extend(["milestones".to_string(), id.to_string()]);
                segments
            }
            Route::Releases(path) | Route::CreateRelease(path) => {
                let mut segments = repository(path);
                segments.push("releases".into());
                segments
            }
            Route::LatestRelease(path) => {
                let mut segments = repository(path);
                segments.extend(["releases".to_string(), "latest".into()]);
                segments
            }
            Route::Release(path, id)
            | Route::EditRelease(path, id)
            | Route::DeleteRelease(path, id) => {
                let mut segments = repository(path);
                segments.extend(["releases".to_string(), id.to_string()]);
                segments
            }
            Route::Assets(path, id) | Route::CreateAsset(path, id) => {
                let mut segments = repository(path);
                segments.extend(["releases".to_string(), id.to_string(), "assets".into()]);
                segments
            }
            Route::Asset(path, id, asset)
            | Route::EditAsset(path, id, asset)
            | Route::DeleteAsset(path, id, asset) => {
                let mut segments = repository(path);
                segments.extend(["releases".to_string(), id.to_string(), "assets".into()]);
                segments.push(asset.to_string());
                segments
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Endpoints {
    api: Url,
    web: Url,
}

impl Endpoints {
    pub(crate) fn for_instance(url: &Url) -> Self {
        Endpoints {
            api: url_with_segments(url, ["api", "v1", ""]),
            web: url_with_segments(url, [""]),
        }
    }

    /// A route's URL.
    pub(crate) fn url(&self, route: &Route<'_>) -> Url {
        let root = match route {
            Route::IssuePage(..) => &self.web,
            _ => &self.api,
        };
        url_with_segments(root, route.segments().iter().map(String::as_str))
    }

    /// The request for a route, in the API bucket, with a JSON body if it has one. One that
    /// writes carries the read that tells the cause of a `500` to it: the account, which any
    /// token may ask for and Forgejo reads from its database (FJ-37, PROTO-25).
    pub(crate) fn request(&self, route: &Route<'_>, body: Option<Vec<u8>>) -> Request<Bytes> {
        let method = Method::from_bytes(route.template().method.as_bytes())
            .expect("the route list holds valid methods");
        let accepted = match route {
            Route::Render(_) | Route::IssuePage(..) => "text/html",
            _ => "application/json",
        };
        let mut builder = Request::builder()
            .method(method)
            .uri(self.url(route).as_str())
            .header(http::header::ACCEPT, accepted);
        if body.is_some() {
            builder = builder.header(http::header::CONTENT_TYPE, "application/json");
        }
        let mut request = builder
            .body(Bytes::from(body.unwrap_or_default()))
            .expect("a valid request");
        request.extensions_mut().insert(API);
        request
            .extensions_mut()
            .insert(RefusedBody(route.refused_body().into()));
        if route.writes() {
            let check = Check(self.request(&Route::CurrentUser, None));
            request.extensions_mut().insert(check);
        }
        request
    }

    /// A repository's page.
    pub(crate) fn page(&self, owner: &str, name: &str) -> Url {
        url_with_segments(&self.web, [owner, name])
    }

    /// An attachment by its uuid, on the instance's configured origin: what the forge answers
    /// is built on its `ROOT_URL`, which may be another (FJ-30).
    pub(crate) fn attachment(&self, uuid: &str) -> Url {
        url_with_segments(&self.web, ["attachments", uuid])
    }

    pub(crate) fn git_remote(&self, repository: &RepositoryPath) -> Url {
        url_with_segments(
            &self.web,
            [
                repository.owner.as_str(),
                &format!("{}.git", repository.name),
            ],
        )
    }
}
