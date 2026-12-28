// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The configuration keys the state knows: `config_instances`, `config_syncs` and
//! `config_destinations`, with each namespace's probed id (ST-20).

use rusqlite::{OptionalExtension, params};
use strait_sdk::protocol::{Namespace, NamespaceKind, ProbedNamespace};

use super::Sqlite;
use crate::store::{ConfigKeys, ConfigStore, DestinationId, KnownNamespace, NamespaceOf, Result};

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
                 ON CONFLICT DO UPDATE SET source_instance = excluded.source_instance,
                     source_kind = excluded.source_kind, source_login = excluded.source_login
                  WHERE source_id IS NULL",
                params![key, instance, namespace.kind.as_str(), namespace.login],
            )?;
        }
        for (destination, instance, namespace) in &keys.destinations {
            transaction.execute(
                "INSERT INTO config_destinations (sync, key, instance, kind, login)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT DO UPDATE SET instance = excluded.instance, kind = excluded.kind,
                     login = excluded.login
                  WHERE namespace_id IS NULL",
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

    fn known_config_keys(&self) -> Result<ConfigKeys> {
        let mut instances = self.connection.prepare(
            "SELECT id, kind FROM config_instances
              WHERE id IN (SELECT source_instance FROM config_syncs
                            WHERE source_id IS NOT NULL
                           UNION
                           SELECT instance FROM config_destinations
                            WHERE namespace_id IS NOT NULL)
              ORDER BY id",
        )?;
        let instances = instances.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let mut syncs = self.connection.prepare(
            "SELECT key, source_instance, source_kind, source_login FROM config_syncs
              WHERE source_id IS NOT NULL ORDER BY key",
        )?;
        let syncs =
            syncs.query_map([], |row| Ok((row.get(0)?, row.get(1)?, namespace(row, 2)?)))?;
        let mut destinations = self.connection.prepare(
            "SELECT sync, key, instance, kind, login FROM config_destinations
              WHERE namespace_id IS NOT NULL ORDER BY sync, key",
        )?;
        let destinations = destinations.query_map([], |row| {
            let id = DestinationId {
                sync: row.get(0)?,
                destination: row.get(1)?,
            };
            Ok((id, row.get(2)?, namespace(row, 3)?))
        })?;
        Ok(ConfigKeys {
            instances: instances.collect::<Result<_>>()?,
            syncs: syncs.collect::<Result<_>>()?,
            destinations: destinations.collect::<Result<_>>()?,
        })
    }

    fn known_namespace(&self, of: &NamespaceOf) -> Result<Option<KnownNamespace>> {
        let known = |row: &rusqlite::Row<'_>| {
            Ok(KnownNamespace {
                instance: row.get(0)?,
                namespace: namespace(row, 1)?,
                id: row.get::<_, i64>(3)?.cast_unsigned(),
            })
        };
        match of {
            NamespaceOf::Source(sync) => self.connection.query_row(
                "SELECT source_instance, source_kind, source_login, source_id FROM config_syncs
                  WHERE key = ?1 AND source_id IS NOT NULL",
                [sync],
                known,
            ),
            NamespaceOf::Destination(destination) => self.connection.query_row(
                "SELECT instance, kind, login, namespace_id FROM config_destinations
                  WHERE sync = ?1 AND key = ?2 AND namespace_id IS NOT NULL",
                [&destination.sync, &destination.destination],
                known,
            ),
        }
        .optional()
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
                 WHERE key = ?1 AND (source_id IS NULL OR source_id = ?4)",
                params![sync, kind, login, id, probed.node_id],
            )?,
            NamespaceOf::Destination(destination) => self.connection.execute(
                "UPDATE config_destinations
                 SET kind = ?3, login = ?4, namespace_id = ?5, node_id = ?6
                 WHERE sync = ?1 AND key = ?2
                   AND (namespace_id IS NULL OR namespace_id = ?5)",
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

/// The namespace whose kind and login a row holds from the column `at` on.
fn namespace(row: &rusqlite::Row<'_>, at: usize) -> Result<Namespace> {
    let kind: String = row.get(at)?;
    let kind = NamespaceKind::try_from(kind.as_str()).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(at, rusqlite::types::Type::Text, error.into())
    })?;
    let login = row.get(at + 1)?;
    Ok(Namespace { kind, login })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::sqlite::fixtures::*;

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
        // A later probe of another namespace doesn't move what the first one recorded.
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
