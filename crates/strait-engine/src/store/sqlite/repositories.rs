// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Repositories: their `objects` rows and `authority` (ST-12, CLI-23). Their refs are in
//! `refs`.

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Transaction, params};
use strait_sdk::model::{ObjectKind, Origin, Visibility};
use strait_sdk::protocol::{ReplicaKey, RepositoryPath};

use super::{Sqlite, parse_time, time};
use crate::address::Repository;
use crate::store::{
    Authority, DestinationId, Lookup, Replica, RepositoryStore, Result, StopReason,
};

impl RepositoryStore for Sqlite {
    fn record_repository(
        &mut self,
        origin: &Origin,
        name: &str,
        visibility: Visibility,
        detected_at: Timestamp,
    ) -> Result<()> {
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO objects (instance, kind, key, detected_at, name, visibility)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (instance, kind, key) DO UPDATE SET
                 name = excluded.name, visibility = excluded.visibility",
            params![
                origin.instance,
                origin.kind.as_str(),
                origin.key,
                time(detected_at),
                name,
                visibility.to_string()
            ],
        )?;
        transaction.execute(
            "INSERT INTO repository_names (instance, name, repository) VALUES (?1, lower(?2), ?3)
             ON CONFLICT (instance, name) DO UPDATE SET repository = excluded.repository
              WHERE repository <> excluded.repository",
            params![origin.instance, name, origin.key],
        )?;
        transaction.commit()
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

    fn replica(&self, repository: &Origin, destination: &DestinationId) -> Result<Option<Replica>> {
        self.connection
            .query_row(
                "SELECT c.copy_key, c.copy_owner, c.copy_name, a.state, a.visibility,
                        a.widening, a.rearchive, a.archived, a.named_for, a.fields,
                        a.signposted_for, a.lfs, a.settings, a.narrowing_refused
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
                        narrowing_refused: row.get(13)?,
                        rearchive: row.get(6)?,
                        archived: row.get(7)?,
                        named_for: row.get(8)?,
                        signposted_for: row.get(10)?,
                        settings: row.get(12)?,
                        fields: row.get(9)?,
                        lfs: row.get::<_, i64>(11)? == 1,
                        lfs_unreported: row.get::<_, i64>(11)? == 2,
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
        lfs: bool,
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
                                    visibility, named_for, lfs)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                Authority::Provisioning.as_str(),
                time(since),
                visibility.to_string(),
                named_for,
                lfs
            ],
        )?;
        transaction.commit()
    }

    fn takes_lfs(&self, destination: &DestinationId) -> Result<bool> {
        let takes = self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM authority
                            WHERE sync = ?1 AND destination = ?2 AND lfs = 1)",
            params![destination.sync, destination.destination],
            |row| row.get(0),
        )?;
        Ok(takes)
    }

    fn set_lfs_reported(&mut self, repository: &Origin, destination: &DestinationId) -> Result<()> {
        self.connection.execute(
            "UPDATE authority SET lfs = 0
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4
               AND lfs = 2",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination
            ],
        )?;
        Ok(())
    }

    fn set_authority(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        authority: Authority,
        since: Timestamp,
    ) -> Result<()> {
        self.connection.execute(
            "UPDATE authority
                SET state = ?5, since = ?6, reason = NULL, halted_by = NULL, location = NULL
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
    ) -> Result<bool> {
        let stopped = self.connection.execute(
            "UPDATE authority
                SET since = CASE WHEN state = ?5 THEN since ELSE ?7 END,
                    state = ?5, reason = ?6, halted_by = NULL
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4
               AND state <> ?8",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                Authority::Stopped.as_str(),
                reason.as_str(),
                time(since),
                Authority::Halted.as_str()
            ],
        )?;
        Ok(stopped > 0)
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
        entry: Option<i64>,
        since: Timestamp,
    ) -> Result<bool> {
        let halted = Authority::Halted.as_str();
        let transaction = self.connection.transaction()?;
        let newly = transaction.execute(
            "UPDATE authority SET state = ?5, since = ?6, reason = NULL, halted_by = NULL
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4
               AND state <> ?5",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                halted,
                time(since)
            ],
        )?;
        transaction.execute(
            "UPDATE authority SET halted_by = ?6
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4
               AND state = ?5 AND halted_by IS NULL",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                halted,
                entry
            ],
        )?;
        transaction.commit()?;
        Ok(newly > 0)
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

    fn set_narrowing_refused(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        refused: bool,
    ) -> Result<()> {
        self.connection.execute(
            "UPDATE authority SET narrowing_refused = ?5
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                refused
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
        move_copies(&transaction, repository, destination, path)?;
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

    fn record_path(
        &mut self,
        destination: &DestinationId,
        instance: &str,
        replica: &ReplicaKey,
    ) -> Result<bool> {
        let transaction = self.connection.transaction()?;
        let repository = transaction
            .query_row(
                "SELECT instance, key FROM copies
                 WHERE copy_instance = ?1 AND kind = 'repository' AND copy_key = ?2
                   AND sync = ?3 AND destination = ?4
                   AND (copy_owner <> ?5 OR copy_name <> ?6)",
                params![
                    instance,
                    replica.key,
                    destination.sync,
                    destination.destination,
                    replica.path.owner,
                    replica.path.name
                ],
                |row| {
                    Ok(Origin {
                        instance: row.get(0)?,
                        kind: ObjectKind::Repository,
                        key: row.get(1)?,
                    })
                },
            )
            .optional()?;
        let Some(repository) = repository else {
            return Ok(false);
        };
        move_copies(&transaction, &repository, destination, &replica.path)?;
        transaction.commit()?;
        Ok(true)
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
        settings: Option<&str>,
    ) -> Result<()> {
        self.connection.execute(
            "UPDATE authority SET signposted_for = ?5, settings = ?6
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                name,
                settings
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
}

/// Gives the copy of `repository` and those of its objects the path `path`: told by the
/// repository and not by the path they had, which another replica may be recorded at.
fn move_copies(
    transaction: &Transaction<'_>,
    repository: &Origin,
    destination: &DestinationId,
    path: &RepositoryPath,
) -> Result<()> {
    transaction.execute(
        "UPDATE copies SET copy_owner = ?5, copy_name = ?6
         WHERE instance = ?1 AND sync = ?3 AND destination = ?4
           AND ((kind = 'repository' AND key = ?2)
                OR EXISTS (SELECT 1 FROM objects o
                            WHERE o.instance = copies.instance AND o.kind = copies.kind
                              AND o.key = copies.key AND o.repository = ?2))",
        params![
            repository.instance,
            repository.key,
            destination.sync,
            destination.destination,
            path.owner,
            path.name
        ],
    )?;
    Ok(())
}

/// A visibility as `authority` stores it, in column `column`.
pub(super) fn parse_visibility(column: usize, text: &str) -> rusqlite::Result<Visibility> {
    text.parse().map_err(|_| {
        rusqlite::Error::InvalidColumnType(column, "visibility".into(), rusqlite::types::Type::Text)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::sqlite::fixtures::*;

    #[test]
    fn a_replica_starts_provisioning_and_moves_on() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        assert_eq!(store.replica(&repository(), &destination()).unwrap(), None);
        assert!(!store.takes_lfs(&destination()).unwrap());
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
                true,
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
                replica.fields,
                replica.lfs,
                replica.lfs_unreported
            ),
            (false, Some("widgets"), None, true, false)
        );
        // Its destination needs `git-lfs`, and another one doesn't.
        assert!(store.takes_lfs(&destination()).unwrap());
        let elsewhere = DestinationId {
            destination: "elsewhere".into(),
            ..destination()
        };
        assert!(!store.takes_lfs(&elsewhere).unwrap());

        // A rename moves the path of the replica and of its objects' copies.
        use crate::store::ObjectStore;
        let issue = issue("31");
        store
            .connection
            .execute(
                "INSERT INTO objects (instance, kind, key, repository, detected_at)
                 VALUES ('github', 'issue', '31', ?1, '1970-01-01T00:00:00Z')",
                [&repository().key],
            )
            .unwrap();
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
                    rejection_stub: false,
                    header_alone: false,
                    closed: None,
                    uses: &crate::store::Uses::default(),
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
                true,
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
        let deselected = StopReason::Deselected;
        assert!(
            store
                .stop(&repository, &destination, deselected, at(4))
                .unwrap()
        );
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

        // Halted, naming the first entry it is given; a restart keeps it all (ST-A3).
        let mut halt = |entry, second| {
            store
                .halt(&repository, &destination, entry, at(second))
                .unwrap()
        };
        assert!(halt(None, 6));
        assert!(!halt(Some(41), 7));
        assert!(!halt(Some(42), 7));
        // Only a person takes it out: what a cycle found before it halted doesn't.
        let reason = StopReason::CannotHold;
        assert!(
            !store
                .stop(&repository, &destination, reason, at(7))
                .unwrap()
        );
        drop(store);
        let mut store = open(&dir);
        assert_eq!(
            authority_row(&store),
            ("halted".into(), time(at(6)), None, Some(41))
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
                    true,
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

    /// Records the copy of the issue `key` in `replica`, under the same key.
    fn copy_in(store: &mut Sqlite, key: &str, replica: &ReplicaKey) {
        use crate::store::ObjectStore;

        store
            .record_copy(
                &issue(key),
                &destination(),
                &crate::store::CopyRecord {
                    instance: "home",
                    replica,
                    copy: &strait_sdk::protocol::CopyKey {
                        key: key.into(),
                        number: Some(1),
                    },
                    written_fingerprint: None,
                    field_mask: String::new(),
                    source_fingerprint: "source",
                    rendering_version: 1,
                    rejection_stub: false,
                    header_alone: false,
                    closed: None,
                    uses: &crate::store::Uses::default(),
                },
            )
            .unwrap();
    }

    /// GIT-34: a replica found at another path takes the copies of its objects with it, and
    /// no other replica's, though that one is recorded at the path the first had: someone
    /// swapped them. The source name its path was chosen for stays (ENG-66).
    #[test]
    fn a_replica_found_elsewhere_moves_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let at = |key: &str, name: &str| ReplicaKey {
            key: key.into(),
            path: RepositoryPath {
                owner: "replicas".into(),
                name: name.into(),
            },
        };
        let gadgets = Origin {
            key: "77".into(),
            ..repository()
        };
        let now = Timestamp::UNIX_EPOCH;
        for (repository, key, issue) in [
            (repository(), at("17", "widgets"), "31"),
            (gadgets.clone(), at("18", "widgets"), "32"),
        ] {
            store
                .record_replica(
                    &repository,
                    &destination(),
                    "home",
                    &key,
                    "widgets",
                    Visibility::Private,
                    true,
                    now,
                )
                .unwrap();
            store
                .connection
                .execute(
                    "INSERT INTO objects (instance, kind, key, repository, detected_at)
                     VALUES ('github', 'issue', ?1, ?2, '1970-01-01T00:00:00Z')",
                    params![issue, repository.key],
                )
                .unwrap();
            copy_in(&mut store, issue, &key);
        }
        let paths = |store: &Sqlite| -> Vec<(String, String)> {
            let mut copies = store
                .connection
                .prepare("SELECT key, copy_name FROM copies ORDER BY CAST(key AS INTEGER)")
                .unwrap();
            let copies = copies.query_map([], |row| Ok((row.get(0)?, row.get(1)?)));
            copies.unwrap().map(rusqlite::Result::unwrap).collect()
        };
        let named = |names: [&str; 4]| -> Vec<(String, String)> {
            let keys = ["31", "32", "77", "4242"];
            keys.iter()
                .zip(names)
                .map(|(key, name)| (key.to_string(), name.to_string()))
                .collect()
        };

        // Where it was recorded already, nothing changes; nor for a key no replica has there.
        for (instance, found) in [
            ("home", at("17", "widgets")),
            ("home", at("99", "gears")),
            ("elsewhere", at("17", "gears")),
        ] {
            assert!(!store.record_path(&destination(), instance, &found).unwrap());
        }
        assert_eq!(paths(&store), named(["widgets"; 4]));

        let gears = at("17", "gears");
        assert!(store.record_path(&destination(), "home", &gears).unwrap());
        assert_eq!(
            paths(&store),
            named(["gears", "widgets", "widgets", "gears"])
        );
        let replica = store.replica(&repository(), &destination()).unwrap();
        let replica = replica.unwrap();
        assert_eq!(replica.key, gears);
        assert_eq!(replica.named_for.as_deref(), Some("widgets"));

        // A drain that loaded the replica before it was found writes a copy again: its path
        // stays the replica's.
        copy_in(&mut store, "31", &at("17", "widgets"));
        assert_eq!(
            paths(&store),
            named(["gears", "widgets", "widgets", "gears"])
        );

        // A rename Strait makes moves one alone too.
        let sprockets = at("18", "sprockets").path;
        store
            .set_path(&gadgets, &destination(), &sprockets, "sprockets")
            .unwrap();
        assert_eq!(
            paths(&store),
            named(["gears", "sprockets", "sprockets", "gears"])
        );
    }
}
