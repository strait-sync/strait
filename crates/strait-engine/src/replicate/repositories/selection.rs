// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Where each repository a sweep found stands with each destination (ENG-58, ENG-59).
//!
//! A destination's rules are evaluated on every sweep. A repository they select is
//! replicated, unless it is new since the destination's first sweep and `auto_join` is
//! off: it then waits, reported. A stopped replica whose repository matches again resumes,
//! provisioned again from what it holds, and so does an orphaned one whose repository is
//! back within its window.
//! A sync reads only the repositories one of its destinations selects; one it didn't read
//! for a while is read again from where its own cursors stand once it does, which catches
//! up on what the source did meanwhile. A selected repository a destination can't host by
//! its object format or the size its source reports is not provisioned there, and not
//! read for it (ENG-65, GIT-25, GIT-26).

use std::collections::BTreeSet;

use jiff::Timestamp;
use strait_sdk::protocol::Swept;

use super::hosting;
use crate::Error;
use crate::replicate::connect::Reach;
use crate::replicate::{Destination, Run};
use crate::store::{
    Authority, NotProvisionedReason, NotProvisionedStore, RepositoryStore, SelectionStore,
};

/// Where a repository stands with one destination this cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Standing {
    /// The destination's rules select it: it is replicated.
    Selected,
    /// Selected, but new since the destination's first sweep, under `auto_join = false`:
    /// it waits, reported (ENG-58).
    Waiting,
    /// The rules leave it out: a replica it has is narrowed if need be, then stopped
    /// (ENG-59).
    NotSelected,
    /// Selected, with no replica, but the destination can't host it, by its object format
    /// or the size its source reports: it isn't provisioned, nor read for it, and is
    /// checked again on the next sweep (ENG-65).
    NotProvisioned,
}

/// What a sweep's selection leaves for the source's reads.
#[derive(Debug, Default)]
pub(crate) struct Selected {
    /// The repositories some destination selects: the only ones read.
    pub(crate) read: BTreeSet<String>,
    /// Those whose reads catch up: the sync didn't read them for a while, so what the
    /// source did meanwhile is read again, from each one's own cursors, until those reads
    /// landed.
    pub(crate) catch_up: BTreeSet<String>,
}

/// Whether the source is read for a replica in `authority`: one Strait writes to, or would
/// once it can read it again.
fn reads(authority: Authority) -> bool {
    authority.writes() || authority == Authority::Disconnected
}

impl Run<'_> {
    /// Evaluates each destination's selection over a sweep's repositories at `now`: records
    /// where each stands, resumes a stopped replica whose repository matches again, and
    /// says which repositories the source is read for.
    pub(crate) fn select(
        &mut self,
        sync: &str,
        destinations: &mut [Destination],
        repositories: &[Swept],
        now: Timestamp,
    ) -> Result<Selected, Error> {
        let mut selected = Selected::default();
        for destination in destinations.iter_mut() {
            // One that takes no part in the cycle keeps where each repository stands: the
            // source is read for the replicas it has, which catch up from the state, and
            // for no repository it would get for the first time, which is read whole once
            // it takes part again (ENG-23, ENG-59).
            if destination.reach == Reach::Away || destination.reach.is_busy() {
                for swept in repositories {
                    let origin = &swept.repository.origin;
                    if destination.selection.selects(&swept.repository)
                        && self
                            .store
                            .replica(origin, &destination.id)?
                            .is_some_and(|replica| reads(replica.authority))
                    {
                        selected.read.insert(origin.key.clone());
                    }
                }
                continue;
            }
            self.store.record_joined(&destination.id, now)?;
            let joined = self.store.joined(&destination.id)?.unwrap_or(now);
            destination.standings.clear();
            // A repository the sweep no longer reports is not one the destination is to
            // host.
            for (origin, _) in self.store.not_provisioned_on(&destination.id)? {
                if !repositories
                    .iter()
                    .any(|swept| swept.repository.origin == origin)
                {
                    self.forget_not_provisioned(destination, &origin)?;
                }
            }
            for swept in repositories {
                let repository = &swept.repository;
                let origin = &repository.origin;
                let replica = self.store.replica(origin, &destination.id)?;
                let unhosted = replica
                    .is_none()
                    .then(|| hosting::before_fetch(destination, swept))
                    .flatten();
                let standing = if !destination.selection.selects(repository) {
                    Standing::NotSelected
                } else if replica.is_none()
                    && !destination.auto_join
                    && self
                        .store
                        .detected_at(origin)?
                        .is_some_and(|detected| detected > joined)
                {
                    Standing::Waiting
                } else if let Some((reason, why)) = unhosted {
                    self.report_not_provisioned(destination, origin, reason, &why)?;
                    Standing::NotProvisioned
                } else {
                    Standing::Selected
                };
                // A repository the destination isn't to host, now, is no longer one it can't.
                if matches!(standing, Standing::NotSelected | Standing::Waiting) {
                    self.forget_not_provisioned(destination, origin)?;
                }
                match standing {
                    Standing::NotProvisioned => {}
                    Standing::NotSelected if replica.is_none() => self.report.not_selected += 1,
                    Standing::NotSelected => {}
                    Standing::Waiting => {
                        self.report.waiting += 1;
                        tracing::info!(
                            repository = %origin.key,
                            destination = %destination.id.destination,
                            "a new repository waits: auto_join is off"
                        );
                    }
                    Standing::Selected => {
                        // A format the destination now creates; what a size or a path holds
                        // back is checked again as the replica is created.
                        let format = [NotProvisionedReason::ObjectFormat];
                        self.forget_not_provisioned_for(destination, origin, &format)?;
                        // The same id back within its window recovers an orphaned replica;
                        // past it, the replica waits for a person, and nothing is read for
                        // it (ENG-63, ENG-64).
                        let waits = replica
                            .as_ref()
                            .is_some_and(|replica| replica.authority == Authority::Orphaned)
                            && !self.recover(destination, origin, now)?;
                        if waits {
                            destination.standings.insert(origin.key.clone(), standing);
                            continue;
                        }
                        // A refused destination gets no new replica to read it for (FJ-6).
                        if replica.is_some() || destination.reach == Reach::Ready {
                            selected.read.insert(origin.key.clone());
                        }
                        // A resumed replica is provisioned again, from what it holds: its
                        // marker stays, its settings are written again, which corrects their
                        // drift, and a provisioning it stopped in the middle of finishes
                        // (ENG-59, GIT-28).
                        if replica.is_some_and(|replica| replica.authority == Authority::Stopped) {
                            self.store.set_authority(
                                origin,
                                &destination.id,
                                Authority::Provisioning,
                                now,
                            )?;
                            self.report.resumed += 1;
                            tracing::info!(
                                repository = %origin.key,
                                destination = %destination.id.destination,
                                "resumed: the repository matches the selection again"
                            );
                        }
                        let held = self.visibility_now(destination, repository)?;
                        if held.capped {
                            self.report.capped += 1;
                            tracing::debug!(
                                repository = %origin.key,
                                destination = %destination.id.destination,
                                visibility = %held.visibility,
                                source = %repository.visibility,
                                "capped: the replica stays below its source's visibility"
                            );
                        }
                    }
                }
                destination.standings.insert(origin.key.clone(), standing);
            }
        }
        for swept in repositories {
            let origin = &swept.repository.origin;
            if selected.read.contains(&origin.key) {
                // Forgotten only once the catch-up's reads landed: a restart before then
                // reads them again (ENG-59).
                if self.store.is_unread(sync, origin)? {
                    selected.catch_up.insert(origin.key.clone());
                }
            } else {
                self.store.set_unread(sync, origin, now)?;
            }
        }
        Ok(selected)
    }
}
