// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The copies that name a renamed or a ghosted Actor as they were, written again: bounded work,
//! after source changes, and before them once its deadline comes too close (ENG-7, ENG-8,
//! ENG-56). What goes before them shares about 500 objects an hour on each destination instance.

use jiff::{SignedDuration, Timestamp};

use strait_sdk::protocol::Swept;

use super::drain::selected;
use super::queues::{QueueKey, Share};
use super::sweep::Sweep;
use super::{Connected, Destination, Run};
use crate::Error;
use crate::pacing::attribution::{AttributionPace, HOURLY};
use crate::store::{ActorStore, Authority, Outdated, RepositoryStore, Work};

/// The most requests one header takes on a destination, GitLab's: the read of the copy, then the
/// connector's own read before its write, the write, and its read back.
const REQUESTS: u64 = 4;

/// A drain of such copies under way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Attributing {
    /// The destination instance it writes to.
    pub(super) instance: String,
    /// Whether it goes before source changes: only the instance's share of the hour does.
    pub(super) before_changes: bool,
}

impl Run<'_> {
    /// The repositories a destination selects with copies that name an Actor as they were, and
    /// what of them, starting with the repository `from`. One whose replica takes no writes has
    /// none to write, nor has one still provisioning before its own steps are done (GIT-28).
    fn outdated<'s>(
        &self,
        sweep: &'s Sweep,
        destination: &Destination,
        from: Option<&str>,
    ) -> Result<Vec<(&'s Swept, Outdated)>, Error> {
        let source = &sweep.source.instance;
        let mut outdated = self.store.outdated(source, &destination.id)?;
        let mut found = Vec::new();
        if outdated.is_empty() {
            return Ok(found);
        }
        for swept in selected(sweep, destination, from) {
            let repository = &swept.repository.origin;
            let Some(outdated) = outdated.remove(&repository.key) else {
                continue;
            };
            let replica = self.store.replica(repository, &destination.id)?;
            let takes =
                |authority: Authority| authority.writes() && authority != Authority::Provisioning;
            if replica.is_some_and(|replica| takes(replica.authority)) {
                found.push((swept, outdated));
            }
        }
        Ok(found)
    }

    /// The copies of a queue's destinations that name an Actor as they were: when the change
    /// that has waited longest was found, if there are any. Their count is shared with the
    /// instance's other queues, as the pace is.
    pub(super) fn attribution_waiting(
        &self,
        queue: &QueueKey,
        shares: &[Share],
    ) -> Result<Option<Timestamp>, Error> {
        let (mut objects, mut since) = (0, None);
        for share in shares {
            for (_, outdated) in self.outdated(&share.sweep, share.destination(), None)? {
                objects += outdated.copies;
                since = [since, outdated.since].into_iter().flatten().min();
            }
        }
        if let Some(share) = shares.first() {
            let instance = &share.destination().connected.instance;
            let pace = self.pacing.attribution();
            pace.set_waiting(instance, queue.namespace(), objects);
        }
        Ok(since)
    }

    /// Whether they go before the queue's source changes: their slack is below the time that
    /// the instance's take (ENG-8).
    pub(super) fn attribution_presses(&self, since: Timestamp, destination: &Destination) -> bool {
        let instance = &destination.connected.instance;
        let objects = self.pacing.attribution().waiting(instance);
        let now = self.clock.now();
        let deadline = self.attribution_deadline(since);
        if now >= deadline {
            tracing::warn!(
                %instance,
                objects,
                %since,
                "copies still name a renamed or deleted account as it was past the attribution \
                 bound: {HOURLY} an hour are written again before source changes, the others as \
                 the destination's budget allows"
            );
        }
        deadline.duration_since(now) < self.time_to_attribute(destination, objects)
    }

    /// Writes one destination's copies again that name an Actor as they were, as far as this
    /// run's time goes, and the instance's share where they go before source changes (ENG-56):
    /// each repository's as a batch of its own. Returns the repository to start with next time,
    /// if some were left.
    pub(super) async fn drain_attribution(
        &mut self,
        source: &Connected,
        sweep: &Sweep,
        destination: &Destination,
        (from, before_changes): (Option<&str>, bool),
    ) -> Result<Option<String>, Error> {
        let outdated = self.outdated(sweep, destination, from)?;
        let instance = destination.connected.instance.clone();
        self.attributing = Some(Attributing {
            instance,
            before_changes,
        });
        let mut resume = Ok(None);
        for (swept, _) in outdated {
            if self.stopping() {
                resume = Ok(Some(swept.repository.origin.key.clone()));
                break;
            }
            let drained = self
                .drain_again(source, sweep, destination, swept, Work::Attribution)
                .await;
            if let Err(error) = drained {
                resume = Err(error);
                break;
            }
        }
        self.attributing = None;
        resume
    }

    /// When the copies crediting an Actor are to be written again, whose change was found at
    /// `since`: within the attribution bound of the change, which a check found an interval
    /// late at worst (ENG-10, ENG-56).
    fn attribution_deadline(&self, since: Timestamp) -> Timestamp {
        since + (self.config.attribution_bound() - self.config.actor_check_interval())
    }

    /// How long `objects` take at the current pace, the wait for the next cycle included.
    fn time_to_attribute(&self, destination: &Destination, objects: u64) -> SignedDuration {
        let (instance, requests) = (&destination.connected.instance, objects * REQUESTS);
        let paced = self.pacing.budgets().time_for(instance, requests);
        let paced = paced.max(AttributionPace::time_for(objects));
        paced.saturating_add(self.config.cycle())
    }

    /// Counts a copy written, where it is one of them.
    pub(super) fn count_attributed(&mut self) {
        if let Some(Attributing { instance, .. }) = &self.attributing {
            self.pacing.attribution().count(instance, self.clock.now());
        }
    }
}
