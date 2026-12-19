// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `schedule` and `sweeps` (ST-18).

use jiff::Timestamp;
use rusqlite::{OptionalExtension, params};

use super::{Sqlite, parse_time, time};
use crate::store::{Result, ScheduleStore};

impl ScheduleStore for Sqlite {
    fn due(&self, instance: &str, scope: &str, slot: &str) -> Result<Option<Timestamp>> {
        self.connection
            .query_row(
                "SELECT due FROM schedule WHERE instance = ?1 AND scope = ?2 AND slot = ?3",
                params![instance, scope, slot],
                |row| parse_time(row.get(0)?),
            )
            .optional()
    }

    fn set_due(&mut self, instance: &str, scope: &str, slot: &str, due: Timestamp) -> Result<()> {
        self.connection.execute(
            "INSERT INTO schedule (instance, scope, slot, due) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (instance, scope, slot) DO UPDATE SET due = excluded.due",
            params![instance, scope, slot, time(due)],
        )?;
        Ok(())
    }

    fn record_sweep(&mut self, sync: &str, at: Timestamp) -> Result<()> {
        self.connection.execute(
            "INSERT INTO sweeps (sync, completed) VALUES (?1, ?2)
             ON CONFLICT (sync) DO UPDATE SET completed = excluded.completed",
            params![sync, time(at)],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::sqlite::fixtures::open;

    fn at(second: i64) -> Timestamp {
        Timestamp::from_second(second).unwrap()
    }

    #[test]
    fn a_due_time_is_kept_per_instance_scope_and_slot() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        assert_eq!(store.due("github", "acme", "relation_probe").unwrap(), None);
        store
            .set_due("github", "acme", "relation_probe", at(3_600))
            .unwrap();
        store
            .set_due("github", "acme", "relation_probe", at(7_200))
            .unwrap();
        store.set_due("github", "", "actor_check", at(900)).unwrap();
        assert_eq!(
            store.due("github", "acme", "relation_probe").unwrap(),
            Some(at(7_200))
        );
        assert_eq!(
            store.due("github", "", "actor_check").unwrap(),
            Some(at(900))
        );
        assert_eq!(
            store.due("forgejo", "acme", "relation_probe").unwrap(),
            None
        );
    }

    #[test]
    fn the_last_completed_sweep_is_kept_per_sync() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let swept = |store: &Sqlite, sync: &str| -> Option<Timestamp> {
            store
                .connection
                .query_row(
                    "SELECT completed FROM sweeps WHERE sync = ?1",
                    params![sync],
                    |row| parse_time(row.get(0)?),
                )
                .optional()
                .unwrap()
        };
        store.record_sweep("main", at(300)).unwrap();
        store.record_sweep("main", at(600)).unwrap();
        assert_eq!(swept(&store, "main"), Some(at(600)));
        assert_eq!(swept(&store, "other"), None);
    }
}
