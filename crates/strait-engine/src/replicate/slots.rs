// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The cadences' next-due times in the state: what fell due is queued, and what ran falls due
//! again an interval on (ENG-10, ST-18).

use std::collections::BTreeSet;

use jiff::Timestamp;
use strait_sdk::model::ObjectKind;

use super::backlog::{Pending, Work};
use super::{Connected, Run};
use crate::Error;
use crate::schedule::cadence;
use crate::schedule::{Class, Slot};
use crate::store::ScheduleStore;

impl Run<'_> {
    /// Queues the cadences' work that fell due by `now`, but for what a sweep carries: the
    /// Actor checks of the source, and the reconciliation pass over each of the `reconciled`
    /// repositories.
    pub(super) fn queue_slots(
        &mut self,
        source: &Connected,
        pending: &mut Pending,
        reconciled: &BTreeSet<&str>,
        now: Timestamp,
    ) -> Result<(), Error> {
        let mut slots = vec![(Slot::ActorCheck, String::new())];
        let issues = Slot::Reconciliation(ObjectKind::Issue);
        slots.extend(reconciled.iter().map(|key| (issues, key.to_string())));
        for (slot, slot_scope) in slots {
            let interval = slot.interval(self.config);
            let name = slot.name();
            let due = match self.store.due(&source.instance, &slot_scope, &name)? {
                Some(due) => due,
                None => {
                    let first = slot.first_due(&source.instance, &slot_scope, now, interval);
                    self.store
                        .set_due(&source.instance, &slot_scope, &name, first)?;
                    first
                }
            };
            if due <= now {
                let work = Work::Slot(slot, slot_scope);
                pending
                    .backlog
                    .push(work, Class::Bounded, due, Some(due + interval));
            }
        }
        Ok(())
    }

    /// Records that a cadence's work ran: it falls due again an interval on (ENG-10). Actor
    /// checks have no work of their own yet: their slot keeps its cadence for the work a later
    /// release plugs in. A slot another sync on the instance ran meanwhile isn't due any more.
    pub(super) fn fire(
        &mut self,
        source: &Connected,
        slot: Slot,
        scope: &str,
    ) -> Result<(), Error> {
        let now = self.clock.now();
        let due = self.store.due(&source.instance, scope, &slot.name())?;
        if due.is_some_and(|due| due > now) {
            return Ok(());
        }
        self.ran(source, slot, scope, now)
    }

    /// Records that a cadence's work ran at `at`: it falls due an interval after the time
    /// it was due, or after `at` if it fell behind by more (ENG-10).
    pub(super) fn ran(
        &mut self,
        source: &Connected,
        slot: Slot,
        scope: &str,
        at: Timestamp,
    ) -> Result<(), Error> {
        let name = slot.name();
        let due = self.store.due(&source.instance, scope, &name)?;
        let next = cadence::next_due(due.unwrap_or(at), at, slot.interval(self.config));
        self.store.set_due(&source.instance, scope, &name, next)?;
        tracing::debug!(instance = %source.instance, slot = %name, %next, "slot ran");
        *self.report.slots.entry(name).or_default() += 1;
        Ok(())
    }
}
