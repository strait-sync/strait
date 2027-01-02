// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Refs a destination's hook refuses, for a protection or a push rule (GIT-33, ADR 0015).
//! Such a ref is remembered with the source value it was refused at, and left out of the
//! replica's pushes until that value or the destination's section of the configuration
//! changes, a person asks, or a day has passed: a protection lifted on the forge is a fix
//! nothing else detects. It then goes in a push of its own, so that it can't fail the
//! others', until one lands. Any other refusal is tried again next cycle, with the rest; so
//! is the deletion of the branch that is still the replica's default, which forges refuse by
//! their hook: the new default is set after the push that brings it.

use std::collections::BTreeSet;

use strait_sdk::model::Origin;

use super::refs::summary;
use crate::Error;
use crate::git::{RefUpdate, refused_by_hook};
use crate::replicate::{Destination, Run};
use crate::store::{RefStore, RefusedRef, Replica};

impl Run<'_> {
    /// Takes out of `updates` the refs a hook refused that nothing changed for, and names
    /// those left that go in a push of their own. A ref a crash left `interrupted` is
    /// settled whatever was recorded of it. A record whose ref no longer differs from the
    /// replica's is deleted: nothing is refused any more.
    pub(super) fn set_refused_apart(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        interrupted: &BTreeSet<String>,
        updates: &mut Vec<RefUpdate>,
    ) -> Result<BTreeSet<String>, Error> {
        let mut apart = BTreeSet::new();
        let now = self.clock.now();
        for (name, refused) in self.store.refused_refs(origin, &destination.id)? {
            let Some(at) = updates.iter().position(|update| update.name == name) else {
                self.store
                    .forget_refused_ref(origin, &destination.id, &name)?;
                continue;
            };
            let changed = refused.source != updates[at].new
                || refused.config.as_ref() != Some(&destination.section_hash);
            let waited = now.duration_since(refused.last) >= self.config.rejected_retry_interval();
            if changed || waited || interrupted.contains(&name) {
                apart.insert(name);
            } else {
                updates.remove(at);
            }
        }
        Ok(apart)
    }

    /// Records a push that landed, and forgets that its ref was refused.
    pub(super) fn ref_landed(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        update: &RefUpdate,
    ) -> Result<(), Error> {
        let new = update.new.as_deref();
        self.store
            .record_push(origin, &destination.id, &update.name, new)?;
        Ok(self
            .store
            .forget_refused_ref(origin, &destination.id, &update.name)?)
    }

    /// Reports a ref push the destination refused, by name, and settles its intent. Whether
    /// the replica is owed it: one a hook refused holds nothing back, and is remembered, unless
    /// it deletes the branch that is still the default. That one is pushed again next cycle, as
    /// one refused for anything else is, and only a first archiving waits for it (ENG-62).
    pub(super) async fn ref_refused(
        &mut self,
        destination: &Destination,
        (origin, replica): (&Origin, &Replica),
        update: &RefUpdate,
        why: &str,
    ) -> Result<bool, Error> {
        self.store
            .clear_intent(origin, &destination.id, &update.name)?;
        // A ref name is the organization's, never a person's text (ADR 0016).
        tracing::warn!(
            repository = %origin.key,
            destination = %destination.id.destination,
            r#ref = %update.name,
            "a ref push was refused by the destination: {}",
            summary(why)
        );
        self.report.refs_refused += 1;
        if !refused_by_hook(why) {
            return Ok(true);
        }
        if self.still_default(destination, replica, update).await? {
            self.left_owed();
            return Ok(false);
        }
        let earlier = self
            .store
            .refused_refs(origin, &destination.id)?
            .remove(&update.name);
        let now = self.clock.now();
        let refused = RefusedRef {
            source: update.new.clone(),
            config: Some(destination.section_hash.clone()),
            first: earlier.map_or(now, |earlier| earlier.first),
            last: now,
        };
        self.store
            .record_refused_ref(origin, &destination.id, &update.name, &refused)?;
        Ok(false)
    }

    /// Whether `update` deletes the branch the replica has as its default, or may: a replica
    /// that can't be read doesn't say.
    async fn still_default(
        &mut self,
        destination: &Destination,
        replica: &Replica,
        update: &RefUpdate,
    ) -> Result<bool, Error> {
        let (None, Some(branch)) = (&update.new, update.name.strip_prefix("refs/heads/")) else {
            return Ok(false);
        };
        Ok(match self.read_replica(destination, replica).await? {
            Ok(current) => current.default_branch.as_deref() == Some(branch),
            Err(_) => true,
        })
    }
}
