// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Repositories as replicas: a project of the destination group, created, updated and
//! deleted, always by its id once it exists, so that a project that took its path is never
//! touched (GL-14 to GL-20, ENG-32).

use std::time::Duration;

use gitlab::api::common::VisibilityLevel;
use gitlab::api::projects::repository::branches::Branch;
use gitlab::api::projects::{
    ArchiveProject, DeleteProject, EditProject, Project as GetProject, UnarchiveProject,
};
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::Visibility;
use strait_sdk::protocol::{
    Namespace, NamespaceKind, Outcome, ReplicaKey, ReplicaRepository, Unreadable, Written,
};

use crate::client::Client;
use crate::outcome::{OWNER, Refusal};
use crate::probe::Groups;
use crate::projects::{CreateProject, Describe, Project, id_of};
use crate::protections;
use crate::written::written;

/// The longest description GitLab takes, in characters.
pub(crate) const DESCRIPTION_LIMIT: usize = 2000;

/// The longest topic GitLab takes, in characters.
pub(crate) const TOPIC_LIMIT: usize = 255;

/// The pauses before a default branch GitLab doesn't list yet is asked for again: 7 seconds
/// in all, where an idle instance takes under one.
const CATCHING_UP: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];

/// Creates the replica in one request, private unless the item asks for another visibility,
/// which the engine does only for a replica created at its final one (GIT-30), with every
/// feature off when the item asks for it (GL-14).
///
/// GitLab lowers a visibility its group doesn't allow without a word, and it is reported
/// dropped. It creates a SHA-1 repository where its SHA-256 flag is off, without a word
/// too: that project can hold none of the source's objects, so it is deleted, and the
/// format is what the create is refused for.
pub(crate) async fn create(
    client: &Client,
    groups: &Groups,
    repository: ReplicaRepository,
) -> Result<Written, Outcome> {
    let (Some(namespace), Some(object_format)) = (&repository.namespace, repository.object_format)
    else {
        return Err(Outcome::ProtocolError {
            detail: "a repository create names no namespace or object format".into(),
        });
    };
    let created: Project = client
        .get(&CreateProject {
            namespace_id: group(client, groups, namespace).await?,
            path: &repository.name,
            visibility: repository.visibility,
            object_format,
            default_branch: repository.default_branch.as_deref(),
            features_off: repository.features_off == Some(true),
        })
        .await
        .map_err(|refusal| match refusal.outcome {
            // It says no more: with an instance that answers, it is probably a full namespace
            // (GL-42, ADR 0017).
            Outcome::FailedAlone => Outcome::NamespaceFull,
            _ => refused_path(refusal),
        })?;
    if created
        .object_format()?
        .is_some_and(|created| created != object_format)
    {
        let delete = DeleteProject::builder().project(created.id).build();
        client.call(&built(delete)?).await?;
        return Err(Outcome::Validation {
            field: Some("object_format".into()),
        });
    }
    let dropped = other_visibility(&repository, &created);
    Ok(written(created.key(), dropped, Vec::new()))
}

/// The id of the group a namespace names.
async fn group(client: &Client, groups: &Groups, namespace: &Namespace) -> Result<u64, Outcome> {
    if namespace.kind != NamespaceKind::Organization {
        return Err(Outcome::refused(
            "a group: GitLab replicas are projects of one",
        ));
    }
    groups.id(client, &namespace.login).await
}

/// Sets the replica's fields the mask names (GL-15 to GL-17), each in a request of its own
/// but the description and the topics, and in an order that a replica archived or being
/// archived takes: its name and path, unarchiving, its visibility, its description and
/// topics, its default branch, and archiving last.
///
/// A default branch the replica lacks is degraded, as is a description over
/// [`DESCRIPTION_LIMIT`], which is cut, and topics GitLab doesn't take, which are left out.
/// A widening its group doesn't allow leaves the replica as it was, which is fail-closed:
/// its visibility is reported dropped.
pub(crate) async fn update(
    client: &Client,
    replica: ReplicaKey,
    repository: ReplicaRepository,
    mask: &[String],
) -> Result<Written, Outcome> {
    let mask = FieldMask::new(mask);
    let id = id_of(&replica)?;
    let archived = match (mask.has("archived"), repository.archived) {
        (false, _) => None,
        (true, Some(archived)) => Some(archived),
        (true, None) => {
            return Err(Outcome::Validation {
                field: Some("archived".into()),
            });
        }
    };
    let mut answered: Option<Project> = None;
    let (mut dropped, mut degraded) = (Vec::new(), Vec::new());
    if mask.has("name") {
        let name = repository.name.as_str();
        let rename = EditProject::builder()
            .project(id)
            .name(name)
            .path(name)
            .build();
        answered = Some(client.get(&built(rename)?).await.map_err(refused_path)?);
    }
    if archived == Some(false) {
        let unarchive = UnarchiveProject::builder().project(id).build();
        let unarchived = client.get(&built(unarchive)?).await;
        answered = Some(unarchived.map_err(|refusal| refusal.needing(OWNER))?);
    }
    if mask.has("visibility") {
        match set_visibility(client, id, repository.visibility).await? {
            Some(project) => {
                dropped = other_visibility(&repository, &project);
                answered = Some(project);
            }
            None => dropped.push("visibility".to_string()),
        }
    }
    if mask.has("description") || mask.has("topics") {
        let description = repository.description.as_deref().unwrap_or_default();
        let cut: String = description.chars().take(DESCRIPTION_LIMIT).collect();
        let topics = topics(&repository.topics);
        if mask.has("description") && cut.len() != description.len() {
            degraded.push("description".to_string());
        }
        if mask.has("topics") && topics != repository.topics {
            degraded.push("topics".to_string());
        }
        let described = client
            .get(&Describe {
                project: id,
                description: mask.has("description").then_some(cut.as_str()),
                topics: mask.has("topics").then_some(topics.as_slice()),
            })
            .await;
        answered = Some(described.map_err(|refusal: Refusal| {
            if refusal.names("topics") {
                refusal.of_field("topics")
            } else {
                refusal.outcome
            }
        })?);
    }
    if mask.has("default_branch")
        && let Some(branch) = repository.default_branch.as_deref()
    {
        let project = set_default_branch(client, id, branch).await?;
        if project.default_branch.as_deref() != Some(branch) {
            degraded.push("default_branch".to_string());
        }
        answered = Some(project);
    }
    if archived == Some(true) {
        answered = Some(archive(client, id).await?);
    }
    let project = match answered {
        Some(project) => project,
        None => get(client, id).await?,
    };
    if project.pending_deletion() {
        return Err(Outcome::NotFound);
    }
    Ok(written(project.key(), dropped, degraded))
}

/// Deletes the replica (GL-20), at the path it is at now, which the answer names. One GitLab
/// already holds only for its grace is gone. It takes Owner.
pub(crate) async fn delete(client: &Client, replica: ReplicaKey) -> Result<Written, Outcome> {
    let id = id_of(&replica)?;
    let project = get(client, id).await?;
    if project.pending_deletion() {
        return Err(Outcome::NotFound);
    }
    let delete = DeleteProject::builder().project(id).build();
    let deleted = client.call(&built(delete)?).await;
    deleted.map_err(|refusal| refusal.needing(OWNER))?;
    Ok(written(project.key(), Vec::new(), Vec::new()))
}

/// The project of `id`, as GitLab holds it.
pub(crate) async fn get(client: &Client, id: u64) -> Result<Project, Outcome> {
    let get = GetProject::builder().project(id).build();
    Ok(client.get(&built(get)?).await?)
}

/// Archives the project. GitLab refuses to archive one twice: one archived already is as
/// asked for, so that a replayed write lands.
async fn archive(client: &Client, id: u64) -> Result<Project, Outcome> {
    let archive = ArchiveProject::builder().project(id).build();
    match client.get(&built(archive)?).await {
        Ok(project) => Ok(project),
        Err(refusal) if matches!(refusal.outcome, Outcome::Validation { .. }) => {
            let project = get(client, id).await?;
            if project.archived {
                Ok(project)
            } else {
                Err(refusal.of_field("archived"))
            }
        }
        Err(refusal) => Err(refusal.needing(OWNER)),
    }
}

/// Changes the project's visibility, which takes Owner (GL-16). None when GitLab refuses a
/// wider one, for its group or its instance: a narrowing it refuses is its `validation`.
async fn set_visibility(
    client: &Client,
    id: u64,
    visibility: Visibility,
) -> Result<Option<Project>, Outcome> {
    let level = match visibility {
        Visibility::Private => VisibilityLevel::Private,
        Visibility::Internal => VisibilityLevel::Internal,
        Visibility::Public => VisibilityLevel::Public,
    };
    let edit = EditProject::builder().project(id).visibility(level).build();
    match client.get(&built(edit)?).await {
        Ok(project) => Ok(Some(project)),
        Err(refusal) if visibility != Visibility::Private && refusal.names("visibility_level") => {
            Ok(None)
        }
        Err(refusal) if refusal.names("visibility_level") => Err(refusal.of_field("visibility")),
        Err(refusal) => Err(refusal.needing(OWNER)),
    }
}

/// Makes `branch` the project's default, and moves the protection of the default branch to
/// it (GL-15). The new branch is protected first and the old one released before the
/// default changes: GitLab refuses to delete a protected branch, so an old one left
/// protected could never follow its source, and a write cut short anywhere ends the same
/// once it is replayed. Only a protection open to force pushes moves, as Strait leaves one:
/// GitLab's own stays where it is where Strait is told to leave it alone (ENG-67).
///
/// GitLab looks a new default up in a list of branches that it renews in a job of its own
/// after a push, and refuses one it doesn't list yet: a branch the repository has is asked
/// for again until [`CATCHING_UP`] ends, and then fails the write, which comes again next
/// cycle.
async fn set_default_branch(client: &Client, id: u64, branch: &str) -> Result<Project, Outcome> {
    let project = get(client, id).await?;
    if project.default_branch.as_deref() == Some(branch) {
        return Ok(project);
    }
    if let Some(old) = project.default_branch.as_deref()
        && protections::is_open(client, id, old).await?
    {
        protections::protect(client, id, branch).await?;
        protections::release(client, id, old).await?;
    }
    let edit = EditProject::builder()
        .project(id)
        .default_branch(branch)
        .build();
    let edit = built(edit)?;
    let mut pauses = CATCHING_UP.into_iter();
    loop {
        let refusal = match client.get(&edit).await {
            Ok(project) => return Ok(project),
            Err(refusal) => refusal,
        };
        if !matches!(refusal.outcome, Outcome::Validation { .. }) {
            return Err(refusal.into());
        }
        // A branch the replica lacks, refused with the source's other refs, or one GitLab
        // doesn't take: the default stays.
        if !refusal.names("base") || !holds(client, id, branch).await? {
            return Ok(project);
        }
        let Some(pause) = pauses.next() else {
            return Err(Outcome::from(Unreadable::Status { status: 400 }));
        };
        tokio::time::sleep(pause).await;
    }
}

/// Whether the project's repository has `branch`, read from the repository itself.
async fn holds(client: &Client, id: u64, branch: &str) -> Result<bool, Outcome> {
    let read = Branch::builder().project(id).branch(branch).build();
    match client.call(&built(read)?).await {
        Ok(_) => Ok(true),
        Err(refusal) if refusal.outcome == Outcome::NotFound => Ok(false),
        Err(refusal) => Err(refusal.into()),
    }
}

/// An endpoint of the `gitlab` crate, whose builder misses no field it needs.
pub(crate) fn built<T, E>(endpoint: Result<T, E>) -> Result<T, Outcome> {
    endpoint.map_err(|_| Outcome::ProtocolError {
        detail: "a GitLab request misses a field".into(),
    })
}

/// What a create or a rename is refused for: a path another project of the group holds is
/// `path_taken` (GL-19), and one GitLab doesn't take is the name's `validation`.
fn refused_path(refusal: Refusal) -> Outcome {
    if refusal.path_taken() {
        Outcome::PathTaken
    } else if refusal.names("path") || refusal.names("name") {
        refusal.of_field("name")
    } else {
        refusal.outcome
    }
}

/// `visibility`, dropped, when GitLab answered another than the one asked for.
fn other_visibility(repository: &ReplicaRepository, project: &Project) -> Vec<String> {
    if Visibility::from(project.visibility) == repository.visibility {
        Vec::new()
    } else {
        vec!["visibility".to_string()]
    }
}

/// The topics GitLab keeps of `topics`: trimmed, none empty or longer than
/// [`TOPIC_LIMIT`], each once whatever its case.
fn topics(topics: &[String]) -> Vec<String> {
    let mut kept: Vec<String> = Vec::new();
    for topic in topics {
        let topic = topic.trim();
        let valid = !topic.is_empty() && topic.chars().count() <= TOPIC_LIMIT;
        if valid
            && !kept
                .iter()
                .any(|kept| kept.to_lowercase() == topic.to_lowercase())
        {
            kept.push(topic.to_string());
        }
    }
    kept
}

/// The longest path GitLab takes for a project, in characters.
const PATH_LIMIT: usize = 255;

/// The words GitLab keeps for its own pages under a project (`lib/gitlab/path_regex.rb`,
/// v19.6.4), those a path of one segment can be, compared without case.
pub(crate) const RESERVED: [&str; 18] = [
    "badges",
    "blame",
    "blob",
    "builds",
    "commits",
    "create",
    "create_dir",
    "edit",
    "files",
    "find_file",
    "new",
    "preview",
    "raw",
    "refs",
    "tree",
    "update",
    "wikis",
    "-",
];

/// The suffix a reserved word takes.
const SUFFIX: &str = "-repo";

/// The endings GitLab takes for a repository's Git path and a feed, compared without case.
pub(crate) const RESERVED_ENDINGS: [&str; 2] = [".git", ".atom"];

/// The path a source repository named `name` takes on GitLab, by the rule the kit pins
/// (GL-18). GitLab's path is runs of ASCII letters and digits, one `.`, `_` or `-` between
/// two of them. So each run of other characters becomes one: its first, when that is one of
/// the three, and `-` otherwise; one at either end is dropped. The `.` of a `.git` or
/// `.atom` ending becomes a `-`, a path over [`PATH_LIMIT`] is cut to it, and a reserved
/// word gets [`SUFFIX`]. A name with nothing left has no path. The engine checks that a
/// derived path takes no other source repository's name (ENG-66).
pub(crate) fn derive_path(name: &str) -> Result<String, Outcome> {
    let mut derived = String::with_capacity(name.len());
    let mut between: Option<char> = None;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            if let Some(separator) = between.take()
                && !derived.is_empty()
            {
                derived.push(separator);
            }
            derived.push(c);
        } else {
            between.get_or_insert(if matches!(c, '.' | '_' | '-') { c } else { '-' });
        }
    }
    derived.truncate(PATH_LIMIT);
    derived.truncate(derived.trim_end_matches(['.', '_', '-']).len());
    let lower = derived.to_ascii_lowercase();
    if let Some(ending) = RESERVED_ENDINGS
        .iter()
        .find(|ending| lower.ends_with(*ending))
    {
        let dot = derived.len() - ending.len();
        derived.replace_range(dot..=dot, "-");
    }
    if derived.is_empty() {
        return Err(Outcome::Validation {
            field: Some("name".into()),
        });
    }
    if RESERVED.contains(&lower.as_str()) {
        derived.push_str(SUFFIX);
    }
    Ok(derived)
}
