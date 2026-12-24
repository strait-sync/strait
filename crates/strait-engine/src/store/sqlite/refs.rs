// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Branches and tags: `source_repositories`, `source_refs`, `ref_pushes`, `refused_refs`
//! and `replica_tips` (ST-15).

use std::collections::BTreeMap;

use jiff::Timestamp;
use rusqlite::{OptionalExtension, params};
use strait_sdk::model::{ObjectKind, Origin};

use super::{Sqlite, parse_time, time};
use crate::store::{DestinationId, Intent, RefStore, Refs, RefusedRef, Result, SourceRefs};

impl RefStore for Sqlite {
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

    fn is_pushed(
        &self,
        repository: &Origin,
        destination: &DestinationId,
        name: &str,
    ) -> Result<bool> {
        self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM ref_pushes
                             WHERE instance = ?1 AND repository = ?2 AND sync = ?3
                               AND destination = ?4 AND name = ?5 AND pushed IS NOT NULL)",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                name
            ],
            |row| row.get(0),
        )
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

    fn refused_refs(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<BTreeMap<String, RefusedRef>> {
        let mut statement = self.connection.prepare(
            "SELECT name, source, config, first, last FROM refused_refs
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
                |row| {
                    Ok((
                        row.get(0)?,
                        RefusedRef {
                            source: row.get(1)?,
                            config: row.get(2)?,
                            first: parse_time(row.get(3)?)?,
                            last: parse_time(row.get(4)?)?,
                        },
                    ))
                },
            )?
            .collect()
    }

    fn refused_on(&self, destination: &DestinationId) -> Result<Vec<(Origin, String)>> {
        let mut statement = self.connection.prepare(
            "SELECT instance, repository, name FROM refused_refs
             WHERE sync = ?1 AND destination = ?2 ORDER BY instance, repository, name",
        )?;
        statement
            .query_map(params![destination.sync, destination.destination], |row| {
                let repository = Origin {
                    instance: row.get(0)?,
                    kind: ObjectKind::Repository,
                    key: row.get(1)?,
                };
                Ok((repository, row.get(2)?))
            })?
            .collect()
    }

    fn free_refused_ref(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        name: &str,
    ) -> Result<()> {
        self.connection.execute(
            "UPDATE refused_refs SET config = NULL
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4
               AND name = ?5",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                name
            ],
        )?;
        Ok(())
    }

    fn record_refused_ref(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        name: &str,
        refused: &RefusedRef,
    ) -> Result<()> {
        self.connection.execute(
            "INSERT INTO refused_refs
                 (instance, repository, sync, destination, name, source, config, first, last)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT (instance, repository, sync, destination, name) DO UPDATE SET
                 source = excluded.source, config = excluded.config,
                 first = excluded.first, last = excluded.last",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                name,
                refused.source,
                refused.config,
                time(refused.first),
                time(refused.last)
            ],
        )?;
        Ok(())
    }

    fn forget_refused_ref(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        name: &str,
    ) -> Result<()> {
        self.connection.execute(
            "DELETE FROM refused_refs
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4
               AND name = ?5",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                name
            ],
        )?;
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::sqlite::fixtures::*;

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
}
