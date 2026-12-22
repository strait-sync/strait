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
use strait_sdk::model::Origin;
use strait_sdk::protocol::{Side, Swept};

use super::{copy_of, tracked};
use crate::Error;
use crate::git::{RefUpdate, lfs_held};
use crate::replicate::{Connected, Destination, Run, path_of};
use crate::store::{DestinationId, LfsMonth, LfsStore, Refs, Replica, RepositoryStore};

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

/// What a round of LFS downloads takes, and what it leaves of each ref.
#[derive(Debug, Default)]
struct Plan {
    /// The objects charged, by oid, with the sizes their pointers state.
    objects: BTreeMap<String, u64>,
    /// What `git-lfs` is asked for: tips, and commits of the refs that wait.
    fetch: Vec<String>,
    /// The refs whose every object comes.
    whole: BTreeSet<String>,
    /// The refs over what is left of the allowance, some of whose history may come.
    deferred: BTreeSet<String>,
    /// The refs that need an object the source didn't serve.
    blocked: BTreeSet<String>,
    /// Of the deferred, those whose objects take more than a whole month's allowance and
    /// land month by month, and those a commit holds back that no month's allowance takes.
    over_a_month: usize,
    stuck: usize,
}

/// What the LFS step left for a replica's refs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct LfsWait {
    /// Some of its refs wait for the allowance of a coming month.
    pub(crate) allowance: bool,
    /// Some of its refs wait on objects the source didn't serve, or the replica didn't
    /// take.
    pub(crate) missing: bool,
}

impl LfsWait {
    pub(crate) fn any(self) -> bool {
        self.allowance || self.missing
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
            missing: !downloaded.unserved.is_empty(),
        };
        let mut ready = downloaded.ready;
        // What Strait pushed of the replica's branches and tags is there with its objects;
        // a value the cache no longer holds is skipped, its objects sent again, which the
        // replica takes as held.
        let held: Vec<&str> = tracked_values(pushed);
        let ready_tips: Vec<(&str, &str)> = tips
            .iter()
            .copied()
            .filter(|(name, _)| ready.contains(*name))
            .collect();
        let all: Vec<&str> = ready_tips.iter().map(|(_, tip)| *tip).collect();
        let wanted = match all.is_empty() {
            true => BTreeMap::new(),
            false => self.git.lfs_objects(&cache, &all, &held).await?,
        };
        if !wanted.is_empty() {
            let oids: Vec<&str> = wanted.keys().map(String::as_str).collect();
            let remote = destination
                .connected
                .git_remote(&replica.key.path, Side::Destination)
                .await?;
            let uploaded = self
                .git
                .lfs_push(&cache, &remote.url, remote.auth.as_ref(), &oids)
                .await?;
            drop(remote);
            if !uploaded {
                // Which objects landed isn't known: only the refs that need none go.
                let mut needing_none = BTreeSet::new();
                for (name, tip) in &ready_tips {
                    if self
                        .git
                        .lfs_objects(&cache, &[tip], &held)
                        .await?
                        .is_empty()
                    {
                        needing_none.insert(name.to_string());
                    }
                }
                tracing::warn!(
                    repository = %origin.key,
                    destination = %destination.id.destination,
                    refs = ready.len() - needing_none.len(),
                    "refs wait: the replica didn't take the LFS objects they need"
                );
                wait.missing = true;
                ready = needing_none;
            }
        }
        if ready.len() < tips.len() {
            if wait.allowance {
                self.report.lfs_waiting += 1;
            }
            if wait.missing {
                self.report.lfs_missing += 1;
            }
            // Tried again by the next cycle: the source's tips still differ.
            self.left_owed();
        }
        updates.retain(|update| update.new.is_none() || ready.contains(&update.name));
        Ok(wait)
    }

    /// Once a lost cache is fetched again, downloads again the LFS objects of the branches
    /// and tags it fetched, against the allowance, when a replica of `sync` takes them
    /// (GIT-5).
    pub(super) async fn refetch_lfs(
        &mut self,
        (sync, source): (&str, &Connected),
        swept: &Swept,
        fetched: &Refs,
    ) -> Result<(), Error> {
        let origin = &swept.repository.origin;
        if !self.takes_lfs(sync, origin)? {
            return Ok(());
        }
        let tips = ordered(
            swept.repository.default_branch.as_deref(),
            fetched
                .iter()
                .filter(|(name, _)| tracked(name))
                .map(|(name, tip)| (name.as_str(), tip.as_str())),
        );
        let cache = self.cache(origin);
        self.download_lfs((source, swept), sync, &cache, &tips)
            .await
            .map(drop)
    }

    /// Whether a replica of `origin` on a destination of `sync` takes LFS objects.
    fn takes_lfs(&self, sync: &str, origin: &Origin) -> Result<bool, Error> {
        for name in self.config.syncs[sync].destinations.keys() {
            let destination = DestinationId {
                sync: sync.to_string(),
                destination: name.clone(),
            };
            let replica = self.store.replica(origin, &destination)?;
            if replica.is_some_and(|replica| replica.lfs) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Downloads into the cache the LFS objects the history of each of `tips` reaches that
    /// it lacks, in their order, as far as the allowance of the source namespace goes this
    /// month (GIT-22): a ref whose objects don't fit what is left waits, and the next ones
    /// may still fit. Of a ref that waits, as much of its history as fits is downloaded,
    /// oldest first, so that one over a whole month's allowance lands over several. Each
    /// download is counted before it starts; what the source didn't serve is given back,
    /// and goes to the refs that waited for it, the ones that need those objects aside.
    pub(super) async fn download_lfs(
        &mut self,
        (source, swept): (&Connected, &Swept),
        sync: &str,
        cache: &Path,
        tips: &[(&str, &str)],
    ) -> Result<Downloaded, Error> {
        let sync_config = &self.config.syncs[sync];
        let allowance = sync_config.lfs_allowance;
        // One queue at a time: what one plans to download, the next finds spent, and there.
        let turn = self.lfs_turn.clone();
        let _turn = turn.lock().await;
        // The namespace by the id this cycle's probe read, which drains come after: a
        // rename keeps it, and another namespace has its own (ADR 0017).
        let namespace = match self.source_ids.get(sync) {
            Some(id) => format!("id:{id}"),
            None => format!("login:{}", sync_config.source.namespace().login),
        };
        let month = billing_month(self.clock.now());
        let month = LfsMonth {
            instance: &source.instance,
            namespace: &namespace,
            month: &month,
        };
        let mut downloaded = Downloaded::default();
        // The objects the source didn't serve this time, which no round asks for again.
        let mut unserved = BTreeSet::new();
        let mut pending: Vec<(&str, &str)> = tips.to_vec();
        let plan = loop {
            let left = allowance.saturating_sub(self.store.lfs_spent(&month)?);
            let mut plan = self
                .plan_lfs(cache, &pending, &unserved, (left, allowance))
                .await?;
            downloaded.unserved.append(&mut plan.blocked);
            if plan.objects.is_empty() {
                downloaded.ready.append(&mut plan.whole);
                break plan;
            }
            let missed = self
                .fetch_lfs((source, swept), cache, &month, &plan)
                .await?;
            if missed.is_empty() {
                downloaded.ready.append(&mut plan.whole);
                break plan;
            }
            tracing::warn!(
                repository = %swept.repository.origin.key,
                objects = missed.len(),
                "LFS objects weren't downloaded: the source didn't serve them"
            );
            for (name, tip) in pending
                .iter()
                .filter(|(name, _)| plan.whole.contains(*name))
            {
                if self.missing_lfs(cache, &[tip]).await?.is_empty() {
                    downloaded.ready.insert(name.to_string());
                } else {
                    downloaded.unserved.insert(name.to_string());
                }
            }
            unserved.extend(missed);
            if plan.deferred.is_empty() {
                break plan;
            }
            // What was given back may take a ref that was put off.
            pending.retain(|(name, _)| plan.deferred.contains(*name));
        };
        if plan.stuck > 0 {
            tracing::warn!(
                repository = %swept.repository.origin.key,
                sync = %sync,
                refs = plan.stuck,
                allowance,
                "refs wait for a larger LFS allowance: one of their commits brings more LFS \
                 objects than the source namespace's whole monthly allowance, `lfs_allowance`"
            );
        }
        if plan.over_a_month > 0 {
            tracing::warn!(
                repository = %swept.repository.origin.key,
                sync = %sync,
                refs = plan.over_a_month,
                allowance,
                "refs take more LFS objects than a whole month's LFS allowance of the source \
                 namespace: their history is downloaded month by month, oldest first"
            );
        }
        let next_month = plan.deferred.len() - plan.stuck;
        if next_month > 0 {
            tracing::warn!(
                repository = %swept.repository.origin.key,
                sync = %sync,
                month = %month.month,
                refs = next_month,
                "refs wait for next month: their LFS objects are over what is left of the \
                 source namespace's LFS allowance"
            );
        }
        downloaded.over_allowance = plan.deferred;
        Ok(downloaded)
    }

    /// What downloading the LFS objects of `tips` that the cache lacks takes, `left` being
    /// what is left of the `allowance` this month: each ref whose objects fit whole, and of
    /// the others as much of their history as fits. A ref that needs an object of
    /// `unserved` is left out.
    async fn plan_lfs(
        &self,
        cache: &Path,
        tips: &[(&str, &str)],
        unserved: &BTreeSet<String>,
        (left, allowance): (u64, u64),
    ) -> Result<Plan, Error> {
        let mut plan = Plan::default();
        let all: Vec<&str> = tips.iter().map(|(_, tip)| *tip).collect();
        let missing = self.missing_lfs(cache, &all).await?;
        if total(&missing) <= left && !missing.keys().any(|oid| unserved.contains(oid)) {
            plan.fetch = all.iter().map(|tip| tip.to_string()).collect();
            plan.whole = tips.iter().map(|(name, _)| name.to_string()).collect();
            plan.objects = missing;
            return Ok(plan);
        }
        for (name, tip) in tips {
            let mut needs = self.missing_lfs(cache, &[tip]).await?;
            if needs.keys().any(|oid| unserved.contains(oid)) {
                plan.blocked.insert(name.to_string());
                continue;
            }
            let over_a_month = total(&needs) > allowance;
            needs.retain(|oid, _| !plan.objects.contains_key(oid));
            let room = left.saturating_sub(total(&plan.objects));
            if total(&needs) <= room {
                plan.objects.extend(needs);
                plan.fetch.push(tip.to_string());
                plan.whole.insert(name.to_string());
                continue;
            }
            plan.deferred.insert(name.to_string());
            let part = self.part_that_fits(cache, tip, &plan.objects, room).await?;
            let landing = part.is_some();
            if let Some((commit, objects)) = part {
                plan.objects.extend(objects);
                plan.fetch.push(commit);
            }
            if !over_a_month {
                continue;
            }
            // Whether a whole month's allowance takes the next commit it lacks: told while
            // some of this month's is left.
            let lands = match (landing, room) {
                (true, _) => Some(true),
                (false, 0) => None,
                (false, room) if room == allowance => Some(false),
                (false, _) => {
                    let part = self.part_that_fits(cache, tip, &plan.objects, allowance);
                    Some(part.await?.is_some())
                }
            };
            match lands {
                Some(true) => plan.over_a_month += 1,
                Some(false) => plan.stuck += 1,
                None => {}
            }
        }
        Ok(plan)
    }

    /// Charges `plan`'s objects to `month`, downloads them into the cache, and gives back
    /// what the source didn't serve: those objects' oids.
    async fn fetch_lfs(
        &mut self,
        (source, swept): (&Connected, &Swept),
        cache: &Path,
        month: &LfsMonth<'_>,
        plan: &Plan,
    ) -> Result<BTreeSet<String>, Error> {
        let remote = source
            .git_remote(&path_of(&swept.repository), Side::Source)
            .await?;
        let bytes = total(&plan.objects);
        self.store.charge_lfs(month, bytes)?;
        let fetch: Vec<&str> = plan.fetch.iter().map(String::as_str).collect();
        let fetched = self
            .git
            .lfs_fetch(cache, &remote.url, remote.auth.as_ref(), &fetch)
            .await;
        drop(remote);
        let missed: BTreeMap<String, u64> = plan
            .objects
            .iter()
            .filter(|(oid, _)| !lfs_held(cache, oid))
            .map(|(oid, size)| (oid.clone(), *size))
            .collect();
        let given_back = total(&missed);
        self.store.refund_lfs(month, given_back)?;
        self.report.lfs_downloaded = self
            .report
            .lfs_downloaded
            .saturating_add(bytes.saturating_sub(given_back));
        fetched?;
        Ok(missed.into_keys().collect())
    }

    /// The newest commit of `tip`'s first-parent line whose history's LFS objects, those the
    /// cache lacks and `planned` doesn't hold, fit in `room`, with those objects: as much of
    /// a ref's history as what is left of the allowance takes, oldest first. None when no
    /// commit's fits, or when what fits is held already. The objects an older commit's
    /// history reaches are among a newer one's, so the line is searched by halves.
    async fn part_that_fits(
        &self,
        cache: &Path,
        tip: &str,
        planned: &BTreeMap<String, u64>,
        room: u64,
    ) -> Result<Option<(String, BTreeMap<String, u64>)>, Error> {
        if room == 0 {
            return Ok(None);
        }
        // Oldest first; the tip, last, doesn't fit.
        let line = self.git.first_parents(cache, tip, &[]).await?;
        let (mut low, mut high) = (0, line.len().saturating_sub(1));
        let mut part = None;
        while low < high {
            let middle = low + (high - low) / 2;
            let mut needs = self.missing_lfs(cache, &[&line[middle]]).await?;
            needs.retain(|oid, _| !planned.contains_key(oid));
            if total(&needs) <= room {
                part = Some((line[middle].clone(), needs));
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        Ok(part.filter(|(_, needs)| !needs.is_empty()))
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

    /// Logs once, for a replica an earlier release created, that it holds its LFS pointers
    /// as plain files (ADR 0010, GIT-24).
    pub(super) fn report_lfs_pointers(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        replica: &Replica,
    ) -> Result<(), Error> {
        if !replica.lfs_unreported {
            return Ok(());
        }
        let copy = copy_of(destination, replica);
        self.log_degraded(origin, destination, copy, &["lfs".to_string()])?;
        self.store.set_lfs_reported(origin, &destination.id)?;
        Ok(())
    }
}

/// The values of the branches and tags of `refs`.
fn tracked_values(refs: &Refs) -> Vec<&str> {
    refs.iter()
        .filter(|(name, _)| tracked(name))
        .map(|(_, value)| value.as_str())
        .collect()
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
