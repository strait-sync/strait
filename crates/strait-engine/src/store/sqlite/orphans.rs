// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Orphaned replicas: their `authority` rows' reason, location and source visibility, and
//! what forgetting a deleted replica takes out of every table (ST-12, ENG-63, CLI-22).

use jiff::Timestamp;
use rusqlite::{OptionalExtension, params};
use strait_sdk::model::{ObjectKind, Origin};

use super::repositories::parse_visibility;
use super::{Sqlite, parse_time, relations, time};
use crate::store::{
    Authority, DestinationId, Orphan, OrphanReason, OrphanStore, Result, StopReason,
};

impl OrphanStore for Sqlite {
    fn replicas_on(&self, destination: &DestinationId) -> Result<Vec<Origin>> {
        let mut statement = self.connection.prepare(
            "SELECT instance, repository FROM authority
             WHERE sync = ?1 AND destination = ?2
             ORDER BY instance, repository",
        )?;
        statement
            .query_map(params![destination.sync, destination.destination], |row| {
                Ok(Origin {
                    instance: row.get(0)?,
                    kind: ObjectKind::Repository,
                    key: row.get(1)?,
                })
            })?
            .collect()
    }

    fn orphan(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        reason: OrphanReason,
        location: Option<&str>,
        since: Timestamp,
        archive: bool,
    ) -> Result<()> {
        self.connection.execute(
            "UPDATE authority
                SET state = ?5, since = ?6, reason = ?7, location = ?8, halted_by = NULL,
                    rearchive = CASE WHEN ?9 THEN 1 ELSE rearchive END,
                    source_visibility = (
                        SELECT visibility FROM objects
                         WHERE instance = ?1 AND kind = 'repository' AND key = ?2
                    )
             WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                Authority::Orphaned.as_str(),
                time(since),
                reason.as_str(),
                location,
                archive
            ],
        )?;
        Ok(())
    }

    fn replica_instance(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<Option<String>> {
        self.connection
            .query_row(
                "SELECT copy_instance FROM copies
                 WHERE instance = ?1 AND kind = 'repository' AND key = ?2
                   AND sync = ?3 AND destination = ?4",
                params![
                    repository.instance,
                    repository.key,
                    destination.sync,
                    destination.destination
                ],
                |row| row.get(0),
            )
            .optional()
    }

    fn orphan_of(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<Option<Orphan>> {
        let row: Option<(String, String, Option<String>, Option<String>)> = self
            .connection
            .query_row(
                "SELECT reason, since, location, source_visibility FROM authority
                 WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4
                   AND state = ?5",
                params![
                    repository.instance,
                    repository.key,
                    destination.sync,
                    destination.destination,
                    Authority::Orphaned.as_str()
                ],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((reason, since, location, source_visibility)) = row else {
            return Ok(None);
        };
        Ok(Some(Orphan {
            reason: OrphanReason::parse(&reason).ok_or_else(|| {
                rusqlite::Error::InvalidColumnType(0, "reason".into(), rusqlite::types::Type::Text)
            })?,
            since: parse_time(since)?,
            location,
            source_visibility: source_visibility
                .map(|visibility| parse_visibility(3, &visibility))
                .transpose()?,
        }))
    }

    fn stop_reason(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<Option<StopReason>> {
        let reason: Option<Option<String>> = self
            .connection
            .query_row(
                "SELECT reason FROM authority
                 WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4
                   AND state = ?5",
                params![
                    repository.instance,
                    repository.key,
                    destination.sync,
                    destination.destination,
                    Authority::Stopped.as_str()
                ],
                |row| row.get(0),
            )
            .optional()?;
        Ok(reason.flatten().as_deref().and_then(StopReason::parse))
    }

    fn issue_copies(&self, repository: &Origin, destination: &DestinationId) -> Result<u64> {
        let count: i64 = self.connection.query_row(
            "SELECT count(*) FROM copies c JOIN objects o
               ON o.instance = c.instance AND o.kind = c.kind AND o.key = c.key
             WHERE c.instance = ?1 AND c.kind = 'issue' AND o.repository = ?2
               AND c.sync = ?3 AND c.destination = ?4",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination
            ],
            |row| row.get(0),
        )?;
        Ok(u64::try_from(count).unwrap_or(0))
    }

    fn forget_replica(&mut self, repository: &Origin, destination: &DestinationId) -> Result<bool> {
        let transaction = self.connection.transaction()?;
        let on_destination = params![
            repository.instance,
            repository.key,
            destination.sync,
            destination.destination
        ];
        let deleted: bool = transaction.query_row(
            "SELECT EXISTS (SELECT 1 FROM authority
                             WHERE instance = ?1 AND repository = ?2 AND sync = ?3
                               AND destination = ?4 AND state = 'orphaned'
                               AND reason = 'deleted')",
            on_destination,
            |row| row.get(0),
        )?;
        // Before the copies, whose going forgets what their texts embed.
        transaction.execute(
            "DELETE FROM unavailable_attempts
             WHERE instance = ?1 AND sync = ?3 AND destination = ?4 AND kind = 'attachment'
               AND key IN (SELECT d.target_key FROM render_dependencies d JOIN objects o
                             ON o.instance = d.instance AND o.kind = d.kind AND o.key = d.key
                            WHERE d.target = 'attachment' AND d.target_instance = ?1
                              AND d.sync = ?3 AND d.destination = ?4 AND o.repository = ?2)",
            on_destination,
        )?;
        transaction.execute(
            "DELETE FROM copies
             WHERE instance = ?1 AND sync = ?3 AND destination = ?4
               AND ((kind = 'repository' AND key = ?2)
                    OR (kind, key) IN (SELECT kind, key FROM objects
                                        WHERE instance = ?1 AND repository = ?2))",
            on_destination,
        )?;
        transaction.execute(
            "DELETE FROM unavailable_attempts
             WHERE instance = ?1 AND sync = ?3 AND destination = ?4
               AND ((kind = 'repository' AND key = ?2)
                    OR (kind, key) IN (SELECT kind, key FROM objects
                                        WHERE instance = ?1 AND repository = ?2))",
            on_destination,
        )?;
        transaction.execute(
            "DELETE FROM issue_gaps
             WHERE instance = ?1 AND sync = ?3 AND destination = ?4
               AND issue IN (SELECT key FROM objects
                              WHERE instance = ?1 AND kind = 'issue' AND repository = ?2)",
            on_destination,
        )?;
        for table in [
            "authority",
            "ref_pushes",
            "replica_tips",
            "rejections",
            "refused_refs",
        ] {
            transaction.execute(
                &format!(
                    "DELETE FROM {table}
                     WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4"
                ),
                on_destination,
            )?;
        }
        let replicated: bool = transaction.query_row(
            "SELECT EXISTS (SELECT 1 FROM authority WHERE instance = ?1 AND repository = ?2)",
            params![repository.instance, repository.key],
            |row| row.get(0),
        )?;
        if !replicated {
            relations::forget_repository(&transaction, repository, deleted)?;
            let of_repository = params![repository.instance, repository.key];
            transaction.execute(
                "DELETE FROM object_actors
                 WHERE instance = ?1
                   AND (kind, key) IN (SELECT kind, key FROM objects
                                        WHERE instance = ?1 AND repository = ?2)",
                of_repository,
            )?;
            transaction.execute(
                "DELETE FROM copies
                 WHERE instance = ?1
                   AND ((kind = 'repository' AND key = ?2)
                        OR (kind, key) IN (SELECT kind, key FROM objects
                                            WHERE instance = ?1 AND repository = ?2))",
                of_repository,
            )?;
            transaction.execute(
                "DELETE FROM issue_gaps
                 WHERE instance = ?1
                   AND issue IN (SELECT key FROM objects
                                  WHERE instance = ?1 AND kind = 'issue' AND repository = ?2)",
                of_repository,
            )?;
            transaction.execute(
                "DELETE FROM tombstones
                 WHERE instance = ?1
                   AND (kind, key) IN (SELECT kind, key FROM objects
                                        WHERE instance = ?1 AND repository = ?2)",
                of_repository,
            )?;
            transaction.execute(
                "DELETE FROM objects
                 WHERE instance = ?1
                   AND (repository = ?2 OR (kind = 'repository' AND key = ?2))",
                of_repository,
            )?;
            transaction.execute(
                "DELETE FROM actors
                 WHERE instance = ?1
                   AND id NOT IN (SELECT actor FROM object_actors WHERE instance = ?1)",
                params![repository.instance],
            )?;
            for table in [
                "source_repositories",
                "source_refs",
                "unread",
                "repository_names",
            ] {
                transaction.execute(
                    &format!("DELETE FROM {table} WHERE instance = ?1 AND repository = ?2"),
                    of_repository,
                )?;
            }
            // A repository's own cursors, by its key: never the namespace's detection
            // cursor, whose scope is a login.
            transaction.execute(
                "DELETE FROM cursors WHERE instance = ?1 AND scope = ?2 AND kind <> 'repository'",
                of_repository,
            )?;
        }
        transaction.commit()?;
        Ok(!replicated)
    }
}

#[cfg(test)]
mod tests {
    use strait_sdk::model::Visibility;
    use strait_sdk::protocol::{Cursor, ReplicaKey, RepositoryPath};

    use super::*;
    use crate::store::sqlite::fixtures::*;
    use crate::store::{Lookup, ObjectStore, RefStore, Refs, RepositoryStore};

    fn at(second: i64) -> Timestamp {
        Timestamp::from_second(second).unwrap()
    }

    fn replicate(store: &mut Sqlite, destination: &DestinationId, key: &str) {
        store
            .record_replica(
                &repository(),
                destination,
                "beta",
                &ReplicaKey {
                    key: key.into(),
                    path: RepositoryPath {
                        owner: "replicas".into(),
                        name: "widgets".into(),
                    },
                },
                "widgets",
                Visibility::Private,
                true,
                at(1),
            )
            .unwrap();
    }

    #[test]
    fn an_orphan_records_why_where_and_the_visibility_its_source_last_had() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        store
            .record_repository(&repository(), "acme/widgets", Visibility::Public, at(1))
            .unwrap();
        replicate(&mut store, &destination(), "17");
        assert_eq!(
            store.orphan_of(&repository(), &destination()).unwrap(),
            None
        );
        assert_eq!(
            store.replicas_on(&destination()).unwrap(),
            vec![repository()]
        );

        store
            .orphan(
                &repository(),
                &destination(),
                OrphanReason::Transferred,
                Some("elsewhere/widgets"),
                at(2),
                false,
            )
            .unwrap();
        let replica = store
            .replica(&repository(), &destination())
            .unwrap()
            .unwrap();
        assert_eq!(replica.authority, Authority::Orphaned);
        assert!(!replica.rearchive, "no archive asked for");
        assert_eq!(
            store
                .replica_instance(&repository(), &destination())
                .unwrap()
                .as_deref(),
            Some("beta"),
        );
        assert_eq!(
            store.orphan_of(&repository(), &destination()).unwrap(),
            Some(Orphan {
                reason: OrphanReason::Transferred,
                since: at(2),
                location: Some("elsewhere/widgets".into()),
                source_visibility: Some(Visibility::Public),
            })
        );

        // Kept: stopped, for that reason.
        store
            .stop(&repository(), &destination(), StopReason::Kept, at(3))
            .unwrap();
        assert_eq!(
            store.orphan_of(&repository(), &destination()).unwrap(),
            None
        );
        assert_eq!(
            store.stop_reason(&repository(), &destination()).unwrap(),
            Some(StopReason::Kept)
        );
    }

    #[test]
    fn an_orphan_entered_with_an_archive_owes_it_in_the_same_write() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        store
            .record_repository(&repository(), "acme/widgets", Visibility::Public, at(1))
            .unwrap();
        replicate(&mut store, &destination(), "17");
        store
            .orphan(
                &repository(),
                &destination(),
                OrphanReason::Deleted,
                None,
                at(2),
                true,
            )
            .unwrap();
        let replica = store
            .replica(&repository(), &destination())
            .unwrap()
            .unwrap();
        assert_eq!(
            (replica.authority, replica.rearchive),
            (Authority::Orphaned, true)
        );
    }

    #[test]
    fn a_forgotten_replica_takes_its_repository_once_no_other_holds_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        store
            .record_repository(&repository(), "acme/widgets", Visibility::Public, at(1))
            .unwrap();
        let other = DestinationId {
            sync: "main".into(),
            destination: "away".into(),
        };
        replicate(&mut store, &destination(), "17");
        replicate(&mut store, &other, "18");
        store
            .set_source_refs(&repository(), &Refs::new(), at(1))
            .unwrap();
        store
            .record_push(&repository(), &destination(), "refs/heads/main", Some("a"))
            .unwrap();
        let cursor = Cursor("issues".into());
        store
            .set_cursor(
                &repository().instance,
                &repository().key,
                ObjectKind::Issue,
                &cursor,
            )
            .unwrap();

        assert!(!store.forget_replica(&repository(), &destination()).unwrap());
        assert_eq!(store.replica(&repository(), &destination()).unwrap(), None);
        assert!(
            store
                .pushed_refs(&repository(), &destination())
                .unwrap()
                .is_empty()
        );
        // Another destination still holds one: the repository stays.
        assert!(store.replica(&repository(), &other).unwrap().is_some());
        assert_eq!(
            store
                .repositories(Lookup::Name("acme/widgets"))
                .unwrap()
                .len(),
            1
        );

        assert!(store.forget_replica(&repository(), &other).unwrap());
        assert!(
            store
                .repositories(Lookup::Name("acme/widgets"))
                .unwrap()
                .is_empty()
        );
        assert_eq!(store.source_refs(&repository()).unwrap(), None);
        assert_eq!(
            store
                .cursor(&repository().instance, &repository().key, ObjectKind::Issue)
                .unwrap(),
            None
        );
        assert_eq!(store.detected_at(&repository()).unwrap(), None);
    }
}
