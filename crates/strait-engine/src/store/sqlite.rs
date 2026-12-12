// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The sync state in SQLite: `state.sqlite`, in WAL mode so readers never block the writer
//! (ST-2).

use std::path::Path;

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{Cursor, Namespace, ProbedNamespace, ReplicaKey, RepositoryPath};

use super::{
    Authority, ConfigKeys, DestinationId, NamespaceOf, Refs, Replica, Result, SourceRefs, Store,
};

/// Each version's step, in order: a file at version `n` has run the first `n` (ST-1).
const MIGRATIONS: [&str; 2] = [V1, V2];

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

fn time(timestamp: Timestamp) -> String {
    timestamp.to_string()
}

fn parse_time(text: String) -> rusqlite::Result<Timestamp> {
    text.parse().map_err(|error: jiff::Error| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, error.into())
    })
}

impl Store for Sqlite {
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

    fn record_object(&mut self, origin: &Origin, detected_at: Timestamp) -> Result<()> {
        self.connection.execute(
            "INSERT INTO objects (instance, kind, key, detected_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT DO NOTHING",
            params![
                origin.instance,
                origin.kind.as_str(),
                origin.key,
                time(detected_at)
            ],
        )?;
        Ok(())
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
        let mut statement = self
            .connection
            .prepare("SELECT name, tip FROM source_refs WHERE instance = ?1 AND repository = ?2")?;
        let refs = statement
            .query_map(params![repository.instance, repository.key], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<Result<Refs>>()?;
        Ok(Some(SourceRefs {
            refs,
            checked_at: parse_time(checked_at)?,
        }))
    }

    fn set_source_refs(
        &mut self,
        repository: &Origin,
        refs: &Refs,
        checked_at: Timestamp,
    ) -> Result<()> {
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "DELETE FROM source_refs WHERE instance = ?1 AND repository = ?2",
            params![repository.instance, repository.key],
        )?;
        for (name, tip) in refs {
            transaction.execute(
                "INSERT INTO source_refs (instance, repository, name, tip) VALUES (?1, ?2, ?3, ?4)",
                params![repository.instance, repository.key, name, tip],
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
            "SELECT name, value FROM pushed_refs
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4",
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

    fn set_pushed_ref(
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
                "DELETE FROM pushed_refs WHERE instance = ?1 AND repository = ?2
                   AND sync = ?3 AND destination = ?4 AND name = ?5",
                keys,
            )?,
            Some(value) => self.connection.execute(
                "INSERT INTO pushed_refs (instance, repository, sync, destination, name, value)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (instance, repository, sync, destination, name)
                 DO UPDATE SET value = excluded.value",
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
}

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
    fn pushed_refs_are_set_and_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let (repository, destination) = (repository(), destination());
        store
            .set_pushed_ref(&repository, &destination, "refs/heads/main", Some("a"))
            .unwrap();
        store
            .set_pushed_ref(&repository, &destination, "refs/heads/main", Some("b"))
            .unwrap();
        store
            .set_pushed_ref(&repository, &destination, "refs/tags/v1", Some("c"))
            .unwrap();
        store
            .set_pushed_ref(&repository, &destination, "refs/tags/v1", None)
            .unwrap();
        assert_eq!(
            store.pushed_refs(&repository, &destination).unwrap(),
            Refs::from([("refs/heads/main".into(), "b".into())])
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
