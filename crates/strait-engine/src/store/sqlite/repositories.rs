// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Repositories: their `objects` rows, `authority`, `source_repositories`, `source_refs`,
//! `ref_pushes` and `replica_tips` (ST-15, CLI-23).

use std::collections::BTreeMap;

use jiff::Timestamp;
use rusqlite::{OptionalExtension, params};
use strait_sdk::model::{ObjectKind, Origin, Visibility};
use strait_sdk::protocol::{ReplicaKey, RepositoryPath};

use super::{Sqlite, parse_time, time};
use crate::address::Repository;
use crate::store::{
    Authority, DestinationId, Intent, Lookup, Refs, Replica, RepositoryStore, Result, SourceRefs,
    StopReason,
};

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

    fn detected_at(&self, repository: &Origin) -> Result<Option<Timestamp>> {
        let detected: Option<String> = self
            .connection
            .query_row(
                "SELECT detected_at FROM objects WHERE instance = ?1 AND kind = ?2 AND key = ?3",
                params![
                    repository.instance,
                    repository.kind.as_str(),
                    repository.key
                ],
                |row| row.get(0),
            )
            .optional()?;
        detected.map(parse_time).transpose()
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
                "SELECT c.copy_key, c.copy_owner, c.copy_name, a.state, a.visibility,
                        a.widening, a.rearchive, a.archived, a.named_for, a.fields,
                        a.signposted_for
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
                    let visibility: String = row.get(4)?;
                    let widening: Option<String> = row.get(5)?;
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
                        visibility: parse_visibility(4, &visibility)?,
                        widening: widening
                            .map(|widening| parse_visibility(5, &widening))
                            .transpose()?,
                        rearchive: row.get(6)?,
                        archived: row.get(7)?,
                        named_for: row.get(8)?,
                        signposted_for: row.get(10)?,
                        fields: row.get(9)?,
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
        named_for: &str,
        visibility: Visibility,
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
            "INSERT INTO authority (instance, repository, sync, destination, state, since,
                                    visibility, named_for)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                Authority::Provisioning.as_str(),
                time(since),
                visibility.to_string(),
                named_for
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
            "UPDATE authority SET state = ?5, since = ?6, reason = NULL, halted_by = NULL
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

    fn stop(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        reason: StopReason,
        since: Timestamp,
    ) -> Result<()> {
        let state = Held::Stopped(reason);
        self.hold(repository, destination, state, since)
    }

    fn stop_removed(&mut self, configured: &[DestinationId], since: Timestamp) -> Result<usize> {
        // The states Strait acts on: a `missing` or `halted` replica waits for a person.
        let [provisioning, replicating, disconnected] = [
            Authority::Provisioning,
            Authority::Replicating,
            Authority::Disconnected,
        ]
        .map(Authority::as_str);
        let transaction = self.connection.transaction()?;
        let known: Vec<(String, String)> = {
            let mut statement = transaction.prepare(
                "SELECT DISTINCT sync, destination FROM authority WHERE state IN (?1, ?2, ?3)",
            )?;
            statement
                .query_map(params![provisioning, replicating, disconnected], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?
                .collect::<rusqlite::Result<_>>()?
        };
        let mut stopped = 0;
        for (sync, destination) in known {
            let removed = !configured
                .iter()
                .any(|id| id.sync == sync && id.destination == destination);
            if removed {
                stopped += transaction.execute(
                    "UPDATE authority SET state = ?3, reason = ?4, since = ?5, halted_by = NULL
                     WHERE sync = ?1 AND destination = ?2 AND state IN (?6, ?7, ?8)",
                    params![
                        sync,
                        destination,
                        Authority::Stopped.as_str(),
                        StopReason::Removed.as_str(),
                        time(since),
                        provisioning,
                        replicating,
                        disconnected
                    ],
                )?;
            }
        }
        transaction.commit()?;
        Ok(stopped)
    }

    fn halt(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        entry: i64,
        since: Timestamp,
    ) -> Result<()> {
        self.hold(repository, destination, Held::Halted(entry), since)
    }

    fn set_widening(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        widening: Option<Visibility>,
    ) -> Result<()> {
        self.connection.execute(
            "UPDATE authority SET widening = ?5
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                widening.map(|widening| widening.to_string())
            ],
        )?;
        Ok(())
    }

    fn rearchives(&self, destination: &DestinationId) -> Result<Vec<Origin>> {
        let mut statement = self.connection.prepare(
            "SELECT instance, repository FROM authority
             WHERE sync = ?1 AND destination = ?2 AND rearchive = 1
             ORDER BY instance, repository",
        )?;
        let origins = statement
            .query_map(params![destination.sync, destination.destination], |row| {
                Ok(Origin {
                    instance: row.get(0)?,
                    kind: ObjectKind::Repository,
                    key: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(origins)
    }

    fn set_rearchive(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        rearchive: bool,
    ) -> Result<()> {
        self.connection.execute(
            "UPDATE authority SET rearchive = ?5
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                rearchive
            ],
        )?;
        Ok(())
    }

    fn set_path(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        path: &RepositoryPath,
        named_for: &str,
    ) -> Result<()> {
        let transaction = self.connection.transaction()?;
        let (instance, owner, name): (String, String, String) = transaction.query_row(
            "SELECT copy_instance, copy_owner, copy_name FROM copies
             WHERE instance = ?1 AND kind = 'repository' AND key = ?2
               AND sync = ?3 AND destination = ?4",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        transaction.execute(
            "UPDATE copies SET copy_owner = ?6, copy_name = ?7
             WHERE sync = ?1 AND destination = ?2 AND copy_instance = ?3
               AND copy_owner = ?4 AND copy_name = ?5",
            params![
                destination.sync,
                destination.destination,
                instance,
                owner,
                name,
                path.owner,
                path.name
            ],
        )?;
        transaction.execute(
            "UPDATE authority SET named_for = ?5
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                named_for
            ],
        )?;
        transaction.commit()
    }

    fn set_archived(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        archived: bool,
    ) -> Result<()> {
        self.connection.execute(
            "UPDATE authority SET archived = ?5
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                archived
            ],
        )?;
        Ok(())
    }

    fn set_signposted(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        name: &str,
    ) -> Result<()> {
        self.connection.execute(
            "UPDATE authority SET signposted_for = ?5
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4",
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

    fn set_fields(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        fingerprint: &str,
    ) -> Result<()> {
        self.connection.execute(
            "UPDATE authority SET fields = ?5
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                fingerprint
            ],
        )?;
        Ok(())
    }

    fn set_visibility(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        visibility: Visibility,
    ) -> Result<()> {
        self.connection.execute(
            "UPDATE authority SET visibility = ?5
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                visibility.to_string()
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

/// A visibility as `authority` stores it, in column `column`.
fn parse_visibility(column: usize, text: &str) -> rusqlite::Result<Visibility> {
    text.parse().map_err(|_| {
        rusqlite::Error::InvalidColumnType(column, "visibility".into(), rusqlite::types::Type::Text)
    })
}

/// A state that waits, with what it records: why a replica is stopped, or the entry that
/// halted it (ST-12).
enum Held {
    Stopped(StopReason),
    Halted(i64),
}

impl Sqlite {
    /// Puts a replica in a state that waits, from `since` unless it is in that state
    /// already: a state set again keeps its `since`, and takes the reason or entry given.
    fn hold(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        held: Held,
        since: Timestamp,
    ) -> Result<()> {
        let (state, reason, halted_by) = match held {
            Held::Stopped(reason) => (Authority::Stopped, Some(reason.as_str()), None),
            Held::Halted(entry) => (Authority::Halted, None, Some(entry)),
        };
        self.connection.execute(
            "UPDATE authority
                SET since = CASE WHEN state = ?5 THEN since ELSE ?8 END,
                    state = ?5, reason = ?6, halted_by = ?7
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                state.as_str(),
                reason,
                halted_by,
                time(since)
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
            .record_replica(
                &repository(),
                &destination(),
                "home",
                &key,
                "widgets",
                Visibility::Private,
                now,
            )
            .unwrap();
        let replica = store
            .replica(&repository(), &destination())
            .unwrap()
            .unwrap();
        assert_eq!(replica.key, key);
        assert_eq!(replica.authority, Authority::Provisioning);
        assert_eq!(replica.visibility, Visibility::Private);
        assert_eq!(
            (
                replica.archived,
                replica.named_for.as_deref(),
                replica.fields
            ),
            (false, Some("widgets"), None)
        );

        // A rename moves the path of the replica and of its objects' copies.
        use crate::store::ObjectStore;
        let issue = issue("31");
        store
            .record_copy(
                &issue,
                &destination(),
                &crate::store::CopyRecord {
                    instance: "home",
                    replica: &key,
                    copy: &strait_sdk::protocol::CopyKey {
                        key: "5".into(),
                        number: Some(1),
                    },
                    written_fingerprint: None,
                    field_mask: String::new(),
                    source_fingerprint: "source",
                    rendering_version: 1,
                },
            )
            .unwrap();
        let renamed = RepositoryPath {
            owner: "replicas".into(),
            name: "sprockets".into(),
        };
        store
            .set_path(&repository(), &destination(), &renamed, "sprockets")
            .unwrap();
        store
            .set_archived(&repository(), &destination(), true)
            .unwrap();
        store
            .set_fields(&repository(), &destination(), "fingerprint")
            .unwrap();
        let replica = store
            .replica(&repository(), &destination())
            .unwrap()
            .unwrap();
        assert_eq!(replica.key.key, "17");
        assert_eq!(replica.key.path, renamed);
        assert_eq!(
            (
                replica.archived,
                replica.named_for.as_deref(),
                replica.fields.as_deref()
            ),
            (true, Some("sprockets"), Some("fingerprint"))
        );
        let copy_name: String = store
            .connection
            .query_row(
                "SELECT copy_name FROM copies WHERE kind = 'issue' AND key = '31'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(copy_name, "sprockets");

        store
            .set_authority(&repository(), &destination(), Authority::Replicating, now)
            .unwrap();
        store
            .set_visibility(&repository(), &destination(), Visibility::Public)
            .unwrap();
        store
            .set_widening(&repository(), &destination(), Some(Visibility::Public))
            .unwrap();
        store
            .set_rearchive(&repository(), &destination(), true)
            .unwrap();
        let replica = store
            .replica(&repository(), &destination())
            .unwrap()
            .unwrap();
        assert_eq!(replica.authority, Authority::Replicating);
        assert_eq!(replica.visibility, Visibility::Public);
        assert_eq!(
            (replica.widening, replica.rearchive),
            (Some(Visibility::Public), true)
        );
        store
            .set_widening(&repository(), &destination(), None)
            .unwrap();
        store
            .set_rearchive(&repository(), &destination(), false)
            .unwrap();
        let replica = store
            .replica(&repository(), &destination())
            .unwrap()
            .unwrap();
        assert_eq!((replica.widening, replica.rearchive), (None, false));
    }

    /// The authority row as SQLite holds it: state, since, reason and the halting entry.
    fn authority_row(store: &Sqlite) -> (String, String, Option<String>, Option<i64>) {
        store
            .connection
            .query_row(
                "SELECT state, since, reason, halted_by FROM authority",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap()
    }

    #[test]
    fn a_state_keeps_its_since_until_it_changes_and_across_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let (repository, destination) = (repository(), destination());
        let at = |second| Timestamp::from_second(second).unwrap();
        let key = ReplicaKey {
            key: "17".into(),
            path: RepositoryPath {
                owner: "replicas".into(),
                name: "widgets".into(),
            },
        };
        store
            .record_replica(
                &repository,
                &destination,
                "home",
                &key,
                "widgets",
                Visibility::Private,
                at(1),
            )
            .unwrap();
        store
            .set_authority(&repository, &destination, Authority::Replicating, at(2))
            .unwrap();
        store
            .set_authority(&repository, &destination, Authority::Replicating, at(3))
            .unwrap();
        assert_eq!(
            authority_row(&store),
            ("replicating".into(), time(at(2)), None, None)
        );

        // Stopped once, then again for another reason: from when it stopped.
        store
            .stop(&repository, &destination, StopReason::Deselected, at(4))
            .unwrap();
        store
            .stop(&repository, &destination, StopReason::CannotHold, at(5))
            .unwrap();
        assert_eq!(
            authority_row(&store),
            (
                "stopped".into(),
                time(at(4)),
                Some("cannot_hold".into()),
                None
            )
        );

        // Halted, naming its entry; a restart keeps it all (ST-A3).
        store.halt(&repository, &destination, 41, at(6)).unwrap();
        store.halt(&repository, &destination, 42, at(7)).unwrap();
        drop(store);
        let mut store = open(&dir);
        assert_eq!(
            authority_row(&store),
            ("halted".into(), time(at(6)), None, Some(42))
        );
        assert_eq!(
            store
                .replica(&repository, &destination)
                .unwrap()
                .unwrap()
                .authority,
            Authority::Halted
        );

        // A state of its own clears the reason and the entry.
        store
            .set_authority(&repository, &destination, Authority::Replicating, at(8))
            .unwrap();
        assert_eq!(
            authority_row(&store),
            ("replicating".into(), time(at(8)), None, None)
        );
    }

    #[test]
    fn a_removed_destinations_replicas_are_stopped_and_a_missing_one_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let at = |second| Timestamp::from_second(second).unwrap();
        let key = |key: &str| ReplicaKey {
            key: key.into(),
            path: RepositoryPath {
                owner: "replicas".into(),
                name: key.into(),
            },
        };
        let (kept, removed) = (
            destination(),
            DestinationId {
                sync: "main".into(),
                destination: "gone".into(),
            },
        );
        let other = issue("9");
        let other = Origin {
            kind: ObjectKind::Repository,
            ..other
        };
        for (origin, id, copy) in [
            (&repository(), &kept, "1"),
            (&repository(), &removed, "2"),
            (&other, &removed, "3"),
        ] {
            store
                .record_replica(
                    origin,
                    id,
                    "home",
                    &key(copy),
                    "widgets",
                    Visibility::Private,
                    at(1),
                )
                .unwrap();
        }
        store
            .set_authority(&other, &removed, Authority::Missing, at(2))
            .unwrap();
        assert_eq!(
            store
                .stop_removed(std::slice::from_ref(&kept), at(3))
                .unwrap(),
            1
        );
        let state = |origin: &Origin, id: &DestinationId| {
            store.replica(origin, id).unwrap().unwrap().authority
        };
        assert_eq!(state(&repository(), &kept), Authority::Provisioning);
        assert_eq!(state(&repository(), &removed), Authority::Stopped);
        assert_eq!(state(&other, &removed), Authority::Missing);
        // Stopped already: nothing more, and its `since` stays.
        assert_eq!(store.stop_removed(&[kept], at(4)).unwrap(), 0);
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
