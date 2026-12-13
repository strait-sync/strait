// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `unreadable_responses`, `origin_failures`, `budgets`, `budget_spends` and
//! `budget_accounts` (ENG-13, ENG-88, ST-18).

use std::collections::BTreeMap;

use jiff::Timestamp;
use rusqlite::{OptionalExtension, params};

use super::{Sqlite, count, parse_time, stored, time};
use crate::pacing::budget::{Saved, SavedBudget};
use crate::store::{PacingStore, Result};

impl PacingStore for Sqlite {
    fn unreadable_since(&self, instance: &str) -> Result<Option<Timestamp>> {
        self.connection
            .query_row(
                "SELECT since FROM unreadable_responses WHERE instance = ?1",
                params![instance],
                |row| parse_time(row.get(0)?),
            )
            .optional()
    }

    fn record_unreadable(&mut self, instance: &str, at: Timestamp) -> Result<()> {
        self.connection.execute(
            "INSERT INTO unreadable_responses (instance, since, last_seen) VALUES (?1, ?2, ?2)
             ON CONFLICT (instance) DO UPDATE SET last_seen = excluded.last_seen",
            params![instance, time(at)],
        )?;
        Ok(())
    }

    fn clear_unreadable(&mut self, instance: &str) -> Result<()> {
        self.connection.execute(
            "DELETE FROM unreadable_responses WHERE instance = ?1",
            params![instance],
        )?;
        Ok(())
    }

    fn failure_starts(&self) -> Result<BTreeMap<String, Timestamp>> {
        let mut statement = self
            .connection
            .prepare("SELECT origin, since FROM origin_failures")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, parse_time(row.get(1)?)?))
        })?;
        rows.collect()
    }

    fn record_failure_starts(&mut self, starts: &BTreeMap<String, Timestamp>) -> Result<()> {
        let transaction = self.connection.transaction()?;
        transaction.execute("DELETE FROM origin_failures", [])?;
        for (origin, since) in starts {
            transaction.execute(
                "INSERT INTO origin_failures (origin, since) VALUES (?1, ?2)",
                params![origin, time(*since)],
            )?;
        }
        transaction.commit()
    }

    fn budgets(&self) -> Result<Saved> {
        let mut statement = self.connection.prepare(
            "SELECT instance, holder, bucket, blocked_until, reported_limit,
                    reported_remaining, reported_reset
             FROM budgets ORDER BY instance, holder, bucket",
        )?;
        let mut budgets = statement
            .query_map([], |row| {
                let reported = match (
                    row.get::<_, Option<i64>>(4)?.map(count),
                    row.get::<_, Option<i64>>(5)?.map(count),
                    row.get::<_, Option<String>>(6)?,
                ) {
                    (Some(limit), Some(remaining), Some(reset)) => {
                        Some((limit, remaining, parse_time(reset)?))
                    }
                    _ => None,
                };
                Ok(SavedBudget {
                    instance: row.get(0)?,
                    holder: row.get(1)?,
                    bucket: row.get(2)?,
                    spends: Vec::new(),
                    blocked_until: row
                        .get::<_, Option<String>>(3)?
                        .map(parse_time)
                        .transpose()?,
                    reported,
                })
            })?
            .collect::<Result<Vec<_>>>()?;
        let mut statement = self.connection.prepare(
            "SELECT at, cost FROM budget_spends
             WHERE instance = ?1 AND holder = ?2 AND bucket = ?3 ORDER BY at",
        )?;
        for budget in &mut budgets {
            budget.spends = statement
                .query_map(
                    params![budget.instance, budget.holder, budget.bucket],
                    |row| Ok((parse_time(row.get(0)?)?, count(row.get(1)?))),
                )?
                .collect::<Result<_>>()?;
        }
        let mut statement = self.connection.prepare(
            "SELECT instance, credential, account FROM budget_accounts
             ORDER BY instance, credential",
        )?;
        let accounts = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<_>>()?;
        Ok(Saved { budgets, accounts })
    }

    fn record_budgets(&mut self, saved: &Saved) -> Result<()> {
        let transaction = self.connection.transaction()?;
        transaction.execute_batch(
            "DELETE FROM budgets; DELETE FROM budget_spends; DELETE FROM budget_accounts;",
        )?;
        for budget in &saved.budgets {
            let (limit, remaining, reset) = match budget.reported {
                Some((limit, remaining, reset)) => (
                    Some(stored(limit)),
                    Some(stored(remaining)),
                    Some(time(reset)),
                ),
                None => (None, None, None),
            };
            transaction.execute(
                "INSERT INTO budgets (instance, holder, bucket, blocked_until, reported_limit,
                     reported_remaining, reported_reset)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    budget.instance,
                    budget.holder,
                    budget.bucket,
                    budget.blocked_until.map(time),
                    limit,
                    remaining,
                    reset
                ],
            )?;
            let mut insert = transaction.prepare_cached(
                "INSERT INTO budget_spends (instance, holder, bucket, at, cost)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for (at, cost) in &budget.spends {
                insert.execute(params![
                    budget.instance,
                    budget.holder,
                    budget.bucket,
                    time(*at),
                    stored(*cost)
                ])?;
            }
        }
        for (instance, credential, account) in &saved.accounts {
            transaction.execute(
                "INSERT INTO budget_accounts (instance, credential, account) VALUES (?1, ?2, ?3)",
                params![instance, credential, account],
            )?;
        }
        transaction.commit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::sqlite::fixtures::*;

    #[test]
    fn the_starts_of_runs_of_failures_are_kept_as_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let mut store = Sqlite::open(&path).unwrap();
        assert!(store.failure_starts().unwrap().is_empty());
        let starts = BTreeMap::from([
            (
                "https://a.example".to_string(),
                Timestamp::from_second(1_000).unwrap(),
            ),
            (
                "https://b.example:3000".to_string(),
                Timestamp::from_second(2_000).unwrap(),
            ),
        ]);
        store.record_failure_starts(&starts).unwrap();
        drop(store);
        let mut store = Sqlite::open(&path).unwrap();
        assert_eq!(store.failure_starts().unwrap(), starts, "across a restart");
        store.record_failure_starts(&BTreeMap::new()).unwrap();
        assert!(store.failure_starts().unwrap().is_empty());
    }

    #[test]
    fn the_budgets_are_kept_as_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let mut store = Sqlite::open(&path).unwrap();
        assert_eq!(store.budgets().unwrap(), Saved::default());
        let at = |second| Timestamp::from_second(second).unwrap();
        let saved = Saved {
            budgets: vec![
                SavedBudget {
                    instance: "alpha".into(),
                    holder: "credential:c".into(),
                    bucket: "api".into(),
                    spends: vec![(at(1_000), 1)],
                    blocked_until: None,
                    reported: None,
                },
                SavedBudget {
                    instance: "github".into(),
                    holder: "user:7".into(),
                    bucket: "graphql".into(),
                    spends: vec![(at(1_000), 2), (at(1_001), 5)],
                    blocked_until: Some(at(1_120)),
                    reported: Some((5_000, 4_321, at(4_600))),
                },
            ],
            accounts: vec![("github".into(), "pat".into(), "user:7".into())],
        };
        store.record_budgets(&saved).unwrap();
        drop(store);
        let mut store = Sqlite::open(&path).unwrap();
        assert_eq!(store.budgets().unwrap(), saved, "across a restart");
        store.record_budgets(&Saved::default()).unwrap();
        assert_eq!(store.budgets().unwrap(), Saved::default());
    }

    #[test]
    fn a_run_of_unreadable_responses_keeps_its_start_until_a_success() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let first = Timestamp::from_second(1_000).unwrap();
        let second = Timestamp::from_second(2_000).unwrap();
        assert_eq!(store.unreadable_since("home").unwrap(), None);
        store.record_unreadable("home", first).unwrap();
        store.record_unreadable("home", second).unwrap();
        assert_eq!(store.unreadable_since("home").unwrap(), Some(first));
        assert_eq!(store.unreadable_since("github").unwrap(), None);
        store.clear_unreadable("home").unwrap();
        assert_eq!(store.unreadable_since("home").unwrap(), None);
        store.record_unreadable("home", second).unwrap();
        assert_eq!(store.unreadable_since("home").unwrap(), Some(second));
    }
}
