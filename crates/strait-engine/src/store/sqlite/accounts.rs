// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The account behind each credential, `credential_accounts`, and Strait's own accounts on
//! each instance, `written_as` (ST-17).

use jiff::Timestamp;
use rusqlite::types::Type;
use rusqlite::{OptionalExtension, Row, params};
use strait_sdk::protocol;

use super::{Sqlite, count, stored};
use crate::pacing::budget::Account;
use crate::store::{AccountStore, Recorded, Result};

/// The account in a column, as budgets name it: `user:<id>` or `installation:<id>`.
fn account(row: &Row<'_>, column: usize) -> Result<Option<Account>> {
    let Some(text) = row.get::<_, Option<String>>(column)? else {
        return Ok(None);
    };
    let unread = |()| {
        let error = format!("{text:?} names no account").into();
        rusqlite::Error::FromSqlConversionFailure(column, Type::Text, error)
    };
    text.parse().map(Some).map_err(unread)
}

impl AccountStore for Sqlite {
    fn credential_account(&self, instance: &str, credential: &str) -> Result<Option<Recorded>> {
        let recorded = self.connection.query_row(
            "SELECT account, found FROM credential_accounts
             WHERE instance = ?1 AND credential = ?2",
            params![instance, credential],
            |row| Ok((account(row, 0)?, account(row, 1)?)),
        );
        let recorded = recorded.optional()?;
        Ok(recorded.and_then(|(account, found)| {
            Some(Recorded {
                account: account?,
                found,
            })
        }))
    }

    fn record_credential_account(
        &mut self,
        instance: &str,
        credential: &str,
        account: Account,
    ) -> Result<()> {
        self.connection.execute(
            "INSERT INTO credential_accounts (instance, credential, account)
             VALUES (?1, ?2, ?3)
             ON CONFLICT (instance, credential)
             DO UPDATE SET account = excluded.account, found = NULL, found_at = NULL",
            params![instance, credential, account.to_string()],
        )?;
        Ok(())
    }

    fn record_found_account(
        &mut self,
        instance: &str,
        credential: &str,
        found: Account,
        at: Timestamp,
    ) -> Result<()> {
        self.connection.execute(
            "UPDATE credential_accounts SET found = ?3, found_at = ?4
             WHERE instance = ?1 AND credential = ?2 AND found IS NOT ?3",
            params![instance, credential, found.to_string(), at.to_string()],
        )?;
        Ok(())
    }

    fn record_written_as(&mut self, instance: &str, account: &protocol::Account) -> Result<()> {
        self.connection.execute(
            "INSERT INTO written_as (instance, account, login) VALUES (?1, ?2, ?3)
             ON CONFLICT (instance, account) DO UPDATE SET login = excluded.login",
            params![instance, stored(account.id), account.login],
        )?;
        Ok(())
    }

    fn written_as(&self, instance: &str) -> Result<Vec<protocol::Account>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT account, login FROM written_as WHERE instance = ?1 ORDER BY account",
        )?;
        let accounts = statement.query_map([instance], |row| {
            Ok(protocol::Account {
                id: count(row.get(0)?),
                login: row.get(1)?,
            })
        })?;
        accounts.collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::sqlite::fixtures::open;

    #[test]
    fn a_credential_keeps_its_account_until_the_one_found_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let (ada, app) = (Account::User(7), Account::Installation(5678));
        let recorded = |store: &Sqlite, instance| store.credential_account(instance, "gh").unwrap();
        let at = |second| Timestamp::from_second(second).unwrap();
        // One not used yet has no account to be another than.
        store
            .record_found_account("github", "gh", app, at(1))
            .unwrap();
        assert_eq!(recorded(&store, "github"), None);

        store
            .record_credential_account("github", "gh", ada)
            .unwrap();
        for second in [2, 3] {
            store
                .record_found_account("github", "gh", app, at(second))
                .unwrap();
        }
        let mut store = open(&dir);
        let waiting = Recorded {
            account: ada,
            found: Some(app),
        };
        assert_eq!(recorded(&store, "github"), Some(waiting));
        // Ids are an instance's own: the same key on another names another credential.
        assert_eq!(recorded(&store, "home"), None);
        let found_at = |store: &Sqlite| {
            let sql = "SELECT found_at FROM credential_accounts";
            let row = |row: &Row<'_>| row.get::<_, Option<String>>(0);
            store.connection.query_row(sql, [], row).unwrap()
        };
        assert_eq!(found_at(&store), Some(at(2).to_string()), "the first time");

        store
            .record_credential_account("github", "gh", app)
            .unwrap();
        let accepted = Recorded {
            account: app,
            found: None,
        };
        assert_eq!(recorded(&store, "github"), Some(accepted));
        assert_eq!(found_at(&store), None);
    }

    #[test]
    fn every_account_strait_wrote_as_stays_under_its_latest_login() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let account = |id, login: &str| protocol::Account {
            id,
            login: login.into(),
        };
        for (instance, id, login) in [
            ("home", 4, "strait-bot"),
            ("home", 9, "strait-after"),
            ("lab", 4, "someone"),
            ("home", 4, "strait-renamed"),
        ] {
            store
                .record_written_as(instance, &account(id, login))
                .unwrap();
        }
        assert_eq!(
            store.written_as("home").unwrap(),
            [account(4, "strait-renamed"), account(9, "strait-after")]
        );
        assert_eq!(store.written_as("other").unwrap(), []);
    }
}
