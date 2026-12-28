// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The account behind each credential, `credential_accounts`, and Strait's own accounts on
//! each instance, `written_as` (ST-17).

use rusqlite::{OptionalExtension, params};
use strait_sdk::protocol::Account;

use super::{Sqlite, count, stored};
use crate::store::{AccountStore, Result};

impl AccountStore for Sqlite {
    fn credential_account(&self, instance: &str, credential: &str) -> Result<Option<String>> {
        self.connection
            .query_row(
                "SELECT account FROM credential_accounts WHERE instance = ?1 AND credential = ?2",
                params![instance, credential],
                |row| row.get(0),
            )
            .optional()
    }

    fn record_credential_account(
        &mut self,
        instance: &str,
        credential: &str,
        account: &str,
    ) -> Result<()> {
        self.connection.execute(
            "INSERT INTO credential_accounts (instance, credential, account)
             VALUES (?1, ?2, ?3)
             ON CONFLICT (instance, credential) DO UPDATE SET account = excluded.account",
            params![instance, credential, account],
        )?;
        Ok(())
    }

    fn record_written_as(&mut self, instance: &str, account: &Account) -> Result<()> {
        self.connection.execute(
            "INSERT INTO written_as (instance, account, login) VALUES (?1, ?2, ?3)
             ON CONFLICT (instance, account) DO UPDATE SET login = excluded.login",
            params![instance, stored(account.id), account.login],
        )?;
        Ok(())
    }

    fn written_as(&self, instance: &str) -> Result<Vec<Account>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT account, login FROM written_as WHERE instance = ?1 ORDER BY account",
        )?;
        let accounts = statement.query_map([instance], |row| {
            Ok(Account {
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
    fn a_credential_keeps_the_account_recorded_until_another_takes_its_place() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        assert_eq!(store.credential_account("github", "gh").unwrap(), None);
        store
            .record_credential_account("github", "gh", "user:7")
            .unwrap();
        let mut store = open(&dir);
        let recorded = |store: &Sqlite, instance, credential| {
            store.credential_account(instance, credential).unwrap()
        };
        assert_eq!(recorded(&store, "github", "gh").unwrap(), "user:7");
        // Ids are an instance's own: the same key on another names another credential.
        assert_eq!(recorded(&store, "home", "gh"), None);

        store
            .record_credential_account("github", "gh", "installation:5678")
            .unwrap();
        assert_eq!(
            recorded(&store, "github", "gh").unwrap(),
            "installation:5678"
        );
    }

    #[test]
    fn every_account_strait_wrote_as_stays_under_its_latest_login() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let account = |id, login: &str| Account {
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
