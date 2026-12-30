// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What a source's ids and dates are read as: KIT-C13.

use std::collections::BTreeSet;

use jiff::civil::Date;
use strait_sdk::model::{ObjectKind, Snapshot};
use strait_sdk::protocol::{Actors, CheckedActor};

use super::World;
use crate::report::{Checked, Flaw, Parts, ensure};
use crate::stage::Change;
use crate::subject::Party;

impl World<'_> {
    /// KIT-C13.
    pub(super) async fn accounts_and_dates(&self, parts: &mut Parts) {
        if let Err(flaw) = self.source() {
            return parts.add("a source's accounts and dates", Err(flaw));
        }
        let found = self.accounts_found().await;
        parts.add("accounts by their ids", found);
        let dated = self.due_dates().await;
        parts.add("milestones' due dates", dated);
    }

    async fn accounts_found(&self) -> Checked {
        let accounts = self.subject.stage.accounts().await?;
        let ids: Vec<u64> = accounts.iter().map(|account| account.id).collect();
        let logins = self.resolve(self.main(), ids).await?;
        for account in accounts {
            ensure(
                logins.contains(&(account.id, account.login)),
                "an id resolves to another account, or to none",
            )?;
        }
        Ok(())
    }

    /// The logins of the accounts a connector finds by their ids, asked for together.
    pub(super) async fn resolve(
        &self,
        party: &Party,
        ids: Vec<u64>,
    ) -> Result<BTreeSet<(u64, String)>, Flaw> {
        let mut found = BTreeSet::new();
        let mut cursor = None;
        loop {
            let actors = Actors {
                afresh: ids.clone(),
                cursor,
                ids: ids.clone(),
            };
            let answered = party.connector.actors(actors).await?;
            ensure(
                !answered.one_by_one.unwrap_or(false),
                "the accounts are found one at a time",
            )?;
            for actor in answered.actors {
                if let CheckedActor::Found { actor } = actor {
                    found.insert((actor.id, actor.login));
                }
            }
            if !answered.more.unwrap_or(false) {
                return Ok(found);
            }
            cursor = Some(answered.cursor);
        }
    }

    async fn due_dates(&self) -> Checked {
        let watched = self.watched("dates").await?;
        // Either side of the hour change, and the last day of a year.
        let dates = [
            Date::constant(2030, 3, 31),
            Date::constant(2030, 7, 1),
            Date::constant(2030, 12, 31),
        ];
        let mut made = Vec::new();
        for due in dates {
            let title = match due.month() {
                3 => "Kit spring",
                7 => "Kit summer",
                _ => "Kit winter",
            };
            let change = Change::CreateMilestone {
                title,
                due: Some(due),
            };
            let created = self.subject.stage.change(&watched.path, change).await?;
            made.push((created.key, due));
        }
        self.subject.stage.settle().await;
        let listed = self.listed(&watched, ObjectKind::Milestone, None).await?;
        for (key, due) in made {
            let read = listed.snapshots.iter().find_map(|snapshot| match snapshot {
                Snapshot::Milestone(read) if read.origin.key == key => Some(read.due),
                _ => None,
            });
            let read =
                read.ok_or_else(|| Flaw::failed("the listing doesn't return a milestone"))?;
            ensure(read == Some(due), "a due date reads back as another day")?;
        }
        Ok(())
    }
}
