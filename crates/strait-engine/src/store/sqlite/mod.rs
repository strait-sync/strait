// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The sync state in SQLite: `state.sqlite`, in WAL mode so readers never block the writer
//! (ST-2).

mod accounts;
mod actors;
mod attachments;
mod capabilities;
mod config;
mod deletions;
mod gaps;
mod lfs;
mod migrations;
mod milestones;
mod not_provisioned;
mod objects;
mod orphans;
mod pacing;
mod pending;
mod references;
mod refs;
mod rejections;
mod relations;
mod releases;
mod repositories;
mod schedule;
mod selection;
mod techniques;
mod tombstones;

use std::path::Path;

use jiff::Timestamp;
use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, OpenFlags, ffi};

use migrations::MIGRATIONS;

pub(crate) struct Sqlite {
    connection: Connection,
}

impl Sqlite {
    /// Opens the state, migrating it to this release's version. A state a newer release
    /// migrated is refused: this one would misread it.
    pub(crate) fn open(path: &Path) -> std::result::Result<Sqlite, crate::Error> {
        let connection = Connection::open(path)?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        let mut store = Sqlite { connection };
        store.migrate()?;
        Ok(store)
    }

    /// Opens the state to read it alone, beside a process that writes it, and leaves its files
    /// as they are: an earlier release's is migrated in a copy in memory, so that it reads as
    /// the next [`open`](Self::open) will have it. None where there is no state yet.
    pub(crate) fn read(path: &Path) -> std::result::Result<Option<Sqlite>, crate::Error> {
        let reading = || crate::Error::io(format!("reading {}", path.display()));
        let path = std::path::absolute(path).map_err(reading())?;
        match std::fs::metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            found => found.map_err(reading())?,
        };
        let mut uri = url::Url::from_file_path(&path).expect("an absolute path");
        // A log beside it holds what isn't in the file yet, and is read through its index,
        // which SQLite makes again from the log where it was lost. With no log, SQLite would
        // make both: nothing writes, so it needs neither.
        let mut log = path.into_os_string();
        log.push("-wal");
        if !Path::new(&log).exists() {
            uri.set_query(Some("immutable=1"));
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let connection = Connection::open_with_flags(uri.as_str(), flags)?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        let store = Sqlite { connection };
        if store.version()? == MIGRATIONS.len() {
            return Ok(Some(store));
        }
        let mut copy = store.copied()?;
        copy.migrate()?;
        Ok(Some(copy))
    }

    /// A copy of the state in memory, as it stands at one moment.
    fn copied(&self) -> std::result::Result<Sqlite, crate::Error> {
        let mut connection = Connection::open_in_memory()?;
        // Every page in one step, which waits for a lock no longer than any read does.
        let copied = Backup::new(&self.connection, &mut connection)?.step(-1)?;
        if copied != StepResult::Done {
            let busy = ffi::Error::new(ffi::SQLITE_BUSY);
            return Err(rusqlite::Error::SqliteFailure(busy, None).into());
        }
        Ok(Sqlite { connection })
    }

    /// How many migrations the state has run. More than this release knows is refused.
    fn version(&self) -> std::result::Result<usize, crate::Error> {
        let version: i64 = self
            .connection
            .pragma_query_value(None, "user_version", |row| row.get(0))?;
        let done = usize::try_from(version).unwrap_or(0);
        if done > MIGRATIONS.len() {
            return Err(crate::Error::NewerState {
                found: version,
                known: MIGRATIONS.len(),
            });
        }
        Ok(done)
    }

    fn migrate(&mut self) -> std::result::Result<(), crate::Error> {
        let done = self.version()?;
        if done == MIGRATIONS.len() {
            return Ok(());
        }
        let transaction = self.connection.transaction()?;
        for step in &MIGRATIONS[done..] {
            transaction.execute_batch(step)?;
        }
        transaction.pragma_update(None, "user_version", MIGRATIONS.len() as i64)?;
        Ok(transaction.commit()?)
    }
}

/// A count as SQLite stores it, an `INTEGER`.
fn stored(count: u64) -> i64 {
    i64::try_from(count).unwrap_or(i64::MAX)
}

fn count(stored: i64) -> u64 {
    u64::try_from(stored).unwrap_or(0)
}

fn time(timestamp: Timestamp) -> String {
    timestamp.to_string()
}

fn parse_time(text: String) -> rusqlite::Result<Timestamp> {
    text.parse().map_err(|error: jiff::Error| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, error.into())
    })
}

#[cfg(test)]
mod fixtures {
    use rusqlite::params;
    use strait_sdk::model::{ObjectKind, Origin};
    use strait_sdk::protocol::Namespace;

    use super::*;
    use crate::store::{DestinationId, NamespaceOf, ObjectRecord, ObjectStore};

    pub(super) fn repository() -> Origin {
        Origin {
            instance: "github".into(),
            kind: ObjectKind::Repository,
            key: "4242".into(),
        }
    }

    pub(super) fn destination() -> DestinationId {
        DestinationId {
            sync: "main".into(),
            destination: "home".into(),
        }
    }

    pub(super) fn open(dir: &tempfile::TempDir) -> Sqlite {
        Sqlite::open(&dir.path().join("state.sqlite")).unwrap()
    }

    pub(super) fn issue(key: &str) -> Origin {
        Origin {
            instance: "github".into(),
            kind: ObjectKind::Issue,
            key: key.into(),
        }
    }

    pub(super) fn actor(id: u64, login: &str) -> strait_sdk::model::Actor {
        strait_sdk::model::Actor {
            instance: "github".into(),
            id,
            login: login.into(),
            url: format!("https://github.com/{login}"),
            kind: strait_sdk::model::ActorKind::User,
        }
    }

    pub(super) fn record(
        store: &mut Sqlite,
        key: &str,
        number: u64,
        fingerprint: &str,
        actors: &[(&strait_sdk::model::Actor, &'static str)],
    ) {
        let origin = issue(key);
        let repository = repository();
        store
            .record_object(
                &ObjectRecord {
                    origin: &origin,
                    repository: &repository,
                    number: Some(number),
                    parent: None,
                    tag: None,
                    created_at: None,
                    fingerprint,
                    actors: actors.to_vec(),
                },
                Timestamp::UNIX_EPOCH,
            )
            .unwrap();
    }

    pub(super) fn organization(login: &str) -> Namespace {
        Namespace {
            kind: strait_sdk::protocol::NamespaceKind::Organization,
            login: login.into(),
        }
    }

    /// A sync's or a destination's recorded kind, login, id and node id.
    pub(super) fn recorded(
        store: &Sqlite,
        of: &NamespaceOf,
    ) -> (String, String, Option<i64>, Option<String>) {
        let row =
            |row: &rusqlite::Row<'_>| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?));
        match of {
            NamespaceOf::Source(sync) => store.connection.query_row(
                "SELECT source_kind, source_login, source_id, source_node_id
                 FROM config_syncs WHERE key = ?1",
                params![sync],
                row,
            ),
            NamespaceOf::Destination(destination) => store.connection.query_row(
                "SELECT kind, login, namespace_id, node_id FROM config_destinations
                 WHERE sync = ?1 AND key = ?2",
                params![destination.sync, destination.destination],
                row,
            ),
        }
        .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::open;

    #[test]
    fn the_state_is_in_wal_mode() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let mode: String = store
            .connection
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
    }
}
