// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `strait refs purge <repo> (--ref <ref> | --commit <sha>)` (GIT-19): deletes every
//! matching `refs/strait/*` ref of one repository, on each destination's replica and in the
//! cache, and never `refs/strait/replica`. It runs in two steps, so that the command prints
//! exactly what it will delete before it deletes anything (CLI-21): [`plan`] lists, and
//! [`purge`] deletes what the plan lists, each ref under a lease naming the value listed.
//!
//! The destination keeps the objects until its own garbage collection: a purge deletes
//! Strait's refs, never the objects, a stated limit.

use std::collections::BTreeMap;
use std::path::Path;

use crate::address::{self, Repository};
use crate::config::Config;
use crate::git::{MARKER_REF, Pushed, RefUpdate};
use crate::pacing::Pacing;
use crate::replicate::Run;
use crate::replicate::repositories::copy_of;
use crate::replicate::repositories::kept_tips::{KeptTip, on_replica};
use crate::store::{DestinationId, RepositoryStore};
use crate::sync_log::{Entry, Kind};
use crate::{DataDir, Error, Registry};

/// What a purge deletes: the kept tips of one branch or tag, or every ref of Strait's that
/// reaches one commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selector {
    /// A branch or a tag: `main`, `heads/main` or `refs/heads/main`. A bare name names the
    /// branch and the tag of that name.
    Ref(String),
    /// A commit, by at least 7 hexadecimal digits of its id: every ref of Strait's that
    /// points at it, or at a commit that has it in its history, since a purge is how a
    /// leaked commit is taken off the replicas.
    Commit(String),
}

impl Selector {
    /// A commit selector, refused unless it is at least 7 hexadecimal digits.
    pub fn commit(id: &str) -> Result<Selector, Error> {
        if id.len() < 7 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(Error::Usage(format!(
                "--commit takes at least 7 hexadecimal digits of a commit id, not {id:?}"
            )));
        }
        Ok(Selector::Commit(id.to_ascii_lowercase()))
    }

    /// Whether the ref `name` of Strait's, which points at `value`, is to be deleted.
    /// `name` is as a replica holds it, `refs/strait/<kind>/<ref>/<timestamp>`. A commit is
    /// looked up in the cache, whose fetches hold what the replicas' kept tips reach; a
    /// tip whose objects the cache lacks matches by its own id only.
    async fn matches(
        &self,
        run: &Run<'_>,
        cache: &Path,
        name: &str,
        value: &str,
    ) -> Result<bool, Error> {
        if !strait_ref(name) {
            return Ok(false);
        }
        Ok(match self {
            Selector::Commit(id) => {
                if value.starts_with(id.as_str()) {
                    return Ok(true);
                }
                if !cache.join("HEAD").exists() || !run.git.has_object(cache, value).await? {
                    return Ok(false);
                }
                match run.git.resolve_commit(cache, id).await? {
                    Some(commit) => run.git.is_ancestor(cache, &commit, value).await?,
                    None => false,
                }
            }
            Selector::Ref(of) => KeptTip::parse(name).is_some_and(|tip| {
                let candidates = match of.strip_prefix("refs/") {
                    Some(_) => vec![of.clone()],
                    None if of.starts_with("heads/") || of.starts_with("tags/") => {
                        vec![format!("refs/{of}")]
                    }
                    None => vec![format!("refs/heads/{of}"), format!("refs/tags/{of}")],
                };
                candidates.contains(&tip.of)
            }),
        })
    }
}

/// Where a ref to delete is.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Place {
    /// On the replica a destination of a sync holds.
    Replica { sync: String, destination: String },
    /// In the repository's bare cache.
    Cache,
}

/// One ref a purge deletes, and the value it was listed at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub place: Place,
    pub name: String,
    pub value: String,
}

/// What a purge would delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub repository: Repository,
    pub targets: Vec<Target>,
}

/// What a purge did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Purged {
    pub deleted: usize,
    /// Targets a destination refused, or that moved since they were listed: not deleted.
    pub kept: Vec<Target>,
}

/// Lists the refs of Strait's that match `selector`, for the repository `address` names,
/// on each replica of it and in its cache. Deletes nothing.
pub async fn plan(
    config: &Config,
    data: &DataDir,
    registry: &Registry,
    pacing: &Pacing,
    address: &str,
    selector: &Selector,
) -> Result<Plan, Error> {
    let mut run = Run::open(config, data, registry, pacing).await?;
    let repository = address::resolve(&run.store, address)?;
    let origin = &repository.origin;
    let cache = run.cache(origin);
    let mut targets = Vec::new();
    for (key, name) in destinations(config) {
        let id = DestinationId {
            sync: key.clone(),
            destination: name.clone(),
        };
        let Some(replica) = run.store.replica(origin, &id)? else {
            continue;
        };
        let destination = run.destination(&key, &name)?;
        for (ref_name, value) in run.list_replica(&destination, &replica).await? {
            if selector.matches(&run, &cache, &ref_name, &value).await? {
                targets.push(Target {
                    place: Place::Replica {
                        sync: key.clone(),
                        destination: name.clone(),
                    },
                    name: ref_name,
                    value,
                });
            }
        }
    }
    if cache.join("HEAD").exists() {
        let ids: Vec<DestinationId> = destinations(config)
            .map(|(sync, destination)| DestinationId { sync, destination })
            .collect();
        for (ref_name, value) in run.git.refs_under(&cache, "refs/strait/").await? {
            // A tip kept in the cache for a destination is matched as the replica would
            // hold it.
            let as_on_replica = ids
                .iter()
                .find_map(|id| on_replica(id, &ref_name))
                .unwrap_or_else(|| ref_name.clone());
            if strait_ref(&ref_name)
                && selector
                    .matches(&run, &cache, &as_on_replica, &value)
                    .await?
            {
                targets.push(Target {
                    place: Place::Cache,
                    name: ref_name,
                    value,
                });
            }
        }
    }
    Ok(Plan {
        repository,
        targets,
    })
}

/// Deletes what `plan` lists: on each replica in one push, each ref under a lease naming the
/// value listed, and in the cache. Each ref gets a `ref purge` entry in the sync log, written
/// before it is deleted (ENG-86, ST-25).
pub async fn purge(
    config: &Config,
    data: &DataDir,
    registry: &Registry,
    pacing: &Pacing,
    plan: &Plan,
) -> Result<Purged, Error> {
    let mut run = Run::open(config, data, registry, pacing).await?;
    let origin = &plan.repository.origin;
    let cache = run.cache(origin);
    let mut by_place: BTreeMap<&Place, Vec<&Target>> = BTreeMap::new();
    for target in &plan.targets {
        by_place.entry(&target.place).or_default().push(target);
    }
    let mut purged = Purged::default();
    for (place, targets) in by_place {
        let copy = match place {
            Place::Replica { sync, destination } => {
                let id = DestinationId {
                    sync: sync.clone(),
                    destination: destination.clone(),
                };
                let replica = run.store.replica(origin, &id)?.ok_or_else(|| {
                    Error::Usage(format!(
                        "{} has no replica on {sync}.{destination} any more",
                        plan.repository.name
                    ))
                })?;
                Some((run.destination(sync, destination)?, replica))
            }
            Place::Cache => None,
        };
        for target in &targets {
            let entry = Entry {
                origin: Some(origin.clone()),
                copy: copy
                    .as_ref()
                    .map(|(destination, replica)| copy_of(destination, replica)),
                r#ref: Some(target.name.clone()),
                before: Some(target.value.clone()),
                ..Entry::new(Kind::RefPurge, run.clock.now())
            };
            run.log.append(&entry).map_err(Error::Log)?;
        }
        match &copy {
            Some((destination, replica)) => {
                let deletions: Vec<RefUpdate> = targets
                    .iter()
                    .map(|target| RefUpdate {
                        name: target.name.clone(),
                        new: None,
                        lease: Some(target.value.clone()),
                    })
                    .collect();
                // An archived replica is unarchived for the deletion, and archived again
                // after it, landed or not (ENG-25).
                run.open_write(destination, origin);
                let pushed = run.push(destination, &cache, replica, &deletions).await;
                run.close_write(destination).await?;
                let results = pushed?;
                for target in targets {
                    if results.get(&target.name) == Some(&Pushed::Done) {
                        purged.deleted += 1;
                    } else {
                        purged.kept.push(target.clone());
                    }
                }
            }
            None => {
                for target in targets {
                    run.git.set_ref(&cache, &target.name, None).await?;
                    purged.deleted += 1;
                }
            }
        }
    }
    Ok(purged)
}

/// Every destination of every sync in the configuration, by sync key and destination key.
fn destinations(config: &Config) -> impl Iterator<Item = (String, String)> + '_ {
    config.syncs.iter().flat_map(|(key, sync)| {
        sync.destinations
            .keys()
            .map(move |name| (key.clone(), name.clone()))
    })
}

/// A ref of Strait's that a purge may delete: under `refs/strait/`, and never the
/// repository marker (GIT-19).
fn strait_ref(name: &str) -> bool {
    name.starts_with("refs/strait/") && name != MARKER_REF
}
