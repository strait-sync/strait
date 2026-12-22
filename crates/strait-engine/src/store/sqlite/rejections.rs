// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `rejections` and `unavailable_attempts` (ST-8, ENG-14).

use std::collections::BTreeMap;

use rusqlite::{OptionalExtension, params};
use strait_sdk::model::{ObjectKind, Origin};

use super::{Sqlite, count, parse_time, stored, time};
use crate::store::rejections::{Keys, Rejection};
use crate::store::{DestinationId, RejectionStore, Result};

const ROW: &str = "SELECT instance, kind, key, outcome, field, source_fingerprint,
                          rendering_version, connector_version, probes, config, first, last,
                          stub_refused, repository
                   FROM rejections";

fn row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Rejection> {
    let unreadable = |column: usize| {
        rusqlite::Error::InvalidColumnType(
            column,
            "a rejection".into(),
            rusqlite::types::Type::Text,
        )
    };
    let probes: String = row.get(8)?;
    Ok(Rejection {
        origin: Origin {
            instance: row.get(0)?,
            kind: ObjectKind::parse(&row.get::<_, String>(1)?).ok_or_else(|| unreadable(1))?,
            key: row.get(2)?,
        },
        outcome: row.get(3)?,
        field: row.get(4)?,
        keys: Keys {
            source_fingerprint: row.get(5)?,
            rendering_version: count(row.get(6)?),
            connector_version: row.get(7)?,
            probes: serde_json::from_str(&probes).map_err(|_| unreadable(8))?,
            config: row.get(9)?,
        },
        first: parse_time(row.get(10)?)?,
        last: parse_time(row.get(11)?)?,
        stub_refused: row.get(12)?,
    })
}

impl RejectionStore for Sqlite {
    fn rejections(
        &self,
        repository: &Origin,
        kind: ObjectKind,
        destination: &DestinationId,
    ) -> Result<BTreeMap<String, Rejection>> {
        let mut statement = self.connection.prepare(&format!(
            "{ROW} WHERE instance = ?1 AND repository = ?2 AND kind = ?3 AND sync = ?4
                     AND destination = ?5"
        ))?;
        let rows = statement.query_map(
            params![
                repository.instance,
                repository.key,
                kind.as_str(),
                destination.sync,
                destination.destination
            ],
            row,
        )?;
        rows.map(|rejection| rejection.map(|found| (found.origin.key.clone(), found)))
            .collect()
    }

    fn rejected_on(&self, destination: &DestinationId) -> Result<Vec<(String, Rejection)>> {
        let mut statement = self.connection.prepare(&format!(
            "{ROW} WHERE sync = ?1 AND destination = ?2 ORDER BY instance, repository, kind, key"
        ))?;
        statement
            .query_map(
                params![destination.sync, destination.destination],
                |found| Ok((found.get("repository")?, row(found)?)),
            )?
            .collect()
    }

    fn rejection(&self, origin: &Origin, destination: &DestinationId) -> Result<Option<Rejection>> {
        self.connection
            .query_row(
                &format!(
                    "{ROW} WHERE instance = ?1 AND kind = ?2 AND key = ?3 AND sync = ?4
                             AND destination = ?5"
                ),
                params![
                    origin.instance,
                    origin.kind.as_str(),
                    origin.key,
                    destination.sync,
                    destination.destination
                ],
                row,
            )
            .optional()
    }

    fn reject(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        rejection: &Rejection,
    ) -> Result<()> {
        let origin = &rejection.origin;
        let keys = &rejection.keys;
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO rejections
                 (instance, kind, key, sync, destination, repository, outcome, field,
                  source_fingerprint, rendering_version, connector_version, probes, config,
                  first, last, stub_refused)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
             ON CONFLICT (instance, kind, key, sync, destination) DO UPDATE SET
                 repository = excluded.repository, outcome = excluded.outcome,
                 field = excluded.field, source_fingerprint = excluded.source_fingerprint,
                 rendering_version = excluded.rendering_version,
                 connector_version = excluded.connector_version, probes = excluded.probes,
                 config = excluded.config, first = excluded.first, last = excluded.last,
                 stub_refused = excluded.stub_refused",
            params![
                origin.instance,
                origin.kind.as_str(),
                origin.key,
                destination.sync,
                destination.destination,
                repository.key,
                rejection.outcome,
                rejection.field,
                keys.source_fingerprint,
                stored(keys.rendering_version),
                keys.connector_version,
                serde_json::to_string(&keys.probes).expect("a map of strings serializes"),
                keys.config,
                time(rejection.first),
                time(rejection.last),
                rejection.stub_refused
            ],
        )?;
        transaction.execute(
            "DELETE FROM unavailable_attempts
             WHERE instance = ?1 AND kind = ?2 AND key = ?3 AND sync = ?4 AND destination = ?5",
            params![
                origin.instance,
                origin.kind.as_str(),
                origin.key,
                destination.sync,
                destination.destination
            ],
        )?;
        transaction.commit()
    }

    fn clear_rejection(&mut self, origin: &Origin, destination: &DestinationId) -> Result<()> {
        self.connection.execute(
            "DELETE FROM rejections
             WHERE instance = ?1 AND kind = ?2 AND key = ?3 AND sync = ?4 AND destination = ?5",
            params![
                origin.instance,
                origin.kind.as_str(),
                origin.key,
                destination.sync,
                destination.destination
            ],
        )?;
        Ok(())
    }

    fn count_unavailable(&mut self, origin: &Origin, destination: &DestinationId) -> Result<u64> {
        self.connection
            .query_row(
                "INSERT INTO unavailable_attempts (instance, kind, key, sync, destination, attempts)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1)
                 ON CONFLICT (instance, kind, key, sync, destination)
                 DO UPDATE SET attempts = attempts + 1
                 RETURNING attempts",
                params![
                    origin.instance,
                    origin.kind.as_str(),
                    origin.key,
                    destination.sync,
                    destination.destination
                ],
                |row| row.get(0),
            )
            .map(count)
    }

    fn forget_unavailable(&mut self, origin: &Origin, destination: &DestinationId) -> Result<()> {
        self.connection.execute(
            "DELETE FROM unavailable_attempts
             WHERE instance = ?1 AND kind = ?2 AND key = ?3 AND sync = ?4 AND destination = ?5",
            params![
                origin.instance,
                origin.kind.as_str(),
                origin.key,
                destination.sync,
                destination.destination
            ],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;

    use super::*;
    use crate::store::sqlite::fixtures::*;

    fn rejection(key: &str) -> Rejection {
        let at = |second| Timestamp::from_second(second).unwrap();
        Rejection {
            origin: issue(key),
            outcome: "validation".into(),
            field: Some("title".into()),
            keys: Keys {
                source_fingerprint: "abc".into(),
                rendering_version: 3,
                connector_version: "0.0.3".into(),
                probes: BTreeMap::from([
                    ("home".into(), Some("f1".into())),
                    ("home:repository:17".into(), None),
                ]),
                config: "c1".into(),
            },
            first: at(1_000),
            last: at(2_000),
            stub_refused: false,
        }
    }

    /// ST-8: a record is read back whole, per destination, and replaced by a later one.
    #[test]
    fn a_rejection_is_kept_with_every_key_it_was_refused_at() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let first = rejection("7");
        store.reject(&repository(), &destination(), &first).unwrap();
        assert_eq!(
            store.rejection(&issue("7"), &destination()).unwrap(),
            Some(first.clone())
        );
        let elsewhere = DestinationId {
            destination: "mirror".into(),
            ..destination()
        };
        assert_eq!(store.rejection(&issue("7"), &elsewhere).unwrap(), None);

        let again = Rejection {
            outcome: "refused".into(),
            field: None,
            stub_refused: true,
            ..first
        };
        store.reject(&repository(), &destination(), &again).unwrap();
        assert_eq!(
            store
                .rejections(&repository(), ObjectKind::Issue, &destination())
                .unwrap(),
            BTreeMap::from([("7".to_string(), again)])
        );
        store.clear_rejection(&issue("7"), &destination()).unwrap();
        assert_eq!(store.rejection(&issue("7"), &destination()).unwrap(), None);
    }

    /// ENG-14: attempts are counted in a row, per copy, and a rejection starts them over.
    #[test]
    fn unavailable_attempts_are_counted_in_a_row() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let count = |store: &mut Sqlite, key: &str| {
            store
                .count_unavailable(&issue(key), &destination())
                .unwrap()
        };
        assert_eq!((count(&mut store, "7"), count(&mut store, "7")), (1, 2));
        assert_eq!(count(&mut store, "8"), 1);
        store
            .forget_unavailable(&issue("7"), &destination())
            .unwrap();
        assert_eq!(count(&mut store, "7"), 1);
        store
            .reject(&repository(), &destination(), &rejection("7"))
            .unwrap();
        assert_eq!(count(&mut store, "7"), 1);
    }
}
