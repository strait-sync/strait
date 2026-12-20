// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `capabilities` (ST-16).

use jiff::Timestamp;
use rusqlite::params;

use super::{Sqlite, time};
use crate::store::{CapabilityStore, Result};

/// A capability's value once an outcome lowered it.
const DOWNGRADED: &str = "downgraded";

impl CapabilityStore for Sqlite {
    fn downgraded(&self, scope: &str, capability: &str) -> Result<bool> {
        self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM capabilities
                            WHERE scope = ?1 AND capability = ?2 AND value = ?3)",
            params![scope, capability, DOWNGRADED],
            |row| row.get(0),
        )
    }

    fn downgrade(
        &mut self,
        scope: &str,
        capability: &str,
        reason: &str,
        since: Timestamp,
    ) -> Result<bool> {
        let changed = self.connection.execute(
            "INSERT INTO capabilities (scope, capability, value, source, since, reason)
             VALUES (?1, ?2, ?3, 'outcome', ?4, ?5)
             ON CONFLICT (scope, capability) DO UPDATE
                SET value = excluded.value, source = excluded.source,
                    since = excluded.since, reason = excluded.reason
              WHERE value <> excluded.value",
            params![scope, capability, DOWNGRADED, time(since), reason],
        )?;
        Ok(changed > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::sqlite::fixtures::*;

    #[test]
    fn a_capability_is_downgraded_once_and_keeps_its_since() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let first = Timestamp::from_second(1_000).unwrap();
        let later = Timestamp::from_second(2_000).unwrap();
        assert!(!store.downgraded("home", "repository.visibility").unwrap());
        assert!(
            store
                .downgrade("home", "repository.visibility", "dropped", first)
                .unwrap()
        );
        assert!(
            !store
                .downgrade("home", "repository.visibility", "dropped", later)
                .unwrap()
        );
        assert!(store.downgraded("home", "repository.visibility").unwrap());
        assert!(!store.downgraded("other", "repository.visibility").unwrap());
        let since: String = store
            .connection
            .query_row("SELECT since FROM capabilities", [], |row| row.get(0))
            .unwrap();
        assert_eq!(since, time(first));
        // Kept across a restart (ST-A3).
        drop(store);
        let store = open(&dir);
        assert!(store.downgraded("home", "repository.visibility").unwrap());
    }
}
