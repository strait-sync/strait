// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A replica's refs: the marker first, then every branch and tag that differs from the
//! source, each under its lease, and drift corrected (GIT-9 to GIT-13, GIT-20). Those a
//! hook refused before go apart (`refused`).

use std::collections::BTreeSet;
use std::path::Path;

use strait_sdk::marker;
use strait_sdk::model::Origin;
use strait_sdk::protocol::{Outcome, Swept};

use super::chunks::{self, Chunked, Purpose, TooBig};
use super::kept_tips::keeps_rewritten;
use super::{RefsLeft, copy_of};
use crate::git::{MARKER_REF, Pushed, RefUpdate, refused_for_size};
use crate::replicate::{Connected, Destination, Run, outcome_error};
use crate::store::{RefStore, Refs, Replica};
use crate::sync_log::{Entry, Kind};
use crate::{ConnectorOperation, Error, GitError};

impl Run<'_> {
    /// Pushes `refs/strait/replica` before the settings and any other ref (GIT-20).
    pub(super) async fn push_marker(
        &mut self,
        destination: &Destination,
        swept: &Swept,
        replica: &Replica,
    ) -> Result<(), Error> {
        let origin = &swept.repository.origin;
        let cache = self.cache(origin);
        let commit = self.marker_commit(swept).await?;
        let pushed = self.store.pushed_refs(origin, &destination.id)?;
        if pushed.get(MARKER_REF) == Some(&commit) {
            return Ok(());
        }
        let update = RefUpdate {
            name: MARKER_REF.to_string(),
            new: Some(commit.clone()),
            lease: pushed.get(MARKER_REF).cloned(),
        };
        self.store
            .record_intents(origin, &destination.id, &[(MARKER_REF, Some(&commit))])?;
        let results = self.push(destination, &cache, replica, &[update]).await?;
        match &results[MARKER_REF] {
            Pushed::Done => {
                self.store
                    .record_push(origin, &destination.id, MARKER_REF, Some(&commit))?;
                Ok(())
            }
            Pushed::Stale => Err(Error::Git(GitError::MarkerOfAnother)),
            Pushed::Refused(why) => {
                self.store
                    .clear_intent(origin, &destination.id, MARKER_REF)?;
                Err(Error::Git(GitError::MarkerRefused {
                    summary: summary(why).to_string(),
                }))
            }
        }
    }

    /// The commit a repository's marker is, which is the same each time it is made.
    pub(super) async fn marker_commit(&self, swept: &Swept) -> Result<String, Error> {
        let repository = &swept.repository;
        let cache = self.cache(&repository.origin);
        let marker = marker::encode(&repository.origin);
        let commit = self
            .git
            .marker_commit(&cache, &marker, repository.created_at)
            .await?;
        Ok(commit)
    }

    /// Settles the pushes a crash interrupted, before anything else is pushed to the
    /// replica (GIT-12): a ref that holds its intended value is Strait's own write, recorded
    /// with no drift and no log entry; one that still holds the value last pushed never
    /// got the push. Any other value is drift a lease will find, after a crash: those refs
    /// are returned.
    pub(super) async fn settle_intents(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        replica: &Replica,
    ) -> Result<BTreeSet<String>, Error> {
        let intents = self.store.intents(origin, &destination.id)?;
        let mut interrupted = BTreeSet::new();
        if intents.is_empty() {
            return Ok(interrupted);
        }
        let found = self.list_replica(destination, replica).await?;
        for (name, intent) in intents {
            let holds = found.get(&name);
            if holds == intent.intended.as_ref() {
                self.store.record_push(
                    origin,
                    &destination.id,
                    &name,
                    intent.intended.as_deref(),
                )?;
            } else if holds == intent.pushed.as_ref() {
                self.store.clear_intent(origin, &destination.id, &name)?;
            } else {
                interrupted.insert(name);
            }
        }
        Ok(interrupted)
    }

    /// Pushes every branch and tag whose source tip differs from what Strait last pushed,
    /// and deletes those the source deleted, each under its lease (GIT-9, GIT-11), after
    /// recording what each is about to hold (GIT-12). Only refs Strait tracks are touched
    /// (GIT-10). A ref whose lease fails is drift, corrected (GIT-13); so is one a crash
    /// left `interrupted` holding a value of someone else's. A ref goes once the replica
    /// holds the LFS objects it needs, which are uploaded first (GIT-21). A ref a hook refused
    /// before goes after the others, in a push of its own, once something changed for it
    /// (GIT-33). Returns what is left for the next cycle to push.
    pub(super) async fn push_refs(
        &mut self,
        (source_connected, swept): (&Connected, &Swept),
        destination: &Destination,
        replica: &Replica,
        interrupted: &BTreeSet<String>,
    ) -> Result<RefsLeft, Error> {
        let origin = &swept.repository.origin;
        let source = self
            .store
            .source_refs(origin)?
            .map(|recorded| recorded.refs)
            .unwrap_or_default();
        let pushed = self.store.pushed_refs(origin, &destination.id)?;
        let mut updates = queue(&source, &pushed);
        for name in interrupted {
            if !updates.iter().any(|update| update.name == *name) {
                updates.push(RefUpdate {
                    name: name.clone(),
                    new: source.get(name).cloned(),
                    lease: pushed.get(name).cloned(),
                });
            }
        }
        let apart = self.set_refused_apart(destination, origin, interrupted, &mut updates)?;
        let mut left = RefsLeft::default();
        if updates.is_empty() {
            return Ok(left);
        }
        let cache = self.cache(origin);
        if !self
            .prune_for_size(destination, replica, &cache, &source)
            .await?
        {
            // Past the limit, the replica's refs fall behind: only deletions, which never
            // grow it, are pushed (GIT-26).
            let held = updates.iter().filter(|update| update.new.is_some()).count();
            tracing::warn!(
                repository = %origin.key,
                destination = %destination.id.destination,
                refs = held,
                "the replica's refs fall behind: pushing them would take it past the \
                 destination's size limit"
            );
            if held > 0 {
                self.report.refs_behind += 1;
                left.owed = true;
            }
            updates.retain(|update| update.new.is_none());
            if updates.is_empty() {
                return Ok(left);
            }
        }
        left.lfs = self
            .copy_lfs(
                (source_connected, swept),
                destination,
                replica,
                &pushed,
                &mut updates,
            )
            .await?
            .any();
        if updates.is_empty() {
            return Ok(left);
        }
        // An archived replica takes no push: what it is owed waits (ENG-25).
        if !self.ready(destination).await? {
            left.owed = true;
            return Ok(left);
        }
        let backups = self
            .rewritten_backups(destination, replica, &cache, &updates)
            .await?;
        let intents: Vec<(&str, Option<&str>)> = updates
            .iter()
            .map(|update| (update.name.as_str(), update.new.as_deref()))
            .collect();
        self.store
            .record_intents(origin, &destination.id, &intents)?;
        let (alone, together): (Vec<RefUpdate>, Vec<RefUpdate>) = updates
            .iter()
            .cloned()
            .partition(|update| apart.contains(&update.name));
        let mut results = std::collections::BTreeMap::new();
        for updates in std::iter::once(together.as_slice()).chain(alone.chunks(1)) {
            let place = (destination, origin, replica);
            self.push_all(
                place,
                &cache,
                Purpose::Update,
                &backups,
                updates,
                &mut results,
            )
            .await?;
        }
        for backup in &backups {
            if results.get(&backup.name) != Some(&Pushed::Done) {
                tracing::warn!(
                    repository = %origin.key,
                    destination = %destination.id.destination,
                    r#ref = %backup.name,
                    "a rewritten tip wasn't kept on the replica"
                );
            }
        }
        let mut stale = Vec::new();
        for update in updates {
            match &results[&update.name] {
                Pushed::Done => {
                    self.ref_landed(destination, origin, &update)?;
                    if update.new.is_some() {
                        self.report.refs_pushed += 1;
                    } else {
                        self.report.refs_deleted += 1;
                    }
                }
                Pushed::Stale => stale.push(update),
                Pushed::Refused(why) => {
                    left.owed |= self
                        .ref_refused(destination, (origin, replica), &update, why)
                        .await?;
                }
            }
        }
        if !stale.is_empty() {
            left.owed |= self
                .correct(destination, origin, replica, &stale, interrupted)
                .await?;
        }
        Ok(left)
    }

    /// Corrects drift on the refs whose lease failed (GIT-13). For each, the correction is
    /// logged first (ENG-86), marked "after a crash" when it follows an interrupted push;
    /// the destination's tip is kept under `refs/strait/overwritten/<ref>/<timestamp>`
    /// unless a kept tip of that ref already points at it; then the ref is force-updated to
    /// the source's tip under a lease naming the tip it overwrites. A branch too big for one
    /// push goes in chunks (GIT-27), the first of them under that lease, whether or not the
    /// destination kept the tip a source rewrite replaced: what the restore replaces is the
    /// drifted one. Where none of it can land for its size, see `put_back`. Whether the
    /// replica is still owed some of them.
    async fn correct(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        replica: &Replica,
        stale: &[RefUpdate],
        interrupted: &BTreeSet<String>,
    ) -> Result<bool, Error> {
        let mut owed = false;
        let found = self.list_replica(destination, replica).await?;
        // The cache may lack a drifted tip, as when none is kept: a restore is measured by
        // what the replica's other refs hold too, as Git sends it. What a restore overwrote
        // may be gone from the replica by the next.
        let mut held = found.clone();
        let cache = self.cache(origin);
        for update in stale {
            let holds = found.get(&update.name).cloned();
            if holds == update.new {
                // It got there by Strait's own push, which a crash kept from being recorded.
                self.ref_landed(destination, origin, update)?;
                continue;
            }
            let entry = Entry {
                origin: Some(origin.clone()),
                copy: Some(copy_of(destination, replica)),
                r#ref: Some(update.name.clone()),
                before: holds.clone(),
                after: update.new.clone(),
                after_crash: interrupted.contains(&update.name),
                ..Entry::new(Kind::Correction, self.clock.now())
            };
            self.log.append(&entry).map_err(Error::Log)?;
            if let Some(tip) = &holds {
                self.keep_overwritten(destination, replica, &cache, &found, &update.name, tip)
                    .await?;
            }
            let restore = RefUpdate {
                name: update.name.clone(),
                new: update.new.clone(),
                lease: holds,
            };
            let place = (destination, origin, replica);
            let mut done = self.push_correction(place, &cache, &held, &restore).await?;
            let whole = done.pushed == Pushed::Done;
            if !done.moved && refused_for_size(&done.pushed) {
                done = self
                    .put_back(place, &cache, &held, &restore, done.pushed)
                    .await?;
            }
            held.remove(&restore.name);
            if let (true, Some(tip)) = (whole, &restore.new) {
                held.insert(restore.name.clone(), tip.clone());
            }
            // A chunk that landed overwrote the drift, even where a later one didn't land, and
            // so did a put-back: no later run finds that drift to count it.
            if done.moved {
                self.report.corrections += 1;
                tracing::warn!(
                    repository = %origin.key,
                    destination = %destination.id.destination,
                    r#ref = %restore.name,
                    "drift on the replica: the ref was moved by someone else, and restored{}",
                    if whole {
                        ""
                    } else {
                        " as far as the destination takes, short of the source's"
                    }
                );
            }
            match done.pushed {
                Pushed::Done => self.ref_landed(destination, origin, &restore)?,
                Pushed::Stale => {
                    // Moved again meanwhile: a lease that fails is never sent, so the push
                    // that met it wrote nothing, and no crash. The next run finds the drift
                    // by its lease.
                    self.store
                        .clear_intent(origin, &destination.id, &restore.name)?;
                    tracing::warn!(
                        repository = %origin.key,
                        destination = %destination.id.destination,
                        r#ref = %restore.name,
                        "drift on the replica: the ref moved again while being restored"
                    );
                    self.failure();
                    owed = true;
                }
                // The ref stays on the last chunk that landed, on the value it was put back
                // to, or where it was moved.
                Pushed::Refused(why) => {
                    owed |= self
                        .ref_refused(destination, (origin, replica), &restore, &why)
                        .await?;
                }
            }
        }
        Ok(owed)
    }

    /// Puts a drifted branch back to the value Strait last pushed there (GIT-13), where the
    /// destination `refused` the source's tip for its size and no chunk of it landed: it is
    /// then where an update refused for its size leaves it, behind the source with no drift
    /// left. Only a branch that moved forward at the source is: a commit the source rewrote
    /// away, as to remove a secret, is never pushed again. Any other ref, and a branch the
    /// destination keeps from being put back, stays where it was moved, and the next lease
    /// names that value: the drift is logged already, and isn't each cycle.
    async fn put_back(
        &mut self,
        place: (&Destination, &Origin, &Replica),
        cache: &Path,
        held: &Refs,
        restore: &RefUpdate,
        refused: Pushed,
    ) -> Result<Chunked, Error> {
        let (destination, origin, _) = place;
        let mut moved = false;
        let last = self
            .store
            .pushed_refs(origin, &destination.id)?
            .remove(&restore.name);
        if let (Some(last), Some(tip)) = (last, &restore.new)
            && restore.name.starts_with("refs/heads/")
            && self.git.has_object(cache, &last).await?
            && self.git.is_ancestor(cache, &last, tip).await?
        {
            let back = RefUpdate {
                new: Some(last),
                ..restore.clone()
            };
            let done = self.push_correction(place, cache, held, &back).await?;
            match done.pushed {
                Pushed::Done => self.store.record_push(
                    origin,
                    &destination.id,
                    &back.name,
                    back.new.as_deref(),
                )?,
                // Moved again meanwhile: the next run finds that drift.
                Pushed::Stale => return Ok(done),
                Pushed::Refused(_) => {}
            }
            moved = done.moved;
        }
        if !moved {
            self.store.record_push(
                origin,
                &destination.id,
                &restore.name,
                restore.lease.as_deref(),
            )?;
            tracing::warn!(
                repository = %origin.key,
                destination = %destination.id.destination,
                r#ref = %restore.name,
                "drift on the replica: the ref was moved by someone else, and stays there until \
                 the destination takes the source's, which is too big to push"
            );
        }
        Ok(Chunked {
            pushed: refused,
            moved,
        })
    }

    /// Pushes one ref to correct its drift, in chunks if it must, and returns what that did.
    /// The value is the ref's intent first (GIT-12): a push refused before left its own.
    async fn push_correction(
        &mut self,
        place: (&Destination, &Origin, &Replica),
        cache: &Path,
        held: &Refs,
        update: &RefUpdate,
    ) -> Result<Chunked, Error> {
        let (destination, origin, _) = place;
        self.store.record_intents(
            origin,
            &destination.id,
            &[(&update.name, update.new.as_deref())],
        )?;
        let mut results = std::collections::BTreeMap::new();
        let chunked = self
            .push_all(
                place,
                cache,
                Purpose::Correction { held },
                &[],
                std::slice::from_ref(update),
                &mut results,
            )
            .await?;
        let pushed = results[&update.name].clone();
        Ok(Chunked {
            moved: pushed == Pushed::Done || chunked.contains(&update.name),
            pushed,
        })
    }

    /// Every ref the replica holds, Strait's own included, wherever it is now (GIT-34).
    pub(crate) async fn list_replica(
        &mut self,
        destination: &Destination,
        replica: &Replica,
    ) -> Result<Refs, Error> {
        let remote = self.replica_remote(destination, replica).await?;
        self.git
            .ls_remote_all(&remote.url, remote.auth.as_ref())
            .await
    }

    /// Pushes the rewritten tips to keep, `kept`, then `updates`, a branch too big for one
    /// push in chunks (GIT-27): ahead of the rest over the destination's push limit, the
    /// rewritten tips before it so that each is kept before its branch moves; and after the
    /// rest when a push was refused for its size. A branch whose rewritten tip the
    /// destination refused to keep is never cut, so as not to move without it (GIT-17):
    /// pushed whole, it lands or is refused as it would be without chunks. What each push
    /// did goes in `results`; a rewritten tip already there was pushed, and isn't again.
    /// Returns the branches a chunk moved, whether or not their tip landed.
    async fn push_all(
        &mut self,
        (destination, origin, replica): (&Destination, &Origin, &Replica),
        cache: &Path,
        purpose: Purpose<'_>,
        kept: &[RefUpdate],
        updates: &[RefUpdate],
        results: &mut std::collections::BTreeMap<String, Pushed>,
    ) -> Result<BTreeSet<String>, Error> {
        let mut chunked = std::collections::BTreeMap::new();
        if destination.push_limit.is_some() {
            if kept.iter().any(|tip| !results.contains_key(&tip.name)) {
                results.extend(self.push(destination, cache, replica, kept).await?);
            }
            let cut: Vec<RefUpdate> = updates
                .iter()
                .filter(|update| tip_kept(kept, results, update))
                .cloned()
                .collect();
            chunked = self
                .push_in_chunks(
                    destination,
                    (origin, replica),
                    cache,
                    purpose,
                    &cut,
                    TooBig::OverLimit,
                )
                .await?;
            results.extend(chunks::outcomes(&chunked));
        }
        let rest: Vec<RefUpdate> = kept
            .iter()
            .chain(updates)
            .filter(|update| !results.contains_key(&update.name))
            .cloned()
            .collect();
        if !rest.is_empty() {
            let pushed = self.push(destination, cache, replica, &rest).await?;
            results.extend(pushed);
        }
        // A branch already pushed in chunks stopped at a commit too big to cut, past the
        // chunks that landed: it isn't pushed again.
        let refused: Vec<RefUpdate> = updates
            .iter()
            .filter(|update| !chunked.contains_key(&update.name))
            .filter(|update| results.get(&update.name).is_some_and(refused_for_size))
            .filter(|update| tip_kept(kept, results, update))
            .cloned()
            .collect();
        if !refused.is_empty() {
            let again = self
                .push_in_chunks(
                    destination,
                    (origin, replica),
                    cache,
                    purpose,
                    &refused,
                    TooBig::Refused,
                )
                .await?;
            results.extend(chunks::outcomes(&again));
            chunked.extend(again);
        }
        Ok(chunked
            .into_iter()
            .filter(|(_, branch)| branch.moved)
            .map(|(name, _)| name)
            .collect())
    }

    /// Pushes `updates` to the replica where it is now, or nothing (GIT-34), unarchived first if
    /// its batch calls for it (ENG-25): an archived repository takes no push.
    pub(crate) async fn push(
        &mut self,
        destination: &Destination,
        cache: &Path,
        replica: &Replica,
        updates: &[RefUpdate],
    ) -> Result<std::collections::BTreeMap<String, Pushed>, Error> {
        if !self.ready(destination).await? {
            return Err(outcome_error(
                ConnectorOperation::Write,
                Outcome::refused("an unarchived replica"),
            ));
        }
        let remote = self.replica_remote(destination, replica).await?;
        self.git
            .push(cache, &remote.url, remote.auth.as_ref(), updates)
            .await
    }
}

/// Whether every rewritten tip of `kept` that keeps what `update` replaces landed.
fn tip_kept(
    kept: &[RefUpdate],
    results: &std::collections::BTreeMap<String, Pushed>,
    update: &RefUpdate,
) -> bool {
    kept.iter()
        .filter(|tip| keeps_rewritten(&tip.name, &update.name))
        .all(|tip| results.get(&tip.name) == Some(&Pushed::Done))
}

/// A branch or a tag: a ref Strait replicates from the source (GIT-10).
pub(crate) fn tracked(name: &str) -> bool {
    name.starts_with("refs/heads/") || name.starts_with("refs/tags/")
}

/// The refs to push to bring a replica from `pushed` to `source`, derived and never stored
/// (ENG-22): changed or new branches and tags, and those the source deleted. Strait's own
/// refs, such as the marker, are never in it.
fn queue(source: &Refs, pushed: &Refs) -> Vec<RefUpdate> {
    let changed = source
        .iter()
        .filter(|(name, tip)| tracked(name) && pushed.get(*name) != Some(*tip))
        .map(|(name, tip)| RefUpdate {
            name: name.clone(),
            new: Some(tip.clone()),
            lease: pushed.get(name).cloned(),
        });
    let deleted = pushed
        .iter()
        .filter(|(name, _)| tracked(name) && !source.contains_key(*name))
        .map(|(name, value)| RefUpdate {
            name: name.clone(),
            new: None,
            lease: Some(value.clone()),
        });
    changed.chain(deleted).collect()
}

/// Git's bracketed summary of a refusal, without the destination's own words.
pub(super) fn summary(why: &str) -> &str {
    why.split(" (").next().unwrap_or(why)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refs(pairs: &[(&str, &str)]) -> Refs {
        pairs
            .iter()
            .map(|(name, id)| (name.to_string(), id.to_string()))
            .collect()
    }

    #[test]
    fn the_queue_holds_what_differs_under_the_last_pushed_value() {
        let source = refs(&[
            ("refs/heads/main", "b"),
            ("refs/heads/same", "s"),
            ("refs/heads/new", "n"),
            ("refs/tags/v1", "t"),
        ]);
        let pushed = refs(&[
            ("refs/heads/main", "a"),
            ("refs/heads/same", "s"),
            ("refs/heads/gone", "g"),
            ("refs/tags/v1", "t"),
            ("refs/strait/replica", "m"),
        ]);
        let queue = queue(&source, &pushed);
        assert_eq!(
            queue,
            [
                RefUpdate {
                    name: "refs/heads/main".into(),
                    new: Some("b".into()),
                    lease: Some("a".into()),
                },
                RefUpdate {
                    name: "refs/heads/new".into(),
                    new: Some("n".into()),
                    lease: None,
                },
                RefUpdate {
                    name: "refs/heads/gone".into(),
                    new: None,
                    lease: Some("g".into()),
                },
            ]
        );
    }

    #[test]
    fn nothing_differs_nothing_is_queued() {
        let both = refs(&[("refs/heads/main", "a"), ("refs/tags/v1", "t")]);
        assert!(queue(&both, &both).is_empty());
    }

    #[test]
    fn a_refusal_summary_drops_the_destinations_words() {
        assert_eq!(
            summary("[remote rejected] (hook declined: secret text)"),
            "[remote rejected]"
        );
        assert_eq!(summary("[rejected] (stale info)"), "[rejected]");
    }
}
