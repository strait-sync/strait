// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What Strait sets on a replica it created (GL-15, ENG-67): features and forking off, the
//! default branch protected as GitLab protects one, with force pushes allowed for Strait's
//! own, and a link to the source's issues in place of the replica's.
//!
//! GitLab projects have no website field, so the custom issue tracker link is the whole
//! signpost: a source whose issues have no page of their own leaves the replica without
//! one, degraded.

use gitlab::api::common::ProtectedAccessLevel;
use gitlab::api::endpoint_prelude::*;
use gitlab::api::projects::protected_branches::{ProtectBranch, ProtectedBranch, UnprotectBranch};
use serde::Deserialize;
use serde_json::json;
use strait_sdk::protocol::{Outcome, ReplicaKey, ReplicaSettings, Written};

use crate::client::Client;
use crate::projects::{Project, TurnOff, id_of};
use crate::repositories::{built, get};
use crate::written::written;

/// A protected branch, as GitLab answers one.
#[derive(Debug, Deserialize)]
struct Protection {
    allow_force_push: bool,
}

/// Brings the replica's settings to `settings`: the features first, in one edit, then the
/// protection of its default branch, then the issue tracker. Each lands the same twice, so
/// a write cut short is written again whole.
pub(crate) async fn write_settings(
    client: &Client,
    replica: ReplicaKey,
    settings: ReplicaSettings,
) -> Result<Written, Outcome> {
    let id = id_of(&replica)?;
    let turn_off = TurnOff {
        project: id,
        features: settings.features_off,
        forking: settings.forking_off == Some(true),
        lfs: settings.lfs_off == Some(true),
    };
    let project: Project = if turn_off.features || turn_off.forking || turn_off.lfs {
        client.get(&turn_off).await?
    } else {
        get(client, id).await?
    };
    if project.pending_deletion() {
        return Err(Outcome::NotFound);
    }
    if let Some(branch) = &settings.protected_branch {
        protect(client, id, branch).await?;
    }
    let mut degraded = Vec::new();
    if let Some(issues) = &settings.issue_tracker {
        let tracker = CustomIssueTracker {
            project: id,
            issues,
        };
        client.call(&tracker).await?;
    } else if settings.signpost.is_some() {
        degraded.push("signpost".to_string());
    }
    Ok(written(project.key(), Vec::new(), degraded))
}

/// Protects `branch`, which needn't exist yet, for Maintainers to push and merge to, as
/// GitLab protects a default branch, with force pushes allowed. One protected already keeps
/// who may push and merge, and is only opened to force pushes.
pub(crate) async fn protect(client: &Client, id: u64, branch: &str) -> Result<(), Outcome> {
    match protection(client, id, branch).await? {
        Some(protection) if protection.allow_force_push => Ok(()),
        Some(_) => {
            let allow = AllowForcePush {
                project: id,
                branch,
            };
            client.call(&allow).await?;
            Ok(())
        }
        None => {
            let protect = ProtectBranch::builder()
                .project(id)
                .name(branch)
                .push_access_level(ProtectedAccessLevel::Maintainer)
                .merge_access_level(ProtectedAccessLevel::Maintainer)
                .allow_force_push(true)
                .build();
            client.call(&built(protect)?).await?;
            Ok(())
        }
    }
}

/// Whether `branch` is protected by its own name, and open to force pushes.
pub(crate) async fn is_open(client: &Client, id: u64, branch: &str) -> Result<bool, Outcome> {
    let protection = protection(client, id, branch).await?;
    Ok(protection.is_some_and(|protection| protection.allow_force_push))
}

/// Lifts the protection of `branch`; one it has no more is as asked for.
pub(crate) async fn release(client: &Client, id: u64, branch: &str) -> Result<(), Outcome> {
    let unprotect = UnprotectBranch::builder().project(id).name(branch).build();
    match client.call(&built(unprotect)?).await {
        Ok(_) => Ok(()),
        Err(refusal) if refusal.outcome == Outcome::NotFound => Ok(()),
        Err(refusal) => Err(refusal.into()),
    }
}

async fn protection(client: &Client, id: u64, branch: &str) -> Result<Option<Protection>, Outcome> {
    let get = ProtectedBranch::builder().project(id).name(branch).build();
    match client.get(&built(get)?).await {
        Ok(protection) => Ok(Some(protection)),
        Err(refusal) if refusal.outcome == Outcome::NotFound => Ok(None),
        Err(refusal) => Err(refusal.into()),
    }
}

/// `PATCH /projects/:id/protected_branches/:name`, which the `gitlab` crate has no endpoint
/// for: a protected branch opened to force pushes.
#[derive(Debug)]
struct AllowForcePush<'a> {
    project: u64,
    branch: &'a str,
}

impl Endpoint for AllowForcePush<'_> {
    fn method(&self) -> Method {
        Method::PATCH
    }

    fn endpoint(&self) -> Cow<'static, str> {
        let branch = gitlab::api::common::path_escaped(self.branch);
        format!("projects/{}/protected_branches/{branch}", self.project).into()
    }

    fn body(&self) -> Result<Option<(&'static str, Vec<u8>)>, BodyError> {
        JsonParams::into_body(&json!({ "allow_force_push": true }))
    }
}

/// `PUT /projects/:id/integrations/custom-issue-tracker`, which the `gitlab` crate has no
/// endpoint for: the replica's issues link to the source's. GitLab puts an issue's number in
/// place of `:id`. It asks nothing of the source on a push.
#[derive(Debug)]
struct CustomIssueTracker<'a> {
    project: u64,
    /// The page of the source's issues, each at `/<number>` under it.
    issues: &'a str,
}

impl Endpoint for CustomIssueTracker<'_> {
    fn method(&self) -> Method {
        Method::PUT
    }

    fn endpoint(&self) -> Cow<'static, str> {
        format!(
            "projects/{}/integrations/custom-issue-tracker",
            self.project
        )
        .into()
    }

    fn body(&self) -> Result<Option<(&'static str, Vec<u8>)>, BodyError> {
        let issues = self.issues.trim_end_matches('/');
        JsonParams::into_body(&json!({
            "project_url": issues,
            "issues_url": format!("{issues}/:id"),
            "new_issue_url": format!("{issues}/new"),
            "push_events": false,
        }))
    }
}

/// The endpoints written by hand here, for the check against GitLab's API description.
#[cfg(test)]
pub(crate) fn by_hand() -> [Box<dyn Endpoint>; 2] {
    [
        Box::new(AllowForcePush {
            project: 17,
            branch: "main",
        }),
        Box::new(CustomIssueTracker {
            project: 17,
            issues: "https://github.com/acme/widgets/issues",
        }),
    ]
}
