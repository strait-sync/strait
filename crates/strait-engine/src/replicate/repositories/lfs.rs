// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A replica's LFS objects: downloaded once into the cache, within the LFS allowance of the
//! source namespace, and uploaded to the replica before any ref that needs them (GIT-21 to
//! GIT-23).
//!
//! The allowance is counted from the sizes the pointer files state, before downloading
//! (GIT-22). `git-lfs` downloads every object a tip's history reaches that the cache lacks,
//! so that is what a ref is charged: once the cache holds the objects of a replica's
//! history, a new tip is charged for its own commits' objects only. A ref the allowance
//! can't cover this month waits for the next, reported, and so does one whose objects the
//! source can't serve: a ref is pushed only once the replica holds every object it needs,
//! never as pointers alone (GIT-23). Uploads go by oid, the objects the new tips reach and
//! the values Strait pushed don't: those are on the replica already.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use jiff::tz::TimeZone;
use strait_sdk::protocol::{Side, Swept};

use super::tracked;
use crate::Error;
use crate::git::{RefUpdate, lfs_held};
use crate::replicate::{Connected, Destination, Run, path_of};
use crate::store::{LfsMonth, LfsStore, Refs, Replica};

/// The refs whose LFS objects the cache holds, out of the ones asked about, and the others.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Downloaded {
    /// Every LFS object their history reaches is in the cache.
    pub(super) ready: BTreeSet<String>,
    /// Their objects are over what is left of this month's allowance.
    pub(super) over_allowance: BTreeSet<String>,
    /// The source didn't serve some of their objects.
    pub(super) unserved: BTreeSet<String>,
}

/// What the LFS step left for a replica's refs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct LfsWait {
    /// Some of its refs wait for the allowance of a coming month.
    pub(crate) allowance: bool,
    /// Some of its refs wait on objects the source didn't serve, or the replica didn't
    /// take.
    pub(crate) objects: bool,
}

impl LfsWait {
    pub(crate) fn any(self) -> bool {
        self.allowance || self.objects
    }
}

impl Run<'_> {
    /// Uploads to the replica the LFS objects the new tips of `updates` need before they
    /// are pushed, downloading into the cache those it lacks, and takes out of `updates`
    /// every ref whose objects aren't all on the replica: those wait, reported. Deletions
    /// always go. A replica that takes no LFS objects gets its pointers as plain files.
    pub(super) async fn copy_lfs(
        &mut self,
        (source, swept): (&Connected, &Swept),
        destination: &Destination,
        replica: &Replica,
        pushed: &Refs,
        updates: &mut Vec<RefUpdate>,
    ) -> Result<LfsWait, Error> {
        if !replica.lfs {
            return Ok(LfsWait::default());
        }
        let origin = &swept.repository.origin;
        let cache = self.cache(origin);
        let tips = ordered(
            swept.repository.default_branch.as_deref(),
            updates
                .iter()
                .filter_map(|update| Some((update.name.as_str(), update.new.as_deref()?))),
        );
        if tips.is_empty() {
            return Ok(LfsWait::default());
        }
        let downloaded = self
            .download_lfs((source, swept), &destination.id.sync, &cache, &tips)
            .await?;
        let mut wait = LfsWait {
            allowance: !downloaded.over_allowance.is_empty(),
            objects: !downloaded.unserved.is_empty(),
        };
        let mut ready = downloaded.ready;
        if !ready.is_empty() {
            let ready_tips: Vec<&str> = tips
                .iter()
                .filter(|(name, _)| ready.contains(*name))
                .map(|(_, tip)| *tip)
                .collect();
            // What Strait pushed of the replica's branches and tags is there with its
            // objects; a value the cache no longer holds is skipped, its objects sent again,
            // which the replica takes as held.
            let held: Vec<&str> = pushed
                .iter()
                .filter(|(name, _)| tracked(name))
                .map(|(_, value)| value.as_str())
                .collect();
            let wanted = self.git.lfs_objects(&cache, &ready_tips, &held).await?;
            if !wanted.is_empty() {
                let oids: Vec<&str> = wanted.keys().map(String::as_str).collect();
                let remote = destination
                    .connected
                    .git_remote(&replica.key.path, Side::Destination)
                    .await?;
                let complaint = self
                    .git
                    .lfs_push(&cache, &remote.url, remote.auth.as_ref(), &oids)
                    .await?;
                drop(remote);
                if let Some(complaint) = complaint {
                    tracing::warn!(
                        repository = %origin.key,
                        destination = %destination.id.destination,
                        refs = ready.len(),
                        "the replica's refs wait: their LFS objects weren't uploaded: \
                         {complaint}"
                    );
                    wait.objects = true;
                    ready.clear();
                }
            }
        }
        let waiting = tips.len() - ready.len();
        if waiting > 0 {
            if wait.allowance {
                self.report.lfs_waiting += 1;
            }
            if wait.objects {
                self.report.lfs_missing += 1;
            }
            // Tried again by the next cycle: the source's tips still differ.
            self.left_owed();
        }
        updates.retain(|update| update.new.is_none() || ready.contains(&update.name));
        Ok(wait)
    }

    /// Downloads into the cache the LFS objects the history of each of `tips` reaches that
    /// it lacks, in their order, as far as the allowance of the source namespace goes this
    /// month (GIT-22): a ref whose objects don't fit what is left waits, and the next ones
    /// may still fit; one whose objects take more than a whole month's allowance waits for
    /// a larger one. Each download is counted before it starts; what the source didn't
    /// serve is given back.
    pub(super) async fn download_lfs(
        &mut self,
        (source, swept): (&Connected, &Swept),
        sync: &str,
        cache: &Path,
        tips: &[(&str, &str)],
    ) -> Result<Downloaded, Error> {
        let sync_config = &self.config.syncs[sync];
        let namespace = sync_config.source.namespace().login;
        let allowance = sync_config.lfs_allowance;
        let month = billing_month(self.clock.now());
        let month = LfsMonth {
            instance: &source.instance,
            namespace: &namespace,
            month: &month,
        };
        let left = allowance.saturating_sub(self.store.lfs_spent(&month)?);
        let all: Vec<&str> = tips.iter().map(|(_, tip)| *tip).collect();
        let missing = self.missing_lfs(cache, &all).await?;
        let mut downloaded = Downloaded::default();
        let mut over_any_month = 0;
        let (planned, fetched) = if total(&missing) <= left {
            let names = tips.iter().map(|(name, _)| name.to_string()).collect();
            (missing, names)
        } else {
            let mut planned = BTreeMap::new();
            let mut fetched = BTreeSet::new();
            for (name, tip) in tips {
                let mut needs = self.missing_lfs(cache, &[tip]).await?;
                needs.retain(|oid, _| !planned.contains_key(oid));
                if total(&planned).saturating_add(total(&needs)) <= left {
                    planned.extend(needs);
                    fetched.insert(name.to_string());
                } else {
                    if total(&needs) > allowance {
                        over_any_month += 1;
                    }
                    downloaded.over_allowance.insert(name.to_string());
                }
            }
            (planned, fetched)
        };
        if over_any_month > 0 {
            tracing::warn!(
                repository = %swept.repository.origin.key,
                namespace = %namespace,
                refs = over_any_month,
                allowance,
                "refs wait for a larger LFS allowance: their LFS objects take more than the \
                 source namespace's whole monthly allowance, `lfs_allowance`"
            );
        }
        if downloaded.over_allowance.len() > over_any_month {
            tracing::warn!(
                repository = %swept.repository.origin.key,
                namespace = %namespace,
                month = %month.month,
                refs = downloaded.over_allowance.len() - over_any_month,
                "refs wait for next month: their LFS objects are over what is left of the \
                 source namespace's LFS allowance"
            );
        }
        if !planned.is_empty() {
            let bytes = total(&planned);
            self.store.charge_lfs(&month, bytes)?;
            let fetch: Vec<&str> = tips
                .iter()
                .filter(|(name, _)| fetched.contains(*name))
                .map(|(_, tip)| *tip)
                .collect();
            let remote = source
                .git_remote(&path_of(&swept.repository), Side::Source)
                .await?;
            let complaint = self
                .git
                .lfs_fetch(cache, &remote.url, remote.auth.as_ref(), &fetch)
                .await;
            drop(remote);
            let unserved: BTreeMap<&String, &u64> = planned
                .iter()
                .filter(|(oid, _)| !lfs_held(cache, oid))
                .collect();
            let given_back = unserved
                .values()
                .fold(0u64, |sum, size| sum.saturating_add(**size));
            self.store.refund_lfs(&month, given_back)?;
            self.report.lfs_downloaded = self
                .report
                .lfs_downloaded
                .saturating_add(bytes.saturating_sub(given_back));
            let complaint = complaint?;
            if !unserved.is_empty() {
                tracing::warn!(
                    repository = %swept.repository.origin.key,
                    objects = unserved.len(),
                    "LFS objects weren't downloaded from the source: {}",
                    complaint.as_deref().unwrap_or("git-lfs didn't say why")
                );
            }
            if unserved.is_empty() {
                downloaded.ready = fetched;
            } else {
                for (name, tip) in tips.iter().filter(|(name, _)| fetched.contains(*name)) {
                    if self.missing_lfs(cache, &[tip]).await?.is_empty() {
                        downloaded.ready.insert(name.to_string());
                    } else {
                        downloaded.unserved.insert(name.to_string());
                    }
                }
            }
        } else {
            downloaded.ready = fetched;
        }
        Ok(downloaded)
    }

    /// The LFS objects the history of `tips` reaches that the cache doesn't hold, by oid,
    /// with the sizes their pointers state.
    async fn missing_lfs(
        &self,
        cache: &Path,
        tips: &[&str],
    ) -> Result<BTreeMap<String, u64>, Error> {
        let mut objects = self.git.lfs_objects(cache, tips, &[]).await?;
        objects.retain(|oid, _| !lfs_held(cache, oid));
        Ok(objects)
    }
}

/// `refs`, the default branch first, then by name: the default branch is the one a
/// replica is read by, and the one the allowance goes to first.
pub(super) fn ordered<'a>(
    default_branch: Option<&str>,
    refs: impl Iterator<Item = (&'a str, &'a str)>,
) -> Vec<(&'a str, &'a str)> {
    let default = default_branch.map(|branch| format!("refs/heads/{branch}"));
    let mut refs: Vec<(&str, &str)> = refs.collect();
    refs.sort_by_key(|(name, _)| (Some(*name) != default.as_deref(), *name));
    refs
}

/// The billing month the allowance counts `now` in: the calendar month in UTC, as
/// `YYYY-MM`.
pub(crate) fn billing_month(now: jiff::Timestamp) -> String {
    now.to_zoned(TimeZone::UTC).strftime("%Y-%m").to_string()
}

/// What `objects` take together, by their pointers: a sum past `u64` is over any
/// allowance.
fn total(objects: &BTreeMap<String, u64>) -> u64 {
    objects
        .values()
        .fold(0u64, |sum, size| sum.saturating_add(*size))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_branch_comes_first_then_refs_by_name() {
        let refs = [
            ("refs/tags/v1", "a"),
            ("refs/heads/main", "b"),
            ("refs/heads/feature", "c"),
        ];
        assert_eq!(
            ordered(Some("main"), refs.into_iter()),
            [
                ("refs/heads/main", "b"),
                ("refs/heads/feature", "c"),
                ("refs/tags/v1", "a"),
            ]
        );
        assert_eq!(
            ordered(None, refs.into_iter())[0],
            ("refs/heads/feature", "c")
        );
    }

    #[test]
    fn the_billing_month_is_the_calendar_month_in_utc() {
        let at = |text: &str| text.parse::<jiff::Timestamp>().unwrap();
        assert_eq!(billing_month(at("2026-12-31T23:59:59Z")), "2026-12");
        assert_eq!(billing_month(at("2027-01-01T00:00:00Z")), "2027-01");
        assert_eq!(billing_month(at("2026-12-31T23:30:00-01:00")), "2027-01");
    }
}
