// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The sync state in SQLite: `state.sqlite`, in WAL mode so readers never block the writer
//! (ST-2).

use std::collections::BTreeMap;
use std::path::Path;

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{
    CopyKey, Cursor, KnownCount, Namespace, ProbedNamespace, ReplicaKey, RepositoryPath,
};

use crate::address::Repository;
use crate::pacing::budget::{Saved, SavedBudget};

use super::{
    Authority, ConfigKeys, CopyRecord, DestinationId, Intent, Lookup, NamespaceOf, ObjectRecord,
    Queued, RecordedCopy, Refs, Replica, Result, SourceRefs,
};
use super::{ConfigStore, ObjectStore, PacingStore, RepositoryStore};

/// Each version's step, in order: a file at version `n` has run the first `n` (ST-1).
const MIGRATIONS: [&str; 7] = [V1, V2, V3, V4, V5, V6, V7];

const V1: &str = "
CREATE TABLE config_instances (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL
);
CREATE TABLE config_syncs (
    key TEXT PRIMARY KEY,
    source_instance TEXT NOT NULL,
    source_org TEXT NOT NULL
);
CREATE TABLE config_destinations (
    sync TEXT NOT NULL,
    key TEXT NOT NULL,
    instance TEXT NOT NULL,
    org TEXT NOT NULL,
    PRIMARY KEY (sync, key)
);
CREATE TABLE objects (
    instance TEXT NOT NULL,
    kind TEXT NOT NULL,
    key TEXT NOT NULL,
    detected_at TEXT NOT NULL,
    PRIMARY KEY (instance, kind, key)
);
CREATE TABLE copies (
    instance TEXT NOT NULL,
    kind TEXT NOT NULL,
    key TEXT NOT NULL,
    sync TEXT NOT NULL,
    destination TEXT NOT NULL,
    copy_instance TEXT NOT NULL,
    copy_key TEXT NOT NULL,
    copy_owner TEXT NOT NULL,
    copy_name TEXT NOT NULL,
    status TEXT NOT NULL,
    PRIMARY KEY (instance, kind, key, sync, destination),
    UNIQUE (copy_instance, kind, copy_key)
);
CREATE TABLE authority (
    instance TEXT NOT NULL,
    repository TEXT NOT NULL,
    sync TEXT NOT NULL,
    destination TEXT NOT NULL,
    state TEXT NOT NULL,
    since TEXT NOT NULL,
    PRIMARY KEY (instance, repository, sync, destination)
);
CREATE TABLE cursors (
    instance TEXT NOT NULL,
    scope TEXT NOT NULL,
    kind TEXT NOT NULL,
    blob BLOB NOT NULL,
    PRIMARY KEY (instance, scope, kind)
);
CREATE TABLE source_repositories (
    instance TEXT NOT NULL,
    repository TEXT NOT NULL,
    checked_at TEXT NOT NULL,
    PRIMARY KEY (instance, repository)
);
CREATE TABLE source_refs (
    instance TEXT NOT NULL,
    repository TEXT NOT NULL,
    name TEXT NOT NULL,
    tip TEXT NOT NULL,
    PRIMARY KEY (instance, repository, name)
);
CREATE TABLE pushed_refs (
    instance TEXT NOT NULL,
    repository TEXT NOT NULL,
    sync TEXT NOT NULL,
    destination TEXT NOT NULL,
    name TEXT NOT NULL,
    value TEXT NOT NULL,
    PRIMARY KEY (instance, repository, sync, destination, name)
);
CREATE TABLE unreadable_responses (
    instance TEXT PRIMARY KEY,
    since TEXT NOT NULL,
    last_seen TEXT NOT NULL
);
";

/// Each namespace with its kind and configured login, and the numeric id and GitHub node id
/// its first probe read (ST-20, ADR 0017). A namespace of version 1 was an organization.
const V2: &str = "
ALTER TABLE config_syncs RENAME COLUMN source_org TO source_login;
ALTER TABLE config_syncs ADD COLUMN source_kind TEXT NOT NULL DEFAULT 'organization';
ALTER TABLE config_syncs ADD COLUMN source_id INTEGER;
ALTER TABLE config_syncs ADD COLUMN source_node_id TEXT;
ALTER TABLE config_destinations RENAME COLUMN org TO login;
ALTER TABLE config_destinations ADD COLUMN kind TEXT NOT NULL DEFAULT 'organization';
ALTER TABLE config_destinations ADD COLUMN namespace_id INTEGER;
ALTER TABLE config_destinations ADD COLUMN node_id TEXT;
";

/// Per Git ref Strait pushes, the intended value beside the value it last pushed, and when
/// each source tip was first seen (ST-15). A pushed value is null when Strait last deleted
/// the ref or never pushed it; an intended value is null for a deletion, read only while
/// `intending` is set.
const V3: &str = "
CREATE TABLE ref_pushes (
    instance TEXT NOT NULL,
    repository TEXT NOT NULL,
    sync TEXT NOT NULL,
    destination TEXT NOT NULL,
    name TEXT NOT NULL,
    pushed TEXT,
    intending INTEGER NOT NULL DEFAULT 0,
    intended TEXT,
    PRIMARY KEY (instance, repository, sync, destination, name)
);
INSERT INTO ref_pushes (instance, repository, sync, destination, name, pushed)
    SELECT instance, repository, sync, destination, name, value FROM pushed_refs;
DROP TABLE pushed_refs;
ALTER TABLE source_refs ADD COLUMN seen_at TEXT;
UPDATE source_refs SET seen_at = (
    SELECT checked_at FROM source_repositories r
    WHERE r.instance = source_refs.instance AND r.repository = source_refs.repository
);
";

/// When each replica's kept tips were last listed for expiry, once a day (GIT-18).
const V4: &str = "
CREATE TABLE replica_tips (
    instance TEXT NOT NULL,
    repository TEXT NOT NULL,
    sync TEXT NOT NULL,
    destination TEXT NOT NULL,
    checked_at TEXT NOT NULL,
    PRIMARY KEY (instance, repository, sync, destination)
);
";

/// A repository's last-known source full name, which commands resolve a name against
/// (CLI-23).
const V5: &str = "
ALTER TABLE objects ADD COLUMN name TEXT;
CREATE INDEX objects_name ON objects (lower(name));
";

/// When each instance origin's current run of transient failures started, and what each
/// budget spent in its current windows with the account each credential was last probed
/// as, so that consecutive runs share them (ST-18, ENG-1, ENG-13). An account is
/// `user:<id>` or `installation:<id>`, a credential not yet probed `credential:<key>`.
const V6: &str = "
CREATE TABLE origin_failures (
    origin TEXT PRIMARY KEY,
    since TEXT NOT NULL
);
CREATE TABLE budgets (
    instance TEXT NOT NULL,
    holder TEXT NOT NULL,
    bucket TEXT NOT NULL,
    blocked_until TEXT,
    reported_limit INTEGER,
    reported_remaining INTEGER,
    reported_reset TEXT,
    PRIMARY KEY (instance, holder, bucket)
);
CREATE TABLE budget_spends (
    instance TEXT NOT NULL,
    holder TEXT NOT NULL,
    bucket TEXT NOT NULL,
    at TEXT NOT NULL,
    cost INTEGER NOT NULL
);
CREATE TABLE budget_accounts (
    instance TEXT NOT NULL,
    credential TEXT NOT NULL,
    account TEXT NOT NULL,
    PRIMARY KEY (instance, credential)
);
";

pub(crate) struct Sqlite {
    connection: Connection,
}

impl Sqlite {
    pub(crate) fn open(path: &Path) -> Result<Sqlite> {
        let connection = Connection::open(path)?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        let mut store = Sqlite { connection };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&mut self) -> Result<()> {
        let version: i64 = self
            .connection
            .pragma_query_value(None, "user_version", |row| row.get(0))?;
        let done = usize::try_from(version).unwrap_or(0);
        if done >= MIGRATIONS.len() {
            return Ok(());
        }
        let transaction = self.connection.transaction()?;
        for step in &MIGRATIONS[done..] {
            transaction.execute_batch(step)?;
        }
        transaction.pragma_update(None, "user_version", MIGRATIONS.len() as i64)?;
        transaction.commit()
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

impl ConfigStore for Sqlite {
    fn record_config_keys(&mut self, keys: &ConfigKeys) -> Result<()> {
        let transaction = self.connection.transaction()?;
        for (id, kind) in &keys.instances {
            transaction.execute(
                "INSERT INTO config_instances (id, kind) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
                params![id, kind],
            )?;
        }
        for (key, instance, namespace) in &keys.syncs {
            transaction.execute(
                "INSERT INTO config_syncs (key, source_instance, source_kind, source_login)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT DO NOTHING",
                params![key, instance, namespace.kind.as_str(), namespace.login],
            )?;
        }
        for (destination, instance, namespace) in &keys.destinations {
            transaction.execute(
                "INSERT INTO config_destinations (sync, key, instance, kind, login)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT DO NOTHING",
                params![
                    destination.sync,
                    destination.destination,
                    instance,
                    namespace.kind.as_str(),
                    namespace.login
                ],
            )?;
        }
        transaction.commit()
    }

    fn record_namespace(
        &mut self,
        of: &NamespaceOf,
        configured: &Namespace,
        probed: &ProbedNamespace,
    ) -> Result<()> {
        let id = i64::try_from(probed.id)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        // The keys were recorded at load, before any probe: a kind or login the probe
        // refused may stand there, and the first accepted probe replaces it.
        let (kind, login) = (configured.kind.as_str(), &configured.login);
        match of {
            NamespaceOf::Source(sync) => self.connection.execute(
                "UPDATE config_syncs
                 SET source_kind = ?2, source_login = ?3, source_id = ?4, source_node_id = ?5
                 WHERE key = ?1 AND source_id IS NULL",
                params![sync, kind, login, id, probed.node_id],
            )?,
            NamespaceOf::Destination(destination) => self.connection.execute(
                "UPDATE config_destinations
                 SET kind = ?3, login = ?4, namespace_id = ?5, node_id = ?6
                 WHERE sync = ?1 AND key = ?2 AND namespace_id IS NULL",
                params![
                    destination.sync,
                    destination.destination,
                    kind,
                    login,
                    id,
                    probed.node_id
                ],
            )?,
        };
        Ok(())
    }
}

impl RepositoryStore for Sqlite {
    fn record_repository(
        &mut self,
        origin: &Origin,
        name: &str,
        detected_at: Timestamp,
    ) -> Result<()> {
        self.connection.execute(
            "INSERT INTO objects (instance, kind, key, detected_at, name)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (instance, kind, key) DO UPDATE SET name = excluded.name",
            params![
                origin.instance,
                origin.kind.as_str(),
                origin.key,
                time(detected_at),
                name
            ],
        )?;
        Ok(())
    }

    fn repositories(&self, lookup: Lookup<'_>) -> Result<Vec<Repository>> {
        let (name, key) = match lookup {
            Lookup::Name(name) => (Some(name), None),
            Lookup::Id(key) => (None, Some(key)),
        };
        let mut statement = self.connection.prepare(
            "SELECT instance, key, name FROM objects
             WHERE kind = ?1 AND name IS NOT NULL
               AND (?2 IS NULL OR lower(name) = lower(?2))
               AND (?3 IS NULL OR key = ?3)
             ORDER BY instance, key",
        )?;
        statement
            .query_map(params![ObjectKind::Repository.as_str(), name, key], |row| {
                Ok(Repository {
                    origin: Origin {
                        instance: row.get(0)?,
                        kind: ObjectKind::Repository,
                        key: row.get(1)?,
                    },
                    name: row.get(2)?,
                })
            })?
            .collect()
    }

    fn source_refs(&self, repository: &Origin) -> Result<Option<SourceRefs>> {
        let checked_at = self
            .connection
            .query_row(
                "SELECT checked_at FROM source_repositories WHERE instance = ?1 AND repository = ?2",
                params![repository.instance, repository.key],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        let Some(checked_at) = checked_at else {
            return Ok(None);
        };
        let checked_at = parse_time(checked_at)?;
        let mut statement = self.connection.prepare(
            "SELECT name, tip, seen_at FROM source_refs WHERE instance = ?1 AND repository = ?2",
        )?;
        let rows = statement
            .query_map(params![repository.instance, repository.key], |row| {
                let seen_at: Option<String> = row.get(2)?;
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    seen_at.map(parse_time).transpose()?,
                ))
            })?
            .collect::<Result<Vec<_>>>()?;
        let mut refs = Refs::new();
        let mut seen = BTreeMap::new();
        for (name, tip, seen_at) in rows {
            seen.insert(name.clone(), seen_at.unwrap_or(checked_at));
            refs.insert(name, tip);
        }
        Ok(Some(SourceRefs {
            refs,
            seen,
            checked_at,
        }))
    }

    /// A tip keeps the time it was first seen while it stays the same (ST-15).
    fn set_source_refs(
        &mut self,
        repository: &Origin,
        refs: &Refs,
        checked_at: Timestamp,
    ) -> Result<()> {
        let transaction = self.connection.transaction()?;
        let recorded: Vec<String> = transaction
            .prepare("SELECT name FROM source_refs WHERE instance = ?1 AND repository = ?2")?
            .query_map(params![repository.instance, repository.key], |row| {
                row.get(0)
            })?
            .collect::<Result<_>>()?;
        for name in recorded.iter().filter(|name| !refs.contains_key(*name)) {
            transaction.execute(
                "DELETE FROM source_refs WHERE instance = ?1 AND repository = ?2 AND name = ?3",
                params![repository.instance, repository.key, name],
            )?;
        }
        for (name, tip) in refs {
            transaction.execute(
                "INSERT INTO source_refs (instance, repository, name, tip, seen_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (instance, repository, name) DO UPDATE
                 SET seen_at = CASE WHEN tip = excluded.tip THEN seen_at ELSE excluded.seen_at END,
                     tip = excluded.tip",
                params![
                    repository.instance,
                    repository.key,
                    name,
                    tip,
                    time(checked_at)
                ],
            )?;
        }
        transaction.execute(
            "INSERT INTO source_repositories (instance, repository, checked_at) VALUES (?1, ?2, ?3)
             ON CONFLICT (instance, repository) DO UPDATE SET checked_at = excluded.checked_at",
            params![repository.instance, repository.key, time(checked_at)],
        )?;
        transaction.commit()
    }

    fn mark_source_checked(&mut self, repository: &Origin, checked_at: Timestamp) -> Result<()> {
        self.connection.execute(
            "UPDATE source_repositories SET checked_at = ?3 WHERE instance = ?1 AND repository = ?2",
            params![repository.instance, repository.key, time(checked_at)],
        )?;
        Ok(())
    }

    fn replica(&self, repository: &Origin, destination: &DestinationId) -> Result<Option<Replica>> {
        self.connection
            .query_row(
                "SELECT c.copy_key, c.copy_owner, c.copy_name, a.state
                 FROM copies c JOIN authority a
                   ON a.instance = c.instance AND a.repository = c.key
                  AND a.sync = c.sync AND a.destination = c.destination
                 WHERE c.instance = ?1 AND c.kind = ?2 AND c.key = ?3
                   AND c.sync = ?4 AND c.destination = ?5",
                params![
                    repository.instance,
                    repository.kind.as_str(),
                    repository.key,
                    destination.sync,
                    destination.destination
                ],
                |row| {
                    let state: String = row.get(3)?;
                    Ok(Replica {
                        key: ReplicaKey {
                            key: row.get(0)?,
                            path: RepositoryPath {
                                owner: row.get(1)?,
                                name: row.get(2)?,
                            },
                        },
                        authority: Authority::parse(&state).ok_or_else(|| {
                            rusqlite::Error::InvalidColumnType(
                                3,
                                "state".into(),
                                rusqlite::types::Type::Text,
                            )
                        })?,
                    })
                },
            )
            .optional()
    }

    fn record_replica(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        instance: &str,
        key: &ReplicaKey,
        since: Timestamp,
    ) -> Result<()> {
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO copies (instance, kind, key, sync, destination,
                                 copy_instance, copy_key, copy_owner, copy_name, status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'written')",
            params![
                repository.instance,
                repository.kind.as_str(),
                repository.key,
                destination.sync,
                destination.destination,
                instance,
                key.key,
                key.path.owner,
                key.path.name
            ],
        )?;
        transaction.execute(
            "INSERT INTO authority (instance, repository, sync, destination, state, since)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                Authority::Provisioning.as_str(),
                time(since)
            ],
        )?;
        transaction.commit()
    }

    fn set_authority(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        authority: Authority,
        since: Timestamp,
    ) -> Result<()> {
        self.connection.execute(
            "UPDATE authority SET state = ?5, since = ?6
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4
               AND state <> ?5",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                authority.as_str(),
                time(since)
            ],
        )?;
        Ok(())
    }

    fn pushed_refs(&self, repository: &Origin, destination: &DestinationId) -> Result<Refs> {
        let mut statement = self.connection.prepare(
            "SELECT name, pushed FROM ref_pushes
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4
               AND pushed IS NOT NULL",
        )?;
        statement
            .query_map(
                params![
                    repository.instance,
                    repository.key,
                    destination.sync,
                    destination.destination
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?
            .collect()
    }

    fn intents(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<BTreeMap<String, Intent>> {
        let mut statement = self.connection.prepare(
            "SELECT name, pushed, intended FROM ref_pushes
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4
               AND intending",
        )?;
        statement
            .query_map(
                params![
                    repository.instance,
                    repository.key,
                    destination.sync,
                    destination.destination
                ],
                |row| {
                    Ok((
                        row.get(0)?,
                        Intent {
                            pushed: row.get(1)?,
                            intended: row.get(2)?,
                        },
                    ))
                },
            )?
            .collect()
    }

    fn record_intents(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        intents: &[(&str, Option<&str>)],
    ) -> Result<()> {
        let transaction = self.connection.transaction()?;
        for (name, intended) in intents {
            transaction.execute(
                "INSERT INTO ref_pushes
                     (instance, repository, sync, destination, name, intending, intended)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6)
                 ON CONFLICT (instance, repository, sync, destination, name)
                 DO UPDATE SET intending = 1, intended = excluded.intended",
                params![
                    repository.instance,
                    repository.key,
                    destination.sync,
                    destination.destination,
                    name,
                    intended
                ],
            )?;
        }
        transaction.commit()
    }

    fn record_push(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        name: &str,
        value: Option<&str>,
    ) -> Result<()> {
        let keys = params![
            repository.instance,
            repository.key,
            destination.sync,
            destination.destination,
            name
        ];
        match value {
            None => self.connection.execute(
                "DELETE FROM ref_pushes WHERE instance = ?1 AND repository = ?2
                   AND sync = ?3 AND destination = ?4 AND name = ?5",
                keys,
            )?,
            Some(value) => self.connection.execute(
                "INSERT INTO ref_pushes (instance, repository, sync, destination, name, pushed)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (instance, repository, sync, destination, name)
                 DO UPDATE SET pushed = excluded.pushed, intending = 0, intended = NULL",
                params![
                    repository.instance,
                    repository.key,
                    destination.sync,
                    destination.destination,
                    name,
                    value
                ],
            )?,
        };
        Ok(())
    }

    fn clear_intent(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        name: &str,
    ) -> Result<()> {
        let keys = params![
            repository.instance,
            repository.key,
            destination.sync,
            destination.destination,
            name
        ];
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "UPDATE ref_pushes SET intending = 0, intended = NULL
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4
               AND name = ?5",
            keys,
        )?;
        transaction.execute(
            "DELETE FROM ref_pushes
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4
               AND name = ?5 AND pushed IS NULL",
            keys,
        )?;
        transaction.commit()
    }

    fn tips_checked(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<Option<Timestamp>> {
        self.connection
            .query_row(
                "SELECT checked_at FROM replica_tips
                 WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4",
                params![
                    repository.instance,
                    repository.key,
                    destination.sync,
                    destination.destination
                ],
                |row| parse_time(row.get(0)?),
            )
            .optional()
    }

    fn mark_tips_checked(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        at: Timestamp,
    ) -> Result<()> {
        self.connection.execute(
            "INSERT INTO replica_tips (instance, repository, sync, destination, checked_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (instance, repository, sync, destination)
             DO UPDATE SET checked_at = excluded.checked_at",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                time(at)
            ],
        )?;
        Ok(())
    }
}

impl ObjectStore for Sqlite {
    fn cursor(&self, instance: &str, scope: &str, kind: ObjectKind) -> Result<Option<Cursor>> {
        self.connection
            .query_row(
                "SELECT blob FROM cursors WHERE instance = ?1 AND scope = ?2 AND kind = ?3",
                params![instance, scope, kind.as_str()],
                |row| {
                    // Kept as a blob of the cursor's UTF-8 bytes.
                    let blob = row.get::<_, Vec<u8>>(0)?;
                    String::from_utf8(blob).map(Cursor).map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(
                            0,
                            rusqlite::types::Type::Blob,
                            Box::new(error),
                        )
                    })
                },
            )
            .optional()
    }

    fn set_cursor(
        &mut self,
        instance: &str,
        scope: &str,
        kind: ObjectKind,
        cursor: &Cursor,
    ) -> Result<()> {
        self.connection.execute(
            "INSERT INTO cursors (instance, scope, kind, blob) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (instance, scope, kind) DO UPDATE SET blob = excluded.blob",
            params![instance, scope, kind.as_str(), cursor.0.as_bytes()],
        )?;
        Ok(())
    }

    fn known(&self, instance: &str) -> Result<Vec<KnownCount>> {
        let mut statement = self.connection.prepare(
            "SELECT repository, kind, count(*) FROM objects
             WHERE instance = ?1 AND repository IS NOT NULL
             GROUP BY repository, kind ORDER BY repository, kind",
        )?;
        let rows = statement.query_map(params![instance], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
        let mut known = Vec::new();
        for row in rows {
            let (repository, kind, objects) = row?;
            if let Some(kind) = ObjectKind::parse(&kind) {
                known.push(KnownCount {
                    repository,
                    kind,
                    count: count(objects),
                });
            }
        }
        Ok(known)
    }

    fn fingerprint(&self, origin: &Origin) -> Result<Option<String>> {
        Ok(self
            .connection
            .query_row(
                "SELECT fingerprint FROM objects WHERE instance = ?1 AND kind = ?2 AND key = ?3",
                params![origin.instance, origin.kind.as_str(), origin.key],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    fn record_object(&mut self, record: &ObjectRecord<'_>, at: Timestamp) -> Result<()> {
        let origin = record.origin;
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO objects (instance, kind, key, detected_at, repository, number,
                                  fingerprint, fingerprint_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?4)
             ON CONFLICT (instance, kind, key) DO UPDATE SET
                 repository = excluded.repository, number = excluded.number,
                 fingerprint = excluded.fingerprint, fingerprint_at = excluded.fingerprint_at",
            params![
                origin.instance,
                origin.kind.as_str(),
                origin.key,
                time(at),
                record.repository.key,
                stored(record.number),
                record.fingerprint
            ],
        )?;
        transaction.execute(
            "DELETE FROM object_actors WHERE instance = ?1 AND kind = ?2 AND key = ?3",
            params![origin.instance, origin.kind.as_str(), origin.key],
        )?;
        for (actor, role) in &record.actors {
            transaction.execute(
                "INSERT INTO actors (instance, id, login, kind) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (instance, id) DO UPDATE SET
                     login = excluded.login, kind = excluded.kind",
                params![
                    actor.instance,
                    stored(actor.id),
                    actor.login,
                    actor.kind.to_string()
                ],
            )?;
            transaction.execute(
                "INSERT INTO object_actors (instance, kind, key, actor, role)
                 VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT DO NOTHING",
                params![
                    origin.instance,
                    origin.kind.as_str(),
                    origin.key,
                    stored(actor.id),
                    role
                ],
            )?;
        }
        transaction.execute(
            "DELETE FROM actors WHERE instance = ?1 AND NOT EXISTS (
                 SELECT 1 FROM object_actors credit
                 WHERE credit.instance = actors.instance AND credit.actor = actors.id)",
            params![origin.instance],
        )?;
        transaction.commit()
    }

    fn queue(
        &self,
        repository: &Origin,
        kind: ObjectKind,
        destination: &DestinationId,
        rendering_version: u64,
    ) -> Result<Vec<Queued>> {
        let mut statement = self.connection.prepare(
            "SELECT o.key, o.number, o.fingerprint, c.copy_key, c.copy_number,
                    c.written_fingerprint
             FROM objects o LEFT JOIN copies c
               ON c.instance = o.instance AND c.kind = o.kind AND c.key = o.key
              AND c.sync = ?4 AND c.destination = ?5
             WHERE o.instance = ?1 AND o.repository = ?2 AND o.kind = ?3
               AND o.fingerprint IS NOT NULL AND o.number IS NOT NULL
               AND (c.key IS NULL OR c.source_fingerprint IS NOT o.fingerprint
                    OR c.rendering_version IS NOT ?6)
             ORDER BY o.number",
        )?;
        statement
            .query_map(
                params![
                    repository.instance,
                    repository.key,
                    kind.as_str(),
                    destination.sync,
                    destination.destination,
                    stored(rendering_version)
                ],
                |row| {
                    let copy_key: Option<String> = row.get(3)?;
                    Ok(Queued {
                        origin: Origin {
                            instance: repository.instance.clone(),
                            kind,
                            key: row.get(0)?,
                        },
                        number: count(row.get(1)?),
                        fingerprint: row.get(2)?,
                        copy: match copy_key {
                            Some(key) => Some(RecordedCopy {
                                key: CopyKey {
                                    key,
                                    number: row.get::<_, Option<i64>>(4)?.map(count),
                                },
                                written_fingerprint: row.get(5)?,
                            }),
                            None => None,
                        },
                    })
                },
            )?
            .collect()
    }

    fn record_copy(
        &mut self,
        origin: &Origin,
        destination: &DestinationId,
        record: &CopyRecord<'_>,
    ) -> Result<()> {
        self.connection.execute(
            "INSERT INTO copies (instance, kind, key, sync, destination, copy_instance, copy_key,
                                 copy_owner, copy_name, status, copy_number,
                                 written_fingerprint, field_mask, source_fingerprint,
                                 rendering_version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'written', ?10, ?11, ?12, ?13, ?14)
             ON CONFLICT (instance, kind, key, sync, destination) DO UPDATE SET
                 copy_instance = excluded.copy_instance, copy_key = excluded.copy_key,
                 copy_owner = excluded.copy_owner, copy_name = excluded.copy_name,
                 status = excluded.status, copy_number = excluded.copy_number,
                 written_fingerprint = excluded.written_fingerprint,
                 field_mask = excluded.field_mask,
                 source_fingerprint = excluded.source_fingerprint,
                 rendering_version = excluded.rendering_version",
            params![
                origin.instance,
                origin.kind.as_str(),
                origin.key,
                destination.sync,
                destination.destination,
                record.instance,
                record.copy.key,
                record.replica.path.owner,
                record.replica.path.name,
                record.copy.number.map(stored),
                record.written_fingerprint,
                record.field_mask,
                record.source_fingerprint,
                stored(record.rendering_version)
            ],
        )?;
        Ok(())
    }

    fn credited(&self, instance: &str, actor: u64) -> Result<Vec<Origin>> {
        let mut statement = self.connection.prepare(CREDITED)?;
        statement
            .query_map(params![instance, stored(actor)], |row| {
                let kind: String = row.get(0)?;
                Ok((kind, row.get::<_, String>(1)?))
            })?
            .filter_map(|row| match row {
                Ok((kind, key)) => ObjectKind::parse(&kind).map(|kind| {
                    Ok(Origin {
                        instance: instance.to_string(),
                        kind,
                        key,
                    })
                }),
                Err(error) => Some(Err(error)),
            })
            .collect()
    }
}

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

/// The objects crediting an Actor, through the Actor-id index (ST-A2).
#[cfg_attr(not(test), allow(dead_code))]
const CREDITED: &str = "SELECT DISTINCT kind, key FROM object_actors
                        WHERE instance = ?1 AND actor = ?2 ORDER BY kind, key";

/// Issues: each object's repository, number and source fingerprint with its detection time;
/// the Actors objects credit, by id with their login and kind, and an index from each Actor
/// to the objects crediting it; and each copy's number, written fingerprint with its field
/// mask, the source fingerprint it was written from and its rendering version. Ids,
/// numbers, fingerprints and logins only, never a title or a body (ST-5 to ST-7, ST-11).
/// An issue copy's `copy_owner` and `copy_name` are its repository replica's path.
const V7: &str = "
ALTER TABLE objects ADD COLUMN repository TEXT;
ALTER TABLE objects ADD COLUMN number INTEGER;
ALTER TABLE objects ADD COLUMN fingerprint TEXT;
ALTER TABLE objects ADD COLUMN fingerprint_at TEXT;
CREATE INDEX objects_number ON objects (instance, repository, kind, number);
CREATE TABLE actors (
    instance TEXT NOT NULL,
    id INTEGER NOT NULL,
    login TEXT NOT NULL,
    kind TEXT NOT NULL,
    PRIMARY KEY (instance, id)
);
CREATE TABLE object_actors (
    instance TEXT NOT NULL,
    kind TEXT NOT NULL,
    key TEXT NOT NULL,
    actor INTEGER NOT NULL,
    role TEXT NOT NULL,
    PRIMARY KEY (instance, kind, key, actor, role)
);
CREATE INDEX object_actors_actor ON object_actors (instance, actor, kind, key);
ALTER TABLE copies ADD COLUMN copy_number INTEGER;
ALTER TABLE copies ADD COLUMN written_fingerprint TEXT;
ALTER TABLE copies ADD COLUMN field_mask TEXT;
ALTER TABLE copies ADD COLUMN source_fingerprint TEXT;
ALTER TABLE copies ADD COLUMN rendering_version INTEGER;
";

#[cfg(test)]
mod tests {
    use super::*;

    fn repository() -> Origin {
        Origin {
            instance: "github".into(),
            kind: ObjectKind::Repository,
            key: "4242".into(),
        }
    }

    fn destination() -> DestinationId {
        DestinationId {
            sync: "main".into(),
            destination: "home".into(),
        }
    }

    fn open(dir: &tempfile::TempDir) -> Sqlite {
        Sqlite::open(&dir.path().join("state.sqlite")).unwrap()
    }

    fn issue(key: &str) -> Origin {
        Origin {
            instance: "github".into(),
            kind: ObjectKind::Issue,
            key: key.into(),
        }
    }

    fn actor(id: u64, login: &str) -> strait_sdk::model::Actor {
        strait_sdk::model::Actor {
            instance: "github".into(),
            id,
            login: login.into(),
            url: format!("https://github.com/{login}"),
            kind: strait_sdk::model::ActorKind::User,
        }
    }

    fn record(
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
                    number,
                    fingerprint,
                    actors: actors.to_vec(),
                },
                Timestamp::UNIX_EPOCH,
            )
            .unwrap();
    }

    #[test]
    fn an_issue_is_recorded_with_its_actors_and_counted_per_repository() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let (ada, bob) = (actor(1, "ada"), actor(2, "bob"));
        record(
            &mut store,
            "900003",
            3,
            "f3",
            &[(&ada, "author"), (&bob, "assignee")],
        );
        record(&mut store, "900004", 4, "f4", &[(&ada, "author")]);

        assert_eq!(
            store.fingerprint(&issue("900003")).unwrap().as_deref(),
            Some("f3")
        );
        assert_eq!(store.fingerprint(&issue("1")).unwrap(), None);
        assert_eq!(
            store.known("github").unwrap(),
            [KnownCount {
                repository: "4242".into(),
                kind: ObjectKind::Issue,
                count: 2,
            }]
        );
        assert_eq!(
            store.credited("github", 1).unwrap(),
            [issue("900003"), issue("900004")]
        );
        assert_eq!(store.credited("github", 2).unwrap(), [issue("900003")]);

        // bob is credited by nothing any more: his row goes.
        record(&mut store, "900003", 3, "f3b", &[(&ada, "author")]);
        assert_eq!(store.credited("github", 2).unwrap(), []);
        let actors: i64 = store
            .connection
            .query_row("SELECT count(*) FROM actors", [], |row| row.get(0))
            .unwrap();
        assert_eq!(actors, 1);
    }

    #[test]
    fn the_objects_crediting_an_actor_are_found_through_the_actor_index() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let plan: Vec<String> = store
            .connection
            .prepare(&format!("EXPLAIN QUERY PLAN {CREDITED}"))
            .unwrap()
            .query_map(params!["github", 1], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(
            plan.iter().any(|step| step.contains("object_actors_actor")),
            "{plan:?}"
        );
        assert!(
            !plan.iter().any(|step| step.contains("objects ")),
            "{plan:?}"
        );
    }

    #[test]
    fn the_queue_holds_issues_with_no_copy_or_a_copy_behind_by_number() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let ada = actor(1, "ada");
        record(&mut store, "900004", 4, "f4", &[(&ada, "author")]);
        record(&mut store, "900003", 3, "f3", &[(&ada, "author")]);
        let queue = |store: &Sqlite, version| {
            store
                .queue(&repository(), ObjectKind::Issue, &destination(), version)
                .unwrap()
        };
        let numbers = |queued: Vec<Queued>| queued.iter().map(|q| q.number).collect::<Vec<_>>();
        assert_eq!(numbers(queue(&store, 1)), [3, 4]);
        assert!(queue(&store, 1).iter().all(|queued| queued.copy.is_none()));

        let replica = ReplicaKey {
            key: "17".into(),
            path: RepositoryPath {
                owner: "replicas".into(),
                name: "widgets".into(),
            },
        };
        let copy = CopyKey {
            key: "301".into(),
            number: Some(1),
        };
        store
            .record_copy(
                &issue("900003"),
                &destination(),
                &CopyRecord {
                    instance: "home",
                    replica: &replica,
                    copy: &copy,
                    written_fingerprint: "w3",
                    field_mask: "title,body,state",
                    source_fingerprint: "f3",
                    rendering_version: 1,
                },
            )
            .unwrap();
        assert_eq!(numbers(queue(&store, 1)), [4]);

        // Behind: the source fingerprint moved, or the rendering did.
        record(&mut store, "900003", 3, "f3b", &[(&ada, "author")]);
        let queued = queue(&store, 1);
        assert_eq!(numbers(queued.clone()), [3, 4]);
        assert_eq!(
            queued[0].copy,
            Some(RecordedCopy {
                key: copy.clone(),
                written_fingerprint: Some("w3".into()),
            })
        );
        record(&mut store, "900003", 3, "f3", &[(&ada, "author")]);
        assert_eq!(numbers(queue(&store, 2)), [3, 4]);
    }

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

    #[test]
    fn a_cursor_round_trips_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        assert_eq!(
            store
                .cursor("github", "acme", ObjectKind::Repository)
                .unwrap(),
            None
        );
        let blob = Cursor("{\"version\":1}\n\u{0}é\u{10FFFF}".to_string());
        store
            .set_cursor("github", "acme", ObjectKind::Repository, &blob)
            .unwrap();
        drop(store);
        let store = open(&dir);
        assert_eq!(
            store
                .cursor("github", "acme", ObjectKind::Repository)
                .unwrap(),
            Some(blob)
        );
    }

    #[test]
    fn source_refs_replace_the_previous_ones() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        assert_eq!(store.source_refs(&repository()).unwrap(), None);
        let now = Timestamp::from_second(1_000).unwrap();
        let first = Refs::from([
            ("refs/heads/main".into(), "a".repeat(40)),
            ("refs/heads/gone".into(), "b".repeat(40)),
        ]);
        store.set_source_refs(&repository(), &first, now).unwrap();
        let second = Refs::from([("refs/heads/main".into(), "c".repeat(40))]);
        let later = Timestamp::from_second(2_000).unwrap();
        store
            .set_source_refs(&repository(), &second, later)
            .unwrap();
        let recorded = store.source_refs(&repository()).unwrap().unwrap();
        assert_eq!(recorded.refs, second);
        assert_eq!(recorded.checked_at, later);

        let checked = Timestamp::from_second(3_000).unwrap();
        store.mark_source_checked(&repository(), checked).unwrap();
        assert_eq!(
            store
                .source_refs(&repository())
                .unwrap()
                .unwrap()
                .checked_at,
            checked
        );
    }

    #[test]
    fn a_replica_starts_provisioning_and_moves_on() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        assert_eq!(store.replica(&repository(), &destination()).unwrap(), None);
        let key = ReplicaKey {
            key: "17".into(),
            path: RepositoryPath {
                owner: "replicas".into(),
                name: "widgets".into(),
            },
        };
        let now = Timestamp::from_second(1_000).unwrap();
        store
            .record_replica(&repository(), &destination(), "home", &key, now)
            .unwrap();
        let replica = store
            .replica(&repository(), &destination())
            .unwrap()
            .unwrap();
        assert_eq!(replica.key, key);
        assert_eq!(replica.authority, Authority::Provisioning);

        store
            .set_authority(&repository(), &destination(), Authority::Replicating, now)
            .unwrap();
        let replica = store
            .replica(&repository(), &destination())
            .unwrap()
            .unwrap();
        assert_eq!(replica.authority, Authority::Replicating);
    }

    #[test]
    fn pushed_refs_are_recorded_and_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let (repository, destination) = (repository(), destination());
        store
            .record_push(&repository, &destination, "refs/heads/main", Some("a"))
            .unwrap();
        store
            .record_push(&repository, &destination, "refs/heads/main", Some("b"))
            .unwrap();
        store
            .record_push(&repository, &destination, "refs/tags/v1", Some("c"))
            .unwrap();
        store
            .record_push(&repository, &destination, "refs/tags/v1", None)
            .unwrap();
        assert_eq!(
            store.pushed_refs(&repository, &destination).unwrap(),
            Refs::from([("refs/heads/main".into(), "b".into())])
        );
    }

    #[test]
    fn an_intent_stays_until_its_push_is_recorded_or_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let (repository, destination) = (repository(), destination());
        store
            .record_push(&repository, &destination, "refs/heads/main", Some("a"))
            .unwrap();
        store
            .record_intents(
                &repository,
                &destination,
                &[
                    ("refs/heads/main", Some("b")),
                    ("refs/heads/new", Some("n")),
                    ("refs/tags/gone", None),
                ],
            )
            .unwrap();
        // The leases still name what was last pushed.
        assert_eq!(
            store.pushed_refs(&repository, &destination).unwrap(),
            Refs::from([("refs/heads/main".into(), "a".into())])
        );
        let intent = |pushed: Option<&str>, intended: Option<&str>| Intent {
            pushed: pushed.map(str::to_string),
            intended: intended.map(str::to_string),
        };
        assert_eq!(
            store.intents(&repository, &destination).unwrap(),
            BTreeMap::from([
                ("refs/heads/main".into(), intent(Some("a"), Some("b"))),
                ("refs/heads/new".into(), intent(None, Some("n"))),
                ("refs/tags/gone".into(), intent(None, None)),
            ])
        );

        store
            .record_push(&repository, &destination, "refs/heads/main", Some("b"))
            .unwrap();
        store
            .clear_intent(&repository, &destination, "refs/heads/new")
            .unwrap();
        store
            .record_push(&repository, &destination, "refs/tags/gone", None)
            .unwrap();
        assert!(store.intents(&repository, &destination).unwrap().is_empty());
        assert_eq!(
            store.pushed_refs(&repository, &destination).unwrap(),
            Refs::from([("refs/heads/main".into(), "b".into())])
        );
    }

    #[test]
    fn a_source_tip_keeps_when_it_was_first_seen() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let (first, second) = (
            Timestamp::from_second(1_000).unwrap(),
            Timestamp::from_second(2_000).unwrap(),
        );
        let refs = Refs::from([
            ("refs/heads/main".into(), "a".into()),
            ("refs/heads/feature".into(), "f".into()),
        ]);
        store.set_source_refs(&repository(), &refs, first).unwrap();
        let moved = Refs::from([
            ("refs/heads/main".into(), "b".into()),
            ("refs/heads/feature".into(), "f".into()),
        ]);
        store
            .set_source_refs(&repository(), &moved, second)
            .unwrap();
        let recorded = store.source_refs(&repository()).unwrap().unwrap();
        assert_eq!(
            recorded.seen,
            BTreeMap::from([
                ("refs/heads/feature".into(), first),
                ("refs/heads/main".into(), second),
            ])
        );
    }

    #[test]
    fn a_version_2_state_keeps_its_pushed_refs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        {
            let connection = Connection::open(&path).unwrap();
            connection.execute_batch(V1).unwrap();
            connection.execute_batch(V2).unwrap();
            connection
                .execute_batch(
                    "INSERT INTO pushed_refs VALUES ('github', '4242', 'main', 'home',
                                                     'refs/heads/main', 'abc');
                     PRAGMA user_version = 2;",
                )
                .unwrap();
        }
        let store = Sqlite::open(&path).unwrap();
        assert_eq!(
            store.pushed_refs(&repository(), &destination()).unwrap(),
            Refs::from([("refs/heads/main".into(), "abc".into())])
        );
        assert!(
            store
                .intents(&repository(), &destination())
                .unwrap()
                .is_empty()
        );
    }

    fn organization(login: &str) -> Namespace {
        Namespace {
            kind: strait_sdk::protocol::NamespaceKind::Organization,
            login: login.into(),
        }
    }

    /// A sync's or a destination's recorded kind, login, id and node id.
    fn recorded(store: &Sqlite, of: &NamespaceOf) -> (String, String, Option<i64>, Option<String>) {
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

    #[test]
    fn each_namespace_keeps_the_id_its_first_probe_read() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let user = Namespace {
            kind: strait_sdk::protocol::NamespaceKind::User,
            login: "ada".into(),
        };
        store
            .record_config_keys(&ConfigKeys {
                instances: vec![],
                syncs: vec![("main".into(), "github".into(), user.clone())],
                destinations: vec![(destination(), "home".into(), organization("replicas"))],
            })
            .unwrap();
        let source = NamespaceOf::Source("main".into());
        let home = NamespaceOf::Destination(destination());
        assert_eq!(
            recorded(&store, &source),
            ("user".into(), "ada".into(), None, None)
        );

        let probed = |kind, login: &str, id, node_id: Option<&str>| ProbedNamespace {
            kind,
            login: login.into(),
            id,
            node_id: node_id.map(str::to_string),
        };
        use strait_sdk::protocol::NamespaceKind::{Organization, User};
        store
            .record_namespace(
                &source,
                &user,
                &probed(User, "ada", 583231, Some("U_kgDOAAjmPw")),
            )
            .unwrap();
        store
            .record_namespace(
                &home,
                &organization("replicas"),
                &probed(Organization, "replicas", 3, None),
            )
            .unwrap();
        // A later probe doesn't move what the first one recorded: telling a reused or
        // renamed login apart is namespace identity's (ENG-91).
        store
            .record_namespace(&source, &organization("ada"), &probed(User, "ada", 9, None))
            .unwrap();
        assert_eq!(
            recorded(&store, &source),
            (
                "user".into(),
                "ada".into(),
                Some(583231),
                Some("U_kgDOAAjmPw".into())
            )
        );
        assert_eq!(
            recorded(&store, &home),
            ("organization".into(), "replicas".into(), Some(3), None)
        );
    }

    #[test]
    fn a_kind_a_probe_refused_is_replaced_by_the_first_one_it_accepts() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        // `org = "ada"` was loaded, and its probe refused it: a user.
        store
            .record_config_keys(&ConfigKeys {
                instances: vec![],
                syncs: vec![("main".into(), "github".into(), organization("ada"))],
                destinations: vec![],
            })
            .unwrap();
        let user = Namespace {
            kind: strait_sdk::protocol::NamespaceKind::User,
            login: "ada".into(),
        };
        let probed = ProbedNamespace {
            kind: user.kind,
            login: "ada".into(),
            id: 583231,
            node_id: None,
        };
        store
            .record_namespace(&NamespaceOf::Source("main".into()), &user, &probed)
            .unwrap();
        assert_eq!(
            recorded(&store, &NamespaceOf::Source("main".into())),
            ("user".into(), "ada".into(), Some(583231), None)
        );
    }

    #[test]
    fn a_version_1_state_reads_its_namespaces_as_organizations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        {
            let connection = Connection::open(&path).unwrap();
            connection.execute_batch(V1).unwrap();
            connection
                .execute_batch(
                    "INSERT INTO config_syncs VALUES ('main', 'github', 'acme');
                     INSERT INTO config_destinations VALUES ('main', 'home', 'home', 'replicas');
                     PRAGMA user_version = 1;",
                )
                .unwrap();
        }
        let store = Sqlite::open(&path).unwrap();
        assert_eq!(
            recorded(&store, &NamespaceOf::Source("main".into())),
            ("organization".into(), "acme".into(), None, None)
        );
        assert_eq!(
            recorded(&store, &NamespaceOf::Destination(destination())),
            ("organization".into(), "replicas".into(), None, None)
        );
    }

    #[test]
    fn config_keys_are_recorded_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let keys = ConfigKeys {
            instances: vec![("github".into(), "github".into())],
            syncs: vec![("main".into(), "github".into(), organization("acme"))],
            destinations: vec![(destination(), "home".into(), organization("replicas"))],
        };
        store.record_config_keys(&keys).unwrap();
        store.record_config_keys(&keys).unwrap();
        let count: i64 = store
            .connection
            .query_row("SELECT count(*) FROM config_destinations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 1);
    }
}
