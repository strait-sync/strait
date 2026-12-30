// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What the forge lets the token's account do, as a test sets it: the account's role in an
//! organization, its permissions on each repository, an issue field a repository drops,
//! and a token scope the token lacks. The forge enforces each, as Forgejo does, so a test
//! sees both the probe's report and what a write meets.

use std::collections::{BTreeMap, BTreeSet};

use axum::Json;
use axum::extract::{Path as Segments, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use jiff::SignedDuration;
use strait_sdk::model::ObjectKind;

use super::{Disagreement, Forge, ForgeState, authenticated, under_repository};
use crate::api;

/// The capabilities a test set, all full by default.
#[derive(Default)]
pub(super) struct Capabilities {
    /// Accounts an organization doesn't let create repositories, by its login and theirs.
    no_create: BTreeSet<(String, String)>,
    /// Whether only an owner of an organization changes its repositories' visibility.
    visibility_for_owners: bool,
    /// The tier of every organization, which only its owners are told.
    tier: Option<String>,
    /// Each repository's permissions where a test set them; full elsewhere.
    permissions: BTreeMap<(String, String), api::Permissions>,
    /// Repositories that keep no milestone on an issue, as with Forgejo's milestones off.
    dropped_milestones: BTreeSet<(String, String)>,
    /// The token scope the token lacks: `write:repository` refuses every change to a
    /// repository itself and to its releases, any other every write to an issue, a comment, a
    /// label or a milestone.
    missing_scope: Option<String>,
    /// Whether a line starting with `/` is a command the forge runs and strips.
    commands: bool,
    /// The command that fails the issue it is in the body of.
    failing_command: Option<String>,
    /// How long after its create the listing leaves a milestone out.
    pub(super) milestones_listed_after: SignedDuration,
}

impl Forge {
    /// Sets the version the forge reports with its limits.
    pub fn set_version(&self, version: Option<&str>) {
        self.state().limits.version = version.map(str::to_string);
    }

    /// Lets the user `login` create repositories in the organization `organization`, or
    /// not, as Forgejo's `can_create_repository`. Every account may by default.
    pub fn set_can_create(&self, organization: &str, login: &str, can_create: bool) {
        let key = (organization.to_string(), login.to_string());
        let mut state = self.state();
        if can_create {
            state.capabilities.no_create.remove(&key);
        } else {
            state.capabilities.no_create.insert(key);
        }
    }

    /// Lets only an owner of an organization change its repositories' visibility, as GitLab
    /// does, or everyone who may edit them, as Forgejo does and by default. Another's change
    /// is refused with `403`.
    ///
    /// The manifest scopes visibility to the instance, where a forge kept private keeps it
    /// (FJ-18), so what this lowers for one organization counts for every other of the forge:
    /// it is for a test with one destination.
    pub fn set_visibility_for_owners(&self, owners: bool) {
        self.state().capabilities.visibility_for_owners = owners;
    }

    /// Gives every organization a tier, or none, which the forge tells its owners alone, as
    /// GitLab.com tells a group's plan.
    pub fn set_tier_for_owners(&self, tier: Option<&str>) {
        self.state().capabilities.tier = tier.map(str::to_string);
    }

    /// Sets the token's account's permissions on `owner/name`: without `push`, every write
    /// inside it is refused with `403`; without `admin`, every change to the repository
    /// itself, its settings and its archiving included.
    pub fn set_permissions(&self, owner: &str, name: &str, push: bool, admin: bool) {
        let mut state = self.state();
        let key = (owner.to_string(), name.to_string());
        let permissions = state.capabilities.permissions.entry(key).or_default();
        permissions.push = push;
        permissions.admin = admin;
    }

    /// Switches the issue dependencies of `owner/name`'s tracker on or off, as Forgejo's
    /// per-repository switch: what its container probe reports changes.
    pub fn set_issue_dependencies(&self, owner: &str, name: &str, on: bool) {
        let mut state = self.state();
        let key = (owner.to_string(), name.to_string());
        state
            .capabilities
            .permissions
            .entry(key)
            .or_default()
            .issue_dependencies = on;
    }

    /// Makes `owner/name` keep no milestone on an issue, or keep them again: a create or an
    /// edit setting one answers success and leaves it unset.
    pub fn drop_issue_milestones(&self, owner: &str, name: &str, drop: bool) {
        let key = (owner.to_string(), name.to_string());
        let mut state = self.state();
        if drop {
            state.capabilities.dropped_milestones.insert(key);
        } else {
            state.capabilities.dropped_milestones.remove(&key);
        }
    }

    /// Makes the forge take a line that starts with `/`, in an issue's body or a comment, for
    /// a command, or no longer: it strips the line and says it ran one, as GitLab does with
    /// its quick actions.
    pub fn set_commands(&self, commands: bool) {
        self.state().capabilities.commands = commands;
    }

    /// Makes the forge answer `500` to a new issue whose body has a line that starts with
    /// `command`, and make none, as GitLab does with `/create_merge_request`. In a comment it
    /// runs as any other.
    pub fn set_failing_command(&self, command: &str) {
        self.state().capabilities.failing_command = Some(command.to_string());
    }

    /// Makes the token lack `scope`, one of [`api::TOKEN_SCOPES`], or lack none. Without
    /// `write:repository`, every change to a repository itself, its settings and its releases
    /// included, is refused with `403` and an [`api::Refusal`] naming it; without any other
    /// scope, every write to an issue, a comment, a label or a milestone is.
    pub fn set_missing_scope(&self, scope: Option<&str>) {
        self.state().capabilities.missing_scope = scope.map(str::to_string);
    }

    /// The answer a capability the test took away gives a request, if any.
    pub(super) fn refused(&self, method: &Method, path: &str) -> Option<Response> {
        let (owner, name, inside) = under_repository(path)?;
        if method == Method::GET {
            return None;
        }
        let state = self.state();
        let key = (owner.to_string(), name.to_string());
        let permissions = state.capabilities.permission(&key);
        let segment = path.split('/').nth(5).unwrap_or_default();
        let issues = inside && matches!(segment, "issues" | "comments" | "labels" | "milestones");
        if let Some(scope) = &state.capabilities.missing_scope
            && (if scope == "write:repository" {
                !inside || segment == "releases"
            } else {
                issues
            })
        {
            let refusal = api::Refusal {
                reason: api::MISSING_SCOPE.into(),
                scopes: vec![scope.clone()],
            };
            return Some((StatusCode::FORBIDDEN, Json(refusal)).into_response());
        }
        if (inside && !permissions.push) || (!inside && !permissions.admin) {
            return Some(StatusCode::FORBIDDEN.into_response());
        }
        None
    }

    /// Whether the token's account may push to `owner/name`.
    pub(super) fn may_push(&self, owner: &str, name: &str) -> bool {
        self.state()
            .capabilities
            .permission(&(owner.to_string(), name.to_string()))
            .push
    }

    /// Whether `owner/name` keeps no milestone on an issue.
    pub(super) fn drops_milestones(&self, owner: &str, name: &str) -> bool {
        self.state()
            .capabilities
            .dropped_milestones
            .contains(&(owner.to_string(), name.to_string()))
    }
}

impl Capabilities {
    /// Whether a new issue with this body fails.
    pub(super) fn fails_new_issue(&self, body: Option<&str>) -> bool {
        let failing = self.failing_command.as_deref();
        let starts = |line: &str| failing.is_some_and(|command| line.starts_with(command));
        body.is_some_and(|body| body.lines().any(starts))
    }

    /// A body as the forge stores it, and whether it ran a line of it as a command.
    fn after_commands(&self, body: Option<String>, in_code: bool) -> (Option<String>, bool) {
        let command = |line: &str| line.starts_with('/') || (in_code && line.starts_with("`/"));
        let Some(text) = body
            .as_deref()
            .filter(|text| self.commands && text.lines().any(command))
        else {
            return (body, false);
        };
        let kept: Vec<&str> = text.lines().filter(|line| !command(line)).collect();
        (Some(kept.join("\n")), true)
    }

    fn permission(&self, key: &(String, String)) -> api::Permissions {
        self.permissions.get(key).copied().unwrap_or_default()
    }

    /// What a test set on a repository goes with it when it is renamed or transferred.
    pub(super) fn moved(&mut self, from: &(String, String), to: &(String, String)) {
        if let Some(permissions) = self.permissions.remove(from) {
            self.permissions.insert(to.clone(), permissions);
        }
        if self.dropped_milestones.remove(from) {
            self.dropped_milestones.insert(to.clone());
        }
    }
}

impl ForgeState {
    /// A body as the forge stores it, once it ran the commands it holds, and whether it ran one.
    pub(super) fn stored_text(
        &self,
        body: Option<String>,
        kind: ObjectKind,
    ) -> (Option<String>, bool) {
        let in_code = self.disagrees(Disagreement::CommandsRunInCode);
        let (body, ran) = self.capabilities.after_commands(body, in_code);
        let drops =
            kind == ObjectKind::Comment && self.disagrees(Disagreement::CommentLinesAreDropped);
        let body = body.map(|body| match drops {
            true => {
                let hidden = |line: &&str| line.starts_with("<!--") && line.ends_with("-->");
                let kept: Vec<&str> = body.split('\n').filter(|line| !hidden(line)).collect();
                kept.join("\n")
            }
            false => body,
        });
        (body, ran)
    }

    /// The answer to a text that holds a NUL character, which its database takes in none: a
    /// `500`, as Forgejo's.
    pub(super) fn nul_refused(&self) -> StatusCode {
        match self.disagrees(Disagreement::NulIs422) {
            true => StatusCode::UNPROCESSABLE_ENTITY,
            false => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// A milestone's title, or a label's name or description, as its database holds it; the
    /// `500` to one too long for its column.
    pub(super) fn as_stored(&self, text: String) -> Result<String, StatusCode> {
        match self.limits.column {
            Some(limit) if text.chars().count() > limit => {
                match self.disagrees(Disagreement::ColumnsCut) {
                    true => Ok(text.chars().take(limit).collect()),
                    false => Err(StatusCode::INTERNAL_SERVER_ERROR),
                }
            }
            _ => Ok(text),
        }
    }

    /// Whether the organizations' tier has labels that exclude each other.
    pub(super) fn scopes_labels(&self) -> bool {
        self.capabilities.tier.as_deref() == Some(api::SCOPING_TIER)
    }

    /// The account's role in the namespace `login`: an owner of its own personal namespace
    /// and of the organizations it owns, a creator unless the organization says otherwise.
    pub(super) fn role(&self, namespace: &api::Namespace, login: &str) -> api::Role {
        let owner = match namespace.kind {
            strait_sdk::protocol::NamespaceKind::User => namespace.login == login,
            strait_sdk::protocol::NamespaceKind::Organization => self
                .owners
                .contains(&(namespace.login.clone(), login.to_string())),
        };
        let can_create = owner
            || (namespace.kind == strait_sdk::protocol::NamespaceKind::Organization
                && !self
                    .capabilities
                    .no_create
                    .contains(&(namespace.login.clone(), login.to_string())));
        api::Role {
            owner,
            can_create,
            cannot_change_visibility: !owner && self.capabilities.visibility_for_owners,
            tier: self.capabilities.tier.clone().filter(|_| owner),
        }
    }
}

pub(super) async fn permissions(
    State(forge): State<Forge>,
    Segments((owner, name)): Segments<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authenticated(&forge, &headers) {
        return response;
    }
    let state = forge.state();
    let key = (owner, name);
    let Some(repository) = state.repositories.get(&key) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    Json(api::Access {
        id: repository.id,
        issues: !repository.features_off,
        permissions: state.capabilities.permission(&key),
    })
    .into_response()
}
