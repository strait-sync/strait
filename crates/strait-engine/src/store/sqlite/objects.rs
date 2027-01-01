// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Objects other than repositories: `cursors` and `detection_cursors`, their `objects` rows,
//! `actors`, `object_actors` and `copies` (ST-5 to ST-7, ST-14).

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{CopyKey, Cursor, KnownCount, RepositoryPath};

use super::references::{self, CURRENT};
use super::relations;
use super::tombstones::LIVE;
use super::{Sqlite, actors, count, stored, time};
use crate::store::{
    CopyRecord, DestinationId, ObjectRecord, ObjectStore, Queued, RecordedCopy, Result, Work,
};

impl ObjectStore for Sqlite {
    fn cursor(&self, instance: &str, scope: &str, kind: ObjectKind) -> Result<Option<Cursor>> {
        cursor(&self.connection, instance, scope, kind.as_str())
    }

    fn set_cursor(
        &mut self,
        instance: &str,
        scope: &str,
        kind: ObjectKind,
        cursor: &Cursor,
    ) -> Result<()> {
        set_cursor(&self.connection, instance, scope, kind.as_str(), cursor)
    }

    fn detection_cursor(&self, sync: &str, instance: &str, login: &str) -> Result<Option<Cursor>> {
        self.connection
            .query_row(
                "SELECT blob FROM detection_cursors
                 WHERE sync = ?1 AND instance = ?2 AND login = ?3",
                params![sync, instance, login],
                read_cursor,
            )
            .optional()
    }

    fn set_detection_cursor(
        &mut self,
        sync: &str,
        instance: &str,
        login: &str,
        cursor: &Cursor,
    ) -> Result<()> {
        self.connection.execute(
            "INSERT INTO detection_cursors (sync, instance, login, blob) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (sync, instance, login) DO UPDATE SET blob = excluded.blob",
            params![sync, instance, login, cursor.0.as_bytes()],
        )?;
        Ok(())
    }

    fn known(&self, instance: &str) -> Result<Vec<KnownCount>> {
        let mut statement = self.connection.prepare(&format!(
            "SELECT o.repository, o.kind, count(*) FROM objects o
             WHERE o.instance = ?1 AND o.repository IS NOT NULL AND NOT o.withdrawn AND {LIVE}
             GROUP BY o.repository, o.kind ORDER BY o.repository, o.kind"
        ))?;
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
                                  fingerprint, fingerprint_at, parent, created_at, tag,
                                  updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?4, ?8, ?9, ?10, 0)
             ON CONFLICT (instance, kind, key) DO UPDATE SET
                 repository = excluded.repository, number = excluded.number,
                 fingerprint = excluded.fingerprint, fingerprint_at = excluded.fingerprint_at,
                 parent = excluded.parent, created_at = excluded.created_at,
                 tag = excluded.tag, withdrawn = 0, gone = 0",
            params![
                origin.instance,
                origin.kind.as_str(),
                origin.key,
                time(at),
                record.repository.key,
                record.number.map(stored),
                record.fingerprint,
                record.parent.map(|parent| &parent.key),
                record.created_at.map(|created_at| created_at.as_second()),
                record.tag
            ],
        )?;
        transaction.execute(
            "DELETE FROM tombstones WHERE instance = ?1 AND kind = ?2 AND key = ?3",
            params![origin.instance, origin.kind.as_str(), origin.key],
        )?;
        transaction.execute(
            "DELETE FROM object_actors WHERE instance = ?1 AND kind = ?2 AND key = ?3",
            params![origin.instance, origin.kind.as_str(), origin.key],
        )?;
        actors::replace_credits(&transaction, record, at)?;
        forget_uncredited(&transaction, &origin.instance)?;
        transaction.commit()
    }

    fn record_stamps(&mut self, stamps: &[(&Origin, Timestamp)]) -> Result<()> {
        let transaction = self.connection.transaction()?;
        {
            let mut statement = transaction.prepare_cached(
                "UPDATE objects SET updated_at = ?3
                 WHERE instance = ?1 AND kind = 'issue' AND key = ?2 AND updated_at IS NOT ?3",
            )?;
            for (issue, updated_at) in stamps {
                statement.execute(params![issue.instance, issue.key, updated_at.as_second()])?;
            }
        }
        transaction.commit()
    }

    fn queue(
        &self,
        repository: &Origin,
        kind: ObjectKind,
        destination: &DestinationId,
        rendering_version: u64,
    ) -> Result<Vec<Queued>> {
        let mut statement = self.connection.prepare(&format!(
            "SELECT o.key, o.number, o.fingerprint, c.copy_key, c.copy_number,
                    c.written_fingerprint, o.parent, c.field_mask, c.rejection_stub,
                    o.kind = 'issue' AND g.issue IS NOT NULL, o.tag,
                    CASE WHEN {behind} THEN 0 WHEN {names_otherwise} THEN 1 ELSE 2 END,
                    NOT {behind} AND c.rendering_version IS ?5
                    AND ({names_otherwise} OR NOT {depends_otherwise}),
                    CASE WHEN {renamed} THEN c.source_name END, c.status = 'writing', c.closed
             FROM objects o LEFT JOIN copies c
               ON c.instance = o.instance AND c.kind = o.kind AND c.key = o.key
              AND c.sync = ?3 AND c.destination = ?4
             LEFT JOIN issue_gaps g
               ON g.instance = o.instance AND g.sync = ?3 AND g.destination = ?4
              AND g.issue = CASE o.kind WHEN 'issue' THEN o.key
                                        WHEN 'comment' THEN o.parent END
             WHERE o.instance = ?1 AND o.repository = ?2 AND o.kind = ?6
               AND o.fingerprint IS NOT NULL
               AND (o.number IS NOT NULL OR o.kind IN ('label', 'release', 'asset'))
               AND ({behind} OR {names_otherwise} OR {renders_otherwise})
               AND g.deleted IS NOT 1
             ORDER BY o.number, o.created_at, o.rowid",
            behind = behind(),
            names_otherwise = actors::names_otherwise(),
            depends_otherwise = depends_otherwise(),
            renamed = RENAMED,
            renders_otherwise = renders_otherwise()
        ))?;
        statement
            .query_map(
                params![
                    repository.instance,
                    repository.key,
                    destination.sync,
                    destination.destination,
                    stored(rendering_version),
                    kind.as_str()
                ],
                |row| {
                    let copy_key: Option<String> = row.get(3)?;
                    Ok(Queued {
                        origin: Origin {
                            instance: repository.instance.clone(),
                            kind,
                            key: row.get(0)?,
                        },
                        number: row.get::<_, Option<i64>>(1)?.map(count),
                        parent: row.get(6)?,
                        fingerprint: row.get(2)?,
                        copy: match copy_key {
                            Some(key) => Some(RecordedCopy {
                                key: CopyKey {
                                    key,
                                    number: row.get::<_, Option<i64>>(4)?.map(count),
                                },
                                written_fingerprint: row.get(5)?,
                                field_mask: mask(row.get(7)?),
                                rejection_stub: row.get(8)?,
                                writing: row.get(14)?,
                                closed: row.get(15)?,
                            }),
                            None => None,
                        },
                        gap: row.get(9)?,
                        tag: row.get(10)?,
                        work: match row.get(11)? {
                            0 => Work::Changes,
                            1 => Work::Attribution,
                            _ => Work::Gradual,
                        },
                        header_alone: row.get(12)?,
                        former_name: row.get(13)?,
                    })
                },
            )?
            .collect()
    }

    fn has_gradual(
        &self,
        repository: &Origin,
        destination: &DestinationId,
        rendering_version: u64,
    ) -> Result<bool> {
        self.connection.query_row(
            &format!(
                "SELECT EXISTS (
                     SELECT 1 FROM objects o JOIN copies c
                       ON c.instance = o.instance AND c.kind = o.kind AND c.key = o.key
                      AND c.sync = ?3 AND c.destination = ?4
                     WHERE o.instance = ?1 AND o.repository = ?2 AND o.fingerprint IS NOT NULL
                       AND NOT {behind} AND NOT {names_otherwise} AND {renders_otherwise})",
                behind = behind(),
                names_otherwise = actors::names_otherwise(),
                renders_otherwise = renders_otherwise()
            ),
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                stored(rendering_version)
            ],
            |row| row.get(0),
        )
    }

    fn copy(&self, origin: &Origin, destination: &DestinationId) -> Result<Option<RecordedCopy>> {
        self.connection
            .query_row(
                "SELECT copy_key, copy_number, written_fingerprint, field_mask, rejection_stub,
                        status = 'writing', closed
                 FROM copies
                 WHERE instance = ?1 AND kind = ?2 AND key = ?3 AND sync = ?4
                   AND destination = ?5",
                params![
                    origin.instance,
                    origin.kind.as_str(),
                    origin.key,
                    destination.sync,
                    destination.destination
                ],
                |row| {
                    Ok(RecordedCopy {
                        key: CopyKey {
                            key: row.get(0)?,
                            number: row.get::<_, Option<i64>>(1)?.map(count),
                        },
                        written_fingerprint: row.get(2)?,
                        field_mask: mask(row.get(3)?),
                        rejection_stub: row.get(4)?,
                        writing: row.get(5)?,
                        closed: row.get(6)?,
                    })
                },
            )
            .optional()
    }

    fn highest_number(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<Option<u64>> {
        let highest: Option<i64> = self.connection.query_row(
            "SELECT max(c.copy_number) FROM objects o JOIN copies c
               ON c.instance = o.instance AND c.kind = o.kind AND c.key = o.key
             WHERE o.instance = ?1 AND o.repository = ?2 AND o.kind = 'issue'
               AND c.sync = ?3 AND c.destination = ?4",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination
            ],
            |row| row.get(0),
        )?;
        Ok(highest.map(count))
    }

    fn forget_comment_copies(&mut self, issue: &Origin, destination: &DestinationId) -> Result<()> {
        self.connection.execute(
            "DELETE FROM copies
             WHERE sync = ?3 AND destination = ?4 AND kind = 'comment' AND instance = ?1
               AND key IN (SELECT key FROM objects
                           WHERE instance = ?1 AND kind = 'comment' AND parent = ?2)",
            params![
                issue.instance,
                issue.key,
                destination.sync,
                destination.destination
            ],
        )?;
        Ok(())
    }

    fn forget_copy(&mut self, origin: &Origin, destination: &DestinationId) -> Result<()> {
        self.connection.execute(
            "DELETE FROM copies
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

    fn record_copy(
        &mut self,
        origin: &Origin,
        destination: &DestinationId,
        record: &CopyRecord<'_>,
    ) -> Result<()> {
        let transaction = self.connection.transaction()?;
        // Its path is its replica's, as last recorded: the replica may have been found
        // elsewhere since `record` was given the one it had (GIT-34).
        let path = transaction
            .query_row(
                "SELECT r.copy_owner, r.copy_name FROM objects o JOIN copies r
                    ON r.instance = o.instance AND r.kind = 'repository' AND r.key = o.repository
                 WHERE o.instance = ?1 AND o.kind = ?2 AND o.key = ?3
                   AND r.sync = ?4 AND r.destination = ?5",
                params![
                    origin.instance,
                    origin.kind.as_str(),
                    origin.key,
                    destination.sync,
                    destination.destination
                ],
                |row| {
                    Ok(RepositoryPath {
                        owner: row.get(0)?,
                        name: row.get(1)?,
                    })
                },
            )
            .optional()?;
        let path = path.as_ref().unwrap_or(&record.replica.path);
        transaction.execute(
            "INSERT INTO copies (instance, kind, key, sync, destination, copy_instance, copy_key,
                                 copy_owner, copy_name, status, copy_number,
                                 written_fingerprint, field_mask, source_fingerprint,
                                 rendering_version, rejection_stub, source_name, closed, tag)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'written', ?10, ?11, ?12, ?13, ?14,
                     ?15, ?16, ?18, (SELECT tag FROM objects
                                     WHERE instance = ?1 AND kind = ?2 AND key = ?3))
             ON CONFLICT (instance, kind, key, sync, destination) DO UPDATE SET
                 copy_instance = excluded.copy_instance, copy_key = excluded.copy_key,
                 copy_owner = excluded.copy_owner, copy_name = excluded.copy_name,
                 status = excluded.status, writing_since = NULL,
                 copy_number = excluded.copy_number,
                 written_fingerprint = excluded.written_fingerprint,
                 field_mask = excluded.field_mask,
                 source_fingerprint = excluded.source_fingerprint,
                 rendering_version = excluded.rendering_version,
                 rejection_stub = excluded.rejection_stub,
                 source_name = CASE WHEN ?17 THEN coalesce(excluded.source_name, source_name)
                                    ELSE excluded.source_name END,
                 closed = excluded.closed, tag = excluded.tag",
            params![
                origin.instance,
                origin.kind.as_str(),
                origin.key,
                destination.sync,
                destination.destination,
                record.instance,
                record.copy.key,
                path.owner,
                path.name,
                record.copy.number.map(stored),
                record.written_fingerprint,
                &record.field_mask,
                record.source_fingerprint,
                stored(record.rendering_version),
                record.rejection_stub,
                record.uses.source_name,
                record.header_alone,
                record.closed
            ],
        )?;
        actors::replace_named(&transaction, origin, destination, &record.uses.actors)?;
        if !record.header_alone {
            references::replace(&transaction, origin, destination, record.uses)?;
        }
        if origin.kind == ObjectKind::Issue && !record.header_alone {
            relations::replace_copies(&transaction, origin, destination, &record.uses.relations)?;
            transaction.execute(
                "DELETE FROM issue_gaps
                 WHERE instance = ?1 AND issue = ?2 AND sync = ?3 AND destination = ?4",
                params![
                    origin.instance,
                    origin.key,
                    destination.sync,
                    destination.destination
                ],
            )?;
        }
        transaction.commit()
    }
}

/// Forgets the Actors that no object credits any more.
pub(super) fn forget_uncredited(transaction: &Transaction<'_>, instance: &str) -> Result<()> {
    transaction.execute(
        "DELETE FROM actors WHERE instance = ?1 AND NOT EXISTS (
             SELECT 1 FROM object_actors credit
             WHERE credit.instance = actors.instance AND credit.actor = actors.id)",
        params![instance],
    )?;
    Ok(())
}

/// Whether the copy `c` of the object `o` is missing, or doesn't hold what the source does:
/// written from another source fingerprint, unfinished, `writing`, which nothing says the result
/// of (ENG-84), a stub in its place, an issue's that shows other relations than the source has
/// (ENG-52), or one that still carries a label or a milestone the source deleted, whose copy is
/// kept for a native object or was taken over by another object since (ENG-74).
pub(super) fn behind() -> String {
    format!(
        "(c.key IS NULL OR c.source_fingerprint IS NOT o.fingerprint
          OR c.written_fingerprint IS NULL OR c.rejection_stub OR c.status = 'writing' OR {}
          OR EXISTS (SELECT 1 FROM render_dependencies d
                       JOIN objects w ON w.instance = d.target_instance AND w.kind = d.target
                        AND w.key = d.target_key AND w.withdrawn
                       JOIN copies held ON held.copy_instance = c.copy_instance
                        AND held.kind = d.target AND held.copy_key = d.seen
                        AND (held.kept_as IS NOT NULL OR held.key <> d.target_key)
                     WHERE d.instance = c.instance AND d.kind = c.kind AND d.key = c.key
                       AND d.sync = c.sync AND d.destination = c.destination
                       AND d.target IN ('label', 'milestone')))",
        relations::shows_otherwise()
    )
}

/// Whether the copy `c` of the object `o`, which the source still has, would render otherwise
/// now, whoever it credits: rendered by another version than `?5`, under another name of its
/// repository, or from something that came to something else since (ENG-53, ENG-54).
fn renders_otherwise() -> String {
    format!(
        "(c.rendering_version IS NOT ?5 OR {RENAMED} OR {})",
        depends_otherwise()
    )
}

/// Whether the copy `c` holds another name than its repository has now, `?2` on `?1`.
const RENAMED: &str = "(c.source_name IS NOT NULL
    AND c.source_name IS NOT (SELECT name FROM objects
                               WHERE instance = ?1 AND kind = 'repository' AND key = ?2))";

/// Whether something the rendering of the copy `c` depends on came to something else since. A
/// label or a milestone deleted on both sides is no such thing: the destination took it off the
/// copy, as the source did.
fn depends_otherwise() -> String {
    format!(
        "EXISTS (SELECT 1 FROM render_dependencies d
                  WHERE d.instance = c.instance AND d.kind = c.kind AND d.key = c.key
                    AND d.sync = c.sync AND d.destination = c.destination
                    AND d.seen IS NOT {CURRENT}
                    AND NOT (d.target IN ('label', 'milestone')
                             AND EXISTS (SELECT 1 FROM objects w
                                          WHERE w.instance = d.target_instance
                                            AND w.kind = d.target AND w.key = d.target_key
                                            AND w.withdrawn)
                             AND NOT EXISTS (SELECT 1 FROM copies held
                                              WHERE held.copy_instance = c.copy_instance
                                                AND held.kind = d.target
                                                AND held.copy_key = d.seen)))"
    )
}

/// A cursor of a scope of a source instance, `kind` saying of what (ST-14).
pub(super) fn cursor(
    connection: &Connection,
    instance: &str,
    scope: &str,
    kind: &str,
) -> Result<Option<Cursor>> {
    connection
        .query_row(
            "SELECT blob FROM cursors WHERE instance = ?1 AND scope = ?2 AND kind = ?3",
            params![instance, scope, kind],
            read_cursor,
        )
        .optional()
}

/// A cursor as the state keeps it, a blob of its UTF-8 bytes.
fn read_cursor(row: &Row<'_>) -> Result<Cursor> {
    let blob = row.get::<_, Vec<u8>>(0)?;
    String::from_utf8(blob).map(Cursor).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Blob, Box::new(error))
    })
}

pub(super) fn set_cursor(
    connection: &Connection,
    instance: &str,
    scope: &str,
    kind: &str,
    cursor: &Cursor,
) -> Result<()> {
    connection.execute(
        "INSERT INTO cursors (instance, scope, kind, blob) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (instance, scope, kind) DO UPDATE SET blob = excluded.blob",
        params![instance, scope, kind, cursor.0.as_bytes()],
    )?;
    Ok(())
}

/// A field mask as the state stores it, comma-separated.
pub(super) fn mask(stored: Option<String>) -> Vec<String> {
    stored
        .iter()
        .flat_map(|fields| fields.split(','))
        .filter(|field| !field.is_empty())
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use strait_sdk::protocol::{ReplicaKey, RepositoryPath};

    use super::*;
    use crate::store::sqlite::fixtures::*;
    use crate::store::{ActorStore, Uses};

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
        let numbers =
            |queued: Vec<Queued>| queued.iter().map(|q| q.number.unwrap()).collect::<Vec<_>>();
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
                    written_fingerprint: Some("w3"),
                    field_mask: "title,body,state".into(),
                    source_fingerprint: "f3",
                    rendering_version: 1,
                    rejection_stub: false,
                    header_alone: false,
                    closed: None,
                    uses: &Uses::default(),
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
                field_mask: vec!["title".into(), "body".into(), "state".into()],
                rejection_stub: false,
                writing: false,
                closed: None,
            })
        );
        record(&mut store, "900003", 3, "f3", &[(&ada, "author")]);
        assert_eq!(numbers(queue(&store, 2)), [3, 4]);

        // Unfinished: written with no fingerprint, it is written again (ENG-83).
        store
            .record_copy(
                &issue("900003"),
                &destination(),
                &CopyRecord {
                    instance: "home",
                    replica: &replica,
                    copy: &copy,
                    written_fingerprint: None,
                    field_mask: "title,body,state".into(),
                    source_fingerprint: "f3",
                    rendering_version: 1,
                    rejection_stub: false,
                    header_alone: false,
                    closed: None,
                    uses: &Uses::default(),
                },
            )
            .unwrap();
        let queued = queue(&store, 1);
        assert_eq!(numbers(queued.clone()), [3, 4]);
        assert_eq!(queued[0].copy.as_ref().unwrap().written_fingerprint, None);
    }

    #[test]
    fn comments_queue_by_their_issues_number_then_as_the_source_created_them() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let ada = actor(1, "ada");
        let comment = |key: &str| Origin {
            instance: "github".into(),
            kind: ObjectKind::Comment,
            key: key.into(),
        };
        let mut record_comment = |key: &str, issue_key: &str, number: u64, created: i64| {
            let (origin, issue, repository) = (comment(key), issue(issue_key), repository());
            store
                .record_object(
                    &ObjectRecord {
                        origin: &origin,
                        repository: &repository,
                        number: Some(number),
                        parent: Some(&issue),
                        tag: None,
                        created_at: Some(Timestamp::from_second(created).unwrap()),
                        fingerprint: &format!("{key}-{created}"),
                        actors: vec![(&ada, "author")],
                    },
                    Timestamp::UNIX_EPOCH,
                )
                .unwrap();
        };
        // Keys that sort otherwise than they were created in, and "99", created first,
        // recorded last: a pass that couldn't read it recorded the ones after it.
        record_comment("90", "900004", 4, 10);
        record_comment("100", "900003", 3, 20);
        record_comment("98", "900003", 3, 20);
        record_comment("99", "900003", 3, 5);
        record_comment("90", "900004", 4, 10);
        let queued: Vec<(String, Option<String>)> = store
            .queue(&repository(), ObjectKind::Comment, &destination(), 1)
            .unwrap()
            .into_iter()
            .map(|queued| (queued.origin.key, queued.parent))
            .collect();
        assert_eq!(
            queued,
            [
                ("99".to_string(), Some("900003".to_string())),
                // Created in the same second: as first recorded.
                ("100".to_string(), Some("900003".to_string())),
                ("98".to_string(), Some("900003".to_string())),
                ("90".to_string(), Some("900004".to_string())),
            ]
        );
        // Comments aren't issues: the issue count doesn't hold them.
        assert!(
            store
                .queue(&repository(), ObjectKind::Issue, &destination(), 1)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn an_objects_copy_is_found_by_its_origin() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        record(&mut store, "900003", 3, "f3", &[]);
        assert_eq!(store.copy(&issue("900003"), &destination()).unwrap(), None);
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
                    written_fingerprint: None,
                    field_mask: "title".into(),
                    source_fingerprint: "f3",
                    rendering_version: 1,
                    rejection_stub: false,
                    header_alone: false,
                    closed: None,
                    uses: &Uses::default(),
                },
            )
            .unwrap();
        assert_eq!(
            store.copy(&issue("900003"), &destination()).unwrap(),
            Some(RecordedCopy {
                key: copy,
                written_fingerprint: None,
                field_mask: vec!["title".into()],
                rejection_stub: false,
                writing: false,
                closed: None,
            })
        );
    }

    #[test]
    fn the_highest_issue_copy_number_and_a_recreated_issue_forgets_its_comments() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        record(&mut store, "900003", 3, "f3", &[]);
        let comment = Origin {
            instance: "github".into(),
            kind: ObjectKind::Comment,
            key: "77".into(),
        };
        let (issue_origin, repository) = (issue("900003"), repository());
        store
            .record_object(
                &ObjectRecord {
                    origin: &comment,
                    repository: &repository,
                    number: Some(3),
                    parent: Some(&issue_origin),
                    tag: None,
                    created_at: Some(Timestamp::UNIX_EPOCH),
                    fingerprint: "c",
                    actors: Vec::new(),
                },
                Timestamp::UNIX_EPOCH,
            )
            .unwrap();
        let replica = ReplicaKey {
            key: "17".into(),
            path: RepositoryPath {
                owner: "replicas".into(),
                name: "widgets".into(),
            },
        };
        let mut record_copy = |origin: &Origin, key: &str, number| {
            store
                .record_copy(
                    origin,
                    &destination(),
                    &CopyRecord {
                        instance: "home",
                        replica: &replica,
                        copy: &CopyKey {
                            key: key.into(),
                            number,
                        },
                        written_fingerprint: Some("w"),
                        field_mask: "body".into(),
                        source_fingerprint: "c",
                        rendering_version: 1,
                        rejection_stub: false,
                        header_alone: false,
                        closed: None,
                        uses: &Uses::default(),
                    },
                )
                .unwrap();
        };
        record_copy(&issue_origin, "301", Some(4));
        record_copy(&comment, "1300", None);

        // A comment's copy has no number of its own.
        assert_eq!(
            store.highest_number(&repository, &destination()).unwrap(),
            Some(4)
        );
        let elsewhere = DestinationId {
            sync: "main".into(),
            destination: "elsewhere".into(),
        };
        assert_eq!(store.highest_number(&repository, &elsewhere).unwrap(), None);

        store
            .forget_comment_copies(&issue_origin, &destination())
            .unwrap();
        assert_eq!(store.copy(&comment, &destination()).unwrap(), None);
        assert!(store.copy(&issue_origin, &destination()).unwrap().is_some());
        let queued = store
            .queue(&repository, ObjectKind::Comment, &destination(), 1)
            .unwrap();
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].copy, None);
    }

    #[test]
    fn a_cursor_round_trips_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let issues = |store: &Sqlite| store.cursor("github", "4242", ObjectKind::Issue).unwrap();
        assert_eq!(issues(&store), None);
        let blob = Cursor("{\"version\":1}\n\u{0}é\u{10FFFF}".to_string());
        store
            .set_cursor("github", "4242", ObjectKind::Issue, &blob)
            .unwrap();
        drop(store);
        assert_eq!(issues(&open(&dir)), Some(blob));
    }

    /// ENG-19: one sync's detection moves no other's cursor, of the same namespace too.
    #[test]
    fn each_sync_has_a_detection_cursor_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let blob = Cursor("{\"version\":1}\n\u{0}é\u{10FFFF}".to_string());
        for cursor in [&Cursor("first".into()), &blob] {
            store
                .set_detection_cursor("main", "github", "acme", cursor)
                .unwrap();
        }
        drop(store);
        let store = open(&dir);
        let detected = |sync| store.detection_cursor(sync, "github", "acme").unwrap();
        assert_eq!(detected("main"), Some(blob));
        assert_eq!(detected("second"), None);
    }
}
