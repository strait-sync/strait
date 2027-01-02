// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A push bigger than the destination takes, cut into chunks (GIT-27): a branch's new
//! commits on its first-parent line, pushed in turn to the branch itself, each under the
//! lease of the one before. A branch moving forward takes only the commits that hold the
//! tip it had, so that no chunk takes it back. A branch whose new objects are over the push limit its probe
//! reports goes so ahead of the rest; one a push refused for its size goes so after it,
//! in a step half as big after each refusal. A single commit can't be cut: refused, it is
//! reported refused, and tried again next cycle. A drift correction goes the same way, its
//! first chunk under the lease of the drifted tip, which it may leave (GIT-13).
//!
//! Each chunk is recorded as the ref's intent before it is pushed, and as pushed once it
//! landed (GIT-12): a crash between chunks leaves the replica at a value the state knows,
//! and the next cycle pushes on from it.

use std::collections::BTreeMap;
use std::path::Path;

use strait_sdk::model::Origin;

use crate::Error;
use crate::git::{Pushed, RefUpdate, refused_for_size};
use crate::replicate::{Destination, Run};
use crate::store::{RefStore, Refs, Replica};

/// Why branches go in chunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TooBig {
    /// Their new objects are over the push limit the destination's probe reports: each
    /// such branch goes in chunks ahead of the rest.
    OverLimit,
    /// The destination refused their push for its size: each goes in chunks after it,
    /// whatever its size.
    Refused,
}

/// What branches are pushed for, which says what their chunks may leave behind.
#[derive(Debug, Clone, Copy)]
pub(super) enum Purpose<'a> {
    /// The source changed: a branch moving forward never leaves the tip it had.
    Update,
    /// Drift is corrected (GIT-13): the tip the branch has is someone else's, kept already,
    /// and a chunk may leave it, even where the source merged it since. The replica is known
    /// to hold the refs `held`, besides the leases.
    Correction { held: &'a Refs },
}

/// What pushing a ref did, in chunks or whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Chunked {
    /// What the push of its tip did, or why a chunk before it didn't land.
    pub(super) pushed: Pushed,
    /// Whether it landed, or a chunk of it did: the replica's ref no longer holds what it did,
    /// even where its tip didn't land.
    pub(super) moved: bool,
}

/// What the push of each branch's tip did, as a whole push reports it.
pub(super) fn outcomes(
    chunked: &BTreeMap<String, Chunked>,
) -> impl Iterator<Item = (String, Pushed)> + '_ {
    chunked
        .iter()
        .map(|(name, branch)| (name.clone(), branch.pushed.clone()))
}

impl Run<'_> {
    /// Pushes in chunks each branch of `updates` too big for one push, for `why`. What
    /// each such push did; the other updates are left to the push of the rest.
    pub(super) async fn push_in_chunks(
        &mut self,
        destination: &Destination,
        (origin, replica): (&Origin, &Replica),
        cache: &Path,
        purpose: Purpose<'_>,
        updates: &[RefUpdate],
        why: TooBig,
    ) -> Result<BTreeMap<String, Chunked>, Error> {
        let limit = destination.push_limit;
        let refused = why == TooBig::Refused;
        let mut results = BTreeMap::new();
        if limit.is_none() && !refused {
            return Ok(results);
        }
        // What the replica holds, and every branch pushed whole so far.
        let mut held: Vec<String> = updates.iter().filter_map(|u| u.lease.clone()).collect();
        if let Purpose::Correction { held: refs } = purpose {
            held.extend(refs.values().cloned());
        }
        for update in updates {
            let Some(tip) = update.new.as_deref() else {
                continue;
            };
            if !update.name.starts_with("refs/heads/") {
                continue;
            }
            let excluded: Vec<&str> = held.iter().map(String::as_str).collect();
            let size = self.git.disk_usage(cache, &[tip], &excluded).await?;
            // Chunks of half the limit on average, at least two.
            let pieces = match limit {
                Some(limit) if refused || size > limit => size.div_ceil((limit / 2).max(1)),
                Some(_) => continue,
                None => 2,
            };
            let mut commits = self.git.first_parents(cache, tip, &excluded).await?;
            // A branch moving forward moves only forward: no chunk short of its tip leaves
            // the line through the replica's tip, as a merge's first parent can.
            if let Purpose::Update = purpose
                && let Some(lease) = update.lease.as_deref()
                && self.git.has_object(cache, lease).await?
                && self.git.is_ancestor(cache, lease, tip).await?
            {
                let forward = self.git.descendants(cache, tip, lease).await?;
                commits.retain(|commit| forward.contains(commit));
            }
            if commits.len() < 2 {
                continue;
            }
            let pieces = usize::try_from(pieces).unwrap_or(usize::MAX).max(2);
            let result = self
                .push_branch(
                    destination,
                    (origin, replica),
                    cache,
                    update,
                    &commits,
                    pieces,
                )
                .await?;
            if result.pushed == Pushed::Done {
                held.push(tip.to_string());
            }
            results.insert(update.name.clone(), result);
        }
        Ok(results)
    }

    /// Pushes `update`'s branch along `commits`, oldest first and its tip last, in about
    /// `pieces` chunks, halving the step after each refusal for size.
    async fn push_branch(
        &mut self,
        destination: &Destination,
        (origin, replica): (&Origin, &Replica),
        cache: &Path,
        update: &RefUpdate,
        commits: &[String],
        pieces: usize,
    ) -> Result<Chunked, Error> {
        let mut step = commits.len().div_ceil(pieces).max(1);
        let mut lease = update.lease.clone();
        let (mut at, mut chunks) = (0, 0);
        loop {
            let end = (at + step).min(commits.len());
            let value = &commits[end - 1];
            self.store
                .record_intents(origin, &destination.id, &[(&update.name, Some(value))])?;
            let chunk = RefUpdate {
                name: update.name.clone(),
                new: Some(value.clone()),
                lease: lease.clone(),
            };
            let result = self
                .push(destination, cache, replica, std::slice::from_ref(&chunk))
                .await?
                .remove(&update.name)
                .unwrap_or_else(|| Pushed::Refused("not reported by git".into()));
            chunks += 1;
            match result {
                Pushed::Done if end == commits.len() => {
                    tracing::info!(
                        repository = %origin.key,
                        destination = %destination.id.destination,
                        r#ref = %update.name,
                        pushes = chunks,
                        "pushed in chunks: the push was bigger than the destination takes"
                    );
                    return Ok(Chunked {
                        pushed: Pushed::Done,
                        moved: true,
                    });
                }
                Pushed::Done => {
                    self.store
                        .record_push(origin, &destination.id, &update.name, Some(value))?;
                    lease = Some(value.clone());
                    at = end;
                }
                refused if refused_for_size(&refused) && step > 1 => step /= 2,
                other => {
                    return Ok(Chunked {
                        pushed: other,
                        moved: at > 0,
                    });
                }
            }
        }
    }
}
