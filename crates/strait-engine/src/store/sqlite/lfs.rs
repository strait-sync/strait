// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `lfs_allowance`: the bytes spent per source namespace and month (GIT-22).

use rusqlite::{OptionalExtension, params};

use super::Sqlite;
use crate::store::{LfsMonth, LfsStore, Result};

impl LfsStore for Sqlite {
    fn lfs_spent(&self, month: &LfsMonth<'_>) -> Result<u64> {
        let spent: Option<i64> = self
            .connection
            .query_row(
                "SELECT spent FROM lfs_allowance
                 WHERE instance = ?1 AND namespace = ?2 AND month = ?3",
                params![month.instance, month.namespace, month.month],
                |row| row.get(0),
            )
            .optional()?;
        Ok(spent.map_or(0, |spent| spent.max(0) as u64))
    }

    fn charge_lfs(&mut self, month: &LfsMonth<'_>, bytes: u64) -> Result<()> {
        let bytes = i64::try_from(bytes).unwrap_or(i64::MAX);
        self.connection.execute(
            "INSERT INTO lfs_allowance (instance, namespace, month, spent)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (instance, namespace, month)
             DO UPDATE SET spent = min(spent + excluded.spent, 9223372036854775807)",
            params![month.instance, month.namespace, month.month, bytes],
        )?;
        Ok(())
    }

    fn refund_lfs(&mut self, month: &LfsMonth<'_>, bytes: u64) -> Result<()> {
        let bytes = i64::try_from(bytes).unwrap_or(i64::MAX);
        self.connection.execute(
            "UPDATE lfs_allowance SET spent = max(spent - ?4, 0)
             WHERE instance = ?1 AND namespace = ?2 AND month = ?3",
            params![month.instance, month.namespace, month.month, bytes],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::sqlite::fixtures::open;

    fn month(month: &str) -> LfsMonth<'_> {
        LfsMonth {
            instance: "github",
            namespace: "acme",
            month,
        }
    }

    /// GIT-22: each month counts from nothing, per namespace, and what a download didn't
    /// bring is given back, never below nothing.
    #[test]
    fn the_allowance_counts_per_namespace_and_month() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        assert_eq!(store.lfs_spent(&month("2026-12")).unwrap(), 0);
        store.charge_lfs(&month("2026-12"), 300).unwrap();
        store.charge_lfs(&month("2026-12"), 200).unwrap();
        assert_eq!(store.lfs_spent(&month("2026-12")).unwrap(), 500);
        assert_eq!(store.lfs_spent(&month("2027-01")).unwrap(), 0);
        let other = LfsMonth {
            namespace: "globex",
            ..month("2026-12")
        };
        assert_eq!(store.lfs_spent(&other).unwrap(), 0);

        store.refund_lfs(&month("2026-12"), 200).unwrap();
        assert_eq!(store.lfs_spent(&month("2026-12")).unwrap(), 300);
        store.refund_lfs(&month("2026-12"), 1_000).unwrap();
        assert_eq!(store.lfs_spent(&month("2026-12")).unwrap(), 0);
        store.refund_lfs(&month("2027-01"), 1).unwrap();
        assert_eq!(store.lfs_spent(&month("2027-01")).unwrap(), 0);

        store.charge_lfs(&month("2026-12"), u64::MAX).unwrap();
        store.charge_lfs(&month("2026-12"), u64::MAX).unwrap();
        assert_eq!(store.lfs_spent(&month("2026-12")).unwrap(), i64::MAX as u64);
    }
}
