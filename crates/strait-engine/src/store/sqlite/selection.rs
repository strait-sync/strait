// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `joined` and `unread` (ENG-58).

use jiff::Timestamp;
use rusqlite::{OptionalExtension, params};
use strait_sdk::model::Origin;

use super::{Sqlite, parse_time, time};
use crate::store::{DestinationId, Result, SelectionStore};

impl SelectionStore for Sqlite {
    fn joined(&self, destination: &DestinationId) -> Result<Option<Timestamp>> {
        self.connection
            .query_row(
                "SELECT since FROM joined WHERE sync = ?1 AND destination = ?2",
                params![destination.sync, destination.destination],
                |row| parse_time(row.get(0)?),
            )
            .optional()
    }

    fn record_joined(&mut self, destination: &DestinationId, at: Timestamp) -> Result<()> {
        self.connection.execute(
            "INSERT INTO joined (sync, destination, since) VALUES (?1, ?2, ?3)
             ON CONFLICT (sync, destination) DO NOTHING",
            params![destination.sync, destination.destination, time(at)],
        )?;
        Ok(())
    }

    fn set_unread(&mut self, sync: &str, repository: &Origin, since: Timestamp) -> Result<()> {
        self.connection.execute(
            "INSERT INTO unread (sync, instance, repository, since) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (sync, instance, repository) DO NOTHING",
            params![sync, repository.instance, repository.key, time(since)],
        )?;
        Ok(())
    }

    fn is_unread(&self, sync: &str, repository: &Origin) -> Result<bool> {
        self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM unread
                            WHERE sync = ?1 AND instance = ?2 AND repository = ?3)",
            params![sync, repository.instance, repository.key],
            |row| row.get(0),
        )
    }

    fn clear_unread(&mut self, sync: &str, repository: &Origin) -> Result<bool> {
        let cleared = self.connection.execute(
            "DELETE FROM unread WHERE sync = ?1 AND instance = ?2 AND repository = ?3",
            params![sync, repository.instance, repository.key],
        )?;
        Ok(cleared > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::sqlite::fixtures::*;

    #[test]
    fn an_unread_repository_is_cleared_once_and_a_destination_joins_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let first = Timestamp::from_second(1_000).unwrap();
        let later = Timestamp::from_second(2_000).unwrap();
        assert!(!store.clear_unread("main", &repository()).unwrap());
        store.set_unread("main", &repository(), first).unwrap();
        store.set_unread("main", &repository(), later).unwrap();
        assert!(store.is_unread("main", &repository()).unwrap());
        assert!(!store.is_unread("other", &repository()).unwrap());
        // Another sync of the same source reads it all the while.
        assert!(!store.clear_unread("other", &repository()).unwrap());
        assert!(store.clear_unread("main", &repository()).unwrap());
        assert!(!store.clear_unread("main", &repository()).unwrap());

        assert_eq!(store.joined(&destination()).unwrap(), None);
        store.record_joined(&destination(), first).unwrap();
        store.record_joined(&destination(), later).unwrap();
        assert_eq!(store.joined(&destination()).unwrap(), Some(first));
    }
}
