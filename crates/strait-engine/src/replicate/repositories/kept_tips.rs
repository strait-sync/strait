// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Kept tips (GIT-13, GIT-16 to GIT-18): what a drift correction overwrote on a replica,
//! under `refs/strait/overwritten/<ref>/<timestamp>`, and, when a destination opts in, what
//! a source force push or deletion replaced, under `refs/strait/rewritten/`. How they are
//! named, on a replica and in the cache; keeping each once; pruning the oldest before a
//! push would pass a destination's size limit; and expiring them in the daily pass.

use std::path::Path;

use jiff::{SignedDuration, Timestamp};
use strait_sdk::model::Origin;

use super::tracked;
use crate::config::KeepTips;
use crate::git::{Pushed, RefUpdate};
use crate::replicate::{Destination, Run};
use crate::schedule::cadence::LS_REMOTE_INTERVAL;
use crate::store::{DestinationId, RefStore, Refs, Replica};
use crate::{Error, GitError};

impl Destination {
    /// How long a kept tip of `kind` stays on this destination's replicas.
    pub(crate) fn keep(&self, kind: KeptKind) -> Option<SignedDuration> {
        match kind {
            KeptKind::Overwritten => self.keep_overwritten,
            KeptKind::Rewritten => self.keep_rewritten,
        }
    }
}

impl Run<'_> {
    /// Keeps a tip a correction overwrites, once (GIT-13): pushed to the replica under
    /// `refs/strait/overwritten/<ref>/<timestamp>` unless a kept tip of that ref already
    /// points at it there or in the cache, and kept in the cache instead if the forge
    /// refuses pushes to `refs/strait/*`.
    pub(crate) async fn keep_overwritten(
        &mut self,
        destination: &Destination,
        replica: &Replica,
        cache: &Path,
        found: &Refs,
        name: &str,
        tip: &str,
    ) -> Result<(), Error> {
        if destination.keep_overwritten.is_none() {
            return Ok(());
        }
        let prefix = kept_prefix(KeptKind::Overwritten, name);
        let cache_prefix = in_cache(&destination.id, &prefix);
        let in_cache = self.git.refs_under(cache, &cache_prefix).await?;
        if found
            .iter()
            .filter(|(kept, _)| kept.starts_with(&prefix))
            .chain(&in_cache)
            .any(|(_, value)| value == tip)
        {
            return Ok(());
        }
        // The tip's objects are on the replica only: fetched into the cache first.
        let remote = self.replica_remote(destination, replica).await?;
        let incoming = incoming(&destination.id);
        let fetched = self
            .git
            .fetch_ref(cache, &remote.url, remote.auth.as_ref(), name, &incoming)
            .await?;
        drop(remote);
        self.git.set_ref(cache, &incoming, None).await?;
        if fetched != tip {
            return Err(Error::Git(GitError::TipMoved {
                name: name.to_string(),
            }));
        }
        let at = stamp(self.clock.now());
        let kept = format!("{prefix}{at}");
        let backup = RefUpdate {
            name: kept.clone(),
            new: Some(tip.to_string()),
            lease: None,
        };
        let results = self
            .push(destination, cache, replica, std::slice::from_ref(&backup))
            .await?;
        match &results[&kept] {
            Pushed::Done => Ok(()),
            Pushed::Refused(_) => {
                let in_cache = format!("{cache_prefix}{at}");
                self.git.set_ref(cache, &in_cache, Some(tip)).await
            }
            Pushed::Stale => Err(Error::Git(GitError::KeptTipExists { kept })),
        }
    }

    /// The kept tips that keep what a source force push or deletion replaces, when the
    /// destination opts in (GIT-17): one per ref whose update isn't a fast forward, unless a
    /// kept tip of that ref already points at the same commit, be it an overwritten one, there
    /// or in the cache: a correction that couldn't land leaves the ref on the drifted tip
    /// (GIT-13). A tip whose objects the cache doesn't hold can't be pushed, and isn't kept.
    pub(crate) async fn rewritten_backups(
        &mut self,
        destination: &Destination,
        replica: &Replica,
        cache: &Path,
        updates: &[RefUpdate],
    ) -> Result<Vec<RefUpdate>, Error> {
        if destination.keep_rewritten.is_none() {
            return Ok(Vec::new());
        }
        let mut rewritten = Vec::new();
        for update in updates {
            let Some(old) = &update.lease else { continue };
            if !self.git.has_object(cache, old).await? {
                continue;
            }
            let fast_forward = match &update.new {
                None => false,
                Some(_) if update.name.starts_with("refs/tags/") => false,
                Some(new) => self.git.is_ancestor(cache, old, new).await?,
            };
            if !fast_forward {
                rewritten.push((update.name.as_str(), old.clone()));
            }
        }
        if rewritten.is_empty() {
            return Ok(Vec::new());
        }
        let found = self.list_replica(destination, replica).await?;
        let at = stamp(self.clock.now());
        let mut backups = Vec::new();
        for (name, old) in rewritten {
            let prefix = kept_prefix(KeptKind::Rewritten, name);
            let overwritten = kept_prefix(KeptKind::Overwritten, name);
            let in_cache = self
                .git
                .refs_under(cache, &in_cache(&destination.id, &overwritten))
                .await?;
            let kept = found
                .iter()
                .filter(|(kept, _)| kept.starts_with(&prefix) || kept.starts_with(&overwritten))
                .chain(&in_cache)
                .any(|(_, value)| *value == old);
            if !kept {
                backups.push(RefUpdate {
                    name: format!("{prefix}{at}"),
                    new: Some(old),
                    lease: None,
                });
            }
        }
        Ok(backups)
    }

    /// Before a push could take a replica past the destination's size limit, prunes the
    /// oldest kept tips until it fits, and reports it (GIT-18). The size is the cache's,
    /// on disk, of every object reachable from what the replica will hold, and the LFS
    /// objects those name if it takes them (GIT-26). Whether the replica then fits: when it
    /// wouldn't even with every kept tip pruned, none is, and its refs fall behind (GIT-26).
    pub(crate) async fn prune_for_size(
        &mut self,
        destination: &Destination,
        replica: &Replica,
        cache: &Path,
        source: &Refs,
    ) -> Result<bool, Error> {
        let Some(limit) = destination.size_limit else {
            return Ok(true);
        };
        let found = self.list_replica(destination, replica).await?;
        let mut kept: Vec<(KeptTip, &String)> = found
            .iter()
            .filter_map(|(name, value)| Some((KeptTip::parse(name)?, value)))
            .collect();
        kept.sort_by_key(|(tip, _)| tip.at);
        let mut base: Vec<&str> = source.values().map(String::as_str).collect();
        base.extend(
            found
                .iter()
                .filter(|(name, _)| !tracked(name) && KeptTip::parse(name).is_none())
                .map(|(_, value)| value.as_str()),
        );
        let all: Vec<&str> = base
            .iter()
            .copied()
            .chain(kept.iter().map(|(_, value)| value.as_str()))
            .collect();
        if self.replica_size(cache, &all, replica.lfs).await? <= limit {
            return Ok(true);
        }
        // No kept tip is pruned for a push that still wouldn't fit.
        if kept.is_empty() || self.replica_size(cache, &base, replica.lfs).await? > limit {
            return Ok(false);
        }
        let mut pruned = Vec::new();
        while !kept.is_empty() {
            let tips: Vec<&str> = base
                .iter()
                .copied()
                .chain(kept.iter().map(|(_, value)| value.as_str()))
                .collect();
            if self.replica_size(cache, &tips, replica.lfs).await? <= limit {
                break;
            }
            let (oldest, value) = kept.remove(0);
            pruned.push(RefUpdate {
                name: oldest.name,
                new: None,
                lease: Some(value.clone()),
            });
        }
        if !self.ready(destination).await? {
            return Ok(false);
        }
        let results = self.push(destination, cache, replica, &pruned).await?;
        let done = pruned
            .iter()
            .filter(|update| results.get(&update.name) == Some(&Pushed::Done))
            .count();
        self.report.tips_pruned += done;
        tracing::warn!(
            repository = %replica.key.key,
            destination = %destination.id.destination,
            pruned = done,
            "the oldest kept tips were pruned, so that the replica stays within the \
             destination's size limit"
        );
        Ok(true)
    }

    /// Deletes the kept tips past their time on a replica, and in the cache, in the daily
    /// listing of its refs (GIT-16, GIT-17, GIT-18). A kind the destination keeps none of
    /// is past its time at once.
    pub(crate) async fn expire_tips(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        replica: &Replica,
    ) -> Result<(), Error> {
        let now = self.clock.now();
        let due = self
            .store
            .tips_checked(origin, &destination.id)?
            .is_none_or(|checked| now.duration_since(checked) >= LS_REMOTE_INTERVAL);
        if !due {
            return Ok(());
        }
        // A kind turned off keeps no new tip, and its kept ones expire as they would have
        // by default: a configuration change never deletes a backup at once.
        let expired = |name: &str| {
            KeptTip::parse(name).is_some_and(|tip| {
                let keep = destination.keep(tip.kind).unwrap_or(KeepTips::DEFAULT);
                now.duration_since(tip.at) >= keep
            })
        };
        let found = self.list_replica(destination, replica).await?;
        let deletions: Vec<RefUpdate> = found
            .iter()
            .filter(|(name, _)| expired(name))
            .map(|(name, value)| RefUpdate {
                name: name.clone(),
                new: None,
                lease: Some(value.clone()),
            })
            .collect();
        let cache = self.cache(origin);
        if !deletions.is_empty() {
            if !self.ready(destination).await? {
                return Ok(());
            }
            let results = self.push(destination, &cache, replica, &deletions).await?;
            for deletion in &deletions {
                if results.get(&deletion.name) != Some(&Pushed::Done) {
                    tracing::warn!(
                        repository = %origin.key,
                        destination = %destination.id.destination,
                        r#ref = %deletion.name,
                        "an expired kept tip wasn't deleted from the replica"
                    );
                }
            }
        }
        if cache.join("HEAD").exists() {
            let root = cache_root(&destination.id);
            for name in self.git.refs_under(&cache, &root).await?.into_keys() {
                if on_replica(&destination.id, &name).is_some_and(|kept| expired(&kept)) {
                    self.git.set_ref(&cache, &name, None).await?;
                }
            }
        }
        self.store.mark_tips_checked(origin, &destination.id, now)?;
        Ok(())
    }
}

/// Where a correction brings a replica's tip into the cache, for as long as it is kept:
/// each destination's queue has its own, as they share the cache.
fn incoming(destination: &DestinationId) -> String {
    format!(
        "refs/strait/arriving/{}/{}",
        destination.sync, destination.destination
    )
}

/// The kinds of kept tips (GIT-16, GIT-17).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeptKind {
    /// What a drift correction overwrote on a replica.
    Overwritten,
    /// What a source force push or deletion replaced.
    Rewritten,
}

impl KeptKind {
    fn as_str(self) -> &'static str {
        match self {
            KeptKind::Overwritten => "overwritten",
            KeptKind::Rewritten => "rewritten",
        }
    }
}

/// A kept tip, by its ref name: `refs/strait/<kind>/<ref>/<timestamp>`, the ref without its
/// `refs/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KeptTip {
    pub(crate) name: String,
    pub(crate) kind: KeptKind,
    /// The branch or tag it kept a tip of.
    pub(crate) of: String,
    pub(crate) at: Timestamp,
}

impl KeptTip {
    /// The kept tip `name` is, if it is one.
    pub(crate) fn parse(name: &str) -> Option<KeptTip> {
        let rest = name.strip_prefix("refs/strait/")?;
        let (kind, rest) = rest.split_once('/')?;
        let kind = [KeptKind::Overwritten, KeptKind::Rewritten]
            .into_iter()
            .find(|candidate| candidate.as_str() == kind)?;
        let (of, at) = rest.rsplit_once('/')?;
        let at = jiff::civil::DateTime::strptime("%Y%m%dT%H%M%SZ", at)
            .ok()?
            .to_zoned(jiff::tz::TimeZone::UTC)
            .ok()?
            .timestamp();
        Some(KeptTip {
            name: name.to_string(),
            kind,
            of: format!("refs/{of}"),
            at,
        })
    }
}

/// `refs/strait/<kind>/<ref>/`, the ref without its `refs/`, under which each kept tip of
/// `name` is named by its timestamp.
fn kept_prefix(kind: KeptKind, name: &str) -> String {
    format!(
        "refs/strait/{}/{}/",
        kind.as_str(),
        name.strip_prefix("refs/").unwrap_or(name)
    )
}

/// Whether `kept`, a kept tip's name, keeps what a source rewrite replaced on the ref
/// `name`, rather than on a ref under it.
pub(crate) fn keeps_rewritten(kept: &str, name: &str) -> bool {
    kept.strip_prefix(&kept_prefix(KeptKind::Rewritten, name))
        .is_some_and(|at| !at.contains('/'))
}

/// Where the cache keeps a destination's tips when its forge refuses `refs/strait/*`
/// (GIT-13): `refs/strait/kept/<sync>/<destination>/`, then the kept tip's name after
/// `refs/strait/`. The cache serves every destination of the source repository, and each
/// keeps its tips for its own time.
fn cache_root(destination: &DestinationId) -> String {
    format!(
        "refs/strait/kept/{}/{}/",
        destination.sync, destination.destination
    )
}

/// The name the cache keeps a ref of Strait's under for `destination`, given its name on
/// the replica, `refs/strait/<rest>`: the inverse of [`on_replica`].
pub(crate) fn in_cache(destination: &DestinationId, name: &str) -> String {
    let rest = name.strip_prefix("refs/strait/").unwrap_or(name);
    format!("{}{rest}", cache_root(destination))
}

/// The name a ref the cache keeps for `destination` has on its replica, if the cache keeps
/// it for that destination: how a tip kept in the cache is matched, expired or purged as
/// the replica would hold it.
pub(crate) fn on_replica(destination: &DestinationId, name: &str) -> Option<String> {
    name.strip_prefix(&cache_root(destination))
        .map(|rest| format!("refs/strait/{rest}"))
}

/// A kept tip's timestamp, as its ref name ends: `20261213T101500Z`, in UTC.
fn stamp(at: Timestamp) -> String {
    at.strftime("%Y%m%dT%H%M%SZ").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rewritten_tip_belongs_to_its_own_ref_only() {
        let kept = "refs/strait/rewritten/heads/a/20261213T101500Z";
        assert!(keeps_rewritten(kept, "refs/heads/a"));
        assert!(!keeps_rewritten(kept, "refs/heads/b"));
        assert!(!keeps_rewritten(
            "refs/strait/rewritten/heads/a/b/20261213T101500Z",
            "refs/heads/a"
        ));
        assert!(!keeps_rewritten(
            "refs/strait/overwritten/heads/a/20261213T101500Z",
            "refs/heads/a"
        ));
    }

    #[test]
    fn a_kept_tip_is_named_by_its_kind_its_ref_and_its_time_in_utc() {
        let at = Timestamp::from_second(1_780_000_000).unwrap();
        let name = format!(
            "{}{}",
            kept_prefix(KeptKind::Overwritten, "refs/heads/feature/x"),
            stamp(at)
        );
        assert_eq!(
            name,
            "refs/strait/overwritten/heads/feature/x/20260528T202640Z"
        );
        assert_eq!(
            KeptTip::parse(&name),
            Some(KeptTip {
                name: name.clone(),
                kind: KeptKind::Overwritten,
                of: "refs/heads/feature/x".into(),
                at,
            })
        );
        let rewritten = KeptTip::parse("refs/strait/rewritten/tags/v1/20260528T202640Z").unwrap();
        assert_eq!(
            (rewritten.kind, rewritten.of.as_str()),
            (KeptKind::Rewritten, "refs/tags/v1")
        );
        for not_kept in [
            "refs/strait/replica",
            "refs/strait/arriving/main/home",
            "refs/strait/overwritten/heads/main",
            "refs/strait/overwritten/heads/main/yesterday",
            "refs/strait/elsewhere/heads/main/20260528T202640Z",
            "refs/heads/main",
        ] {
            assert_eq!(KeptTip::parse(not_kept), None, "{not_kept}");
        }
    }
}
