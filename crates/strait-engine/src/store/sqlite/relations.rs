// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `relations`, `relation_ends` and `relation_copies` (ST-9, ENG-21).

use std::collections::BTreeSet;

use rusqlite::{OptionalExtension, Transaction, params};
use strait_sdk::model::{ObjectKind, Origin, Relation, RelationKind};
use strait_sdk::protocol::{IssueRelations, RepositoryPath};

use super::tombstones::LIVE;
use super::{Sqlite, count, stored};
use crate::store::{DestinationId, Place, RelationStore, Result};

/// Whether the copy `c` of the object `o`, an issue the source still has, shows other
/// relations than its sync read for it.
pub(super) fn shows_otherwise() -> String {
    format!(
        "(o.kind = 'issue' AND {LIVE}
     AND (
        EXISTS (SELECT 1 FROM shown_relations s
                 WHERE s.instance = o.instance AND s.issue = o.key AND s.sync = c.sync
                   AND NOT EXISTS (SELECT 1 FROM relation_copies r
                                    WHERE r.instance = o.instance AND r.issue = o.key
                                      AND r.sync = c.sync AND r.destination = c.destination
                                      AND r.kind = s.kind AND r.from_key = s.from_key
                                      AND r.to_key = s.to_key))
        OR EXISTS (SELECT 1 FROM relation_copies r
                    WHERE r.instance = o.instance AND r.issue = o.key
                      AND r.sync = c.sync AND r.destination = c.destination
                      AND NOT EXISTS (SELECT 1 FROM relations s
                                       WHERE s.instance = r.instance AND s.sync = r.sync
                                         AND s.kind = r.kind
                                         AND s.from_key = r.from_key AND s.to_key = r.to_key))))"
    )
}

/// Replaces the relations an issue's copy shows.
pub(super) fn replace_copies(
    transaction: &Transaction<'_>,
    issue: &Origin,
    destination: &DestinationId,
    relations: &[Relation],
) -> Result<()> {
    let DestinationId { sync, destination } = destination;
    transaction.execute(
        "DELETE FROM relation_copies
         WHERE instance = ?1 AND issue = ?2 AND sync = ?3 AND destination = ?4",
        params![issue.instance, issue.key, sync, destination],
    )?;
    let mut insert = transaction.prepare_cached(
        "INSERT INTO relation_copies (instance, issue, sync, destination, kind, from_key, to_key)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT DO NOTHING",
    )?;
    for Relation { kind, from, to } in relations {
        insert.execute(params![
            issue.instance,
            issue.key,
            sync,
            destination,
            kind.as_str(),
            from.key,
            to.key
        ])?;
    }
    Ok(())
}

/// Deletes the relations of `issue` that `which` picks, by its key as `?2`, of those `sync`
/// read, or every sync, and returns the issues at their ends.
fn delete(
    transaction: &Transaction<'_>,
    sync: Option<&str>,
    issue: &Origin,
    which: &str,
) -> Result<BTreeSet<String>> {
    let mut statement = transaction.prepare_cached(&format!(
        "DELETE FROM relations WHERE instance = ?1 AND (?3 IS NULL OR sync = ?3) AND ({which})
         RETURNING from_key, to_key"
    ))?;
    let rows = statement.query_map(params![issue.instance, issue.key, sync], |row| {
        Ok([row.get(0)?, row.get(1)?])
    })?;
    let mut ends = BTreeSet::new();
    for row in rows {
        ends.extend(row?);
    }
    Ok(ends)
}

/// Forgets where each of `issues` is, unless a relation still names it.
fn forget_ends(
    transaction: &Transaction<'_>,
    instance: &str,
    issues: &BTreeSet<String>,
) -> Result<()> {
    let mut forget = transaction.prepare_cached(
        "DELETE FROM relation_ends WHERE instance = ?1 AND issue = ?2
            AND NOT EXISTS (SELECT 1 FROM relations r
                             WHERE r.instance = ?1 AND r.from_key = relation_ends.issue)
            AND NOT EXISTS (SELECT 1 FROM relations r
                             WHERE r.instance = ?1 AND r.to_key = relation_ends.issue)",
    )?;
    for issue in issues {
        forget.execute(params![instance, issue])?;
    }
    Ok(())
}

/// What becomes of the relations with the issues of a repository the state is about to forget.
/// They go with one the source `deleted` (ENG-21). Those with the issues of any other stay, and
/// where each is with them: the link form needs it (ENG-49).
pub(super) fn forget_repository(
    transaction: &Transaction<'_>,
    repository: &Origin,
    deleted: bool,
) -> Result<()> {
    if !deleted {
        transaction.execute(
            "INSERT INTO relation_ends (instance, issue, repository, name, number)
             SELECT p.instance, p.issue, p.repository, p.name, p.number
               FROM objects o JOIN issue_places p ON p.instance = o.instance AND p.issue = o.key
              WHERE o.instance = ?1 AND o.kind = 'issue' AND o.repository = ?2
                AND (EXISTS (SELECT 1 FROM relations r
                              WHERE r.instance = o.instance AND r.from_key = o.key)
                     OR EXISTS (SELECT 1 FROM relations r
                                 WHERE r.instance = o.instance AND r.to_key = o.key))
             ON CONFLICT (instance, issue) DO UPDATE SET
                 repository = excluded.repository, name = excluded.name,
                 number = excluded.number",
            params![repository.instance, repository.key],
        )?;
        return Ok(());
    }
    let issues: Vec<String> = transaction
        .prepare_cached(
            "SELECT key FROM objects WHERE instance = ?1 AND kind = 'issue' AND repository = ?2",
        )?
        .query_map(params![repository.instance, repository.key], |row| {
            row.get(0)
        })?
        .collect::<Result<_>>()?;
    for key in issues {
        drop_relations(
            transaction,
            &Origin {
                instance: repository.instance.clone(),
                kind: ObjectKind::Issue,
                key,
            },
        )?;
    }
    Ok(())
}

/// Gives the relations an issue is an end of, whichever sync read them, to its successor, which
/// is at `place`: those that the issue at the other end is read with, since it isn't read again
/// for this. The issue's own go, as its successor is read with its own: only one that either end
/// is read with passes too, unless the state holds the successor and the sync that read the
/// relation reads its repository, where it replicates it.
pub(super) fn pass_relations(
    transaction: &Transaction<'_>,
    issue: &Origin,
    (successor, place): (&Origin, &Place),
) -> Result<()> {
    let held: Vec<(String, String, String, String)> = transaction
        .prepare_cached(
            "SELECT sync, kind, from_key, to_key FROM relations
             WHERE instance = ?1
               AND (from_key = ?2 AND kind = 'blocks'
                    OR to_key = ?2 AND kind IN ('parent', 'duplicate_of')
                    OR (from_key = ?2 OR to_key = ?2) AND kind = 'relates_to'
                       AND NOT EXISTS (SELECT 1 FROM objects held JOIN authority a
                                           ON a.instance = held.instance
                                          AND a.repository = held.repository
                                        WHERE held.instance = ?1 AND held.kind = 'issue'
                                          AND held.key = ?3 AND a.sync = relations.sync
                                          AND NOT EXISTS (SELECT 1 FROM unread u
                                                           WHERE u.sync = a.sync
                                                             AND u.instance = a.instance
                                                             AND u.repository = a.repository)))",
        )?
        .query_map(params![issue.instance, issue.key, successor.key], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<Result<_>>()?;
    if held.is_empty() {
        return drop_relations(transaction, issue);
    }
    transaction.execute(
        "INSERT INTO relation_ends (instance, issue, repository, name, number)
         VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT DO NOTHING",
        params![
            successor.instance,
            successor.key,
            place.repository.key,
            format!("{}/{}", place.path.owner, place.path.name),
            stored(place.number)
        ],
    )?;
    let now = |key: String| Origin {
        key: if key == issue.key {
            successor.key.clone()
        } else {
            key
        },
        ..issue.clone()
    };
    for (sync, kind, from, to) in held {
        let Some(kind) = RelationKind::parse(&kind) else {
            continue;
        };
        let Relation { kind, from, to } = Relation::between(kind, now(from), now(to));
        if from == to {
            continue;
        }
        transaction.execute(
            "INSERT INTO relations (instance, sync, kind, from_key, to_key)
             VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT DO NOTHING",
            params![issue.instance, sync, kind.as_str(), from.key, to.key],
        )?;
    }
    drop_relations(transaction, issue)
}

/// Drops every relation an issue is an end of, whichever sync read it.
pub(super) fn drop_relations(transaction: &Transaction<'_>, issue: &Origin) -> Result<()> {
    let named = delete(transaction, None, issue, "from_key = ?2 OR to_key = ?2")?;
    forget_ends(transaction, &issue.instance, &named)
}

impl RelationStore for Sqlite {
    fn record_relations(&mut self, sync: &str, read: &IssueRelations) -> Result<()> {
        let IssueRelations {
            issue,
            relations,
            ends,
        } = read;
        let transaction = self.connection.transaction()?;
        let named = delete(
            &transaction,
            Some(sync),
            issue,
            "(from_key = ?2 AND kind IN ('parent', 'duplicate_of', 'relates_to'))
             OR (to_key = ?2 AND kind IN ('blocks', 'relates_to'))",
        )?;
        for Relation { kind, from, to } in relations {
            transaction.execute(
                "INSERT INTO relations (instance, sync, kind, from_key, to_key)
                 VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT DO NOTHING",
                params![issue.instance, sync, kind.as_str(), from.key, to.key],
            )?;
        }
        for end in ends {
            transaction.execute(
                "INSERT INTO relation_ends (instance, issue, repository, name, number)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (instance, issue) DO UPDATE SET
                     repository = excluded.repository, name = excluded.name,
                     number = excluded.number",
                params![
                    end.origin.instance,
                    end.origin.key,
                    end.repository.key,
                    format!("{}/{}", end.path.owner, end.path.name),
                    stored(end.number)
                ],
            )?;
        }
        forget_ends(&transaction, &issue.instance, &named)?;
        transaction.commit()
    }

    fn relations_shown(&self, sync: &str, issue: &Origin) -> Result<Vec<Relation>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT kind, from_key, to_key FROM shown_relations
             WHERE instance = ?1 AND issue = ?2 AND sync = ?3 ORDER BY kind, from_key, to_key",
        )?;
        let rows = statement.query_map(params![issue.instance, issue.key, sync], |row| {
            let end = |key| Origin {
                instance: issue.instance.clone(),
                kind: ObjectKind::Issue,
                key,
            };
            let kind: String = row.get(0)?;
            Ok((kind, end(row.get(1)?), end(row.get(2)?)))
        })?;
        let mut relations = Vec::new();
        for row in rows {
            let (kind, from, to) = row?;
            if let Some(kind) = RelationKind::parse(&kind) {
                relations.push(Relation { kind, from, to });
            }
        }
        Ok(relations)
    }

    fn place(&self, issue: &Origin) -> Result<Option<Place>> {
        let found = self
            .connection
            .query_row(
                "SELECT repository, name, number FROM issue_places
                 WHERE instance = ?1 AND issue = ?2",
                params![issue.instance, issue.key],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()?;
        Ok(found.and_then(|(repository, name, number)| {
            let (owner, name) = name.rsplit_once('/')?;
            Some(Place {
                repository: Origin {
                    instance: issue.instance.clone(),
                    kind: ObjectKind::Repository,
                    key: repository,
                },
                path: RepositoryPath {
                    owner: owner.to_string(),
                    name: name.to_string(),
                },
                number: count(number),
            })
        }))
    }
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use strait_sdk::model::Visibility;
    use strait_sdk::protocol::{CopyKey, RelationEnd, ReplicaKey};

    use super::*;
    use crate::store::sqlite::fixtures::*;
    use crate::store::{
        CopyRecord, Dependency, ObjectStore, Queued, ReferenceStore, RepositoryStore, Tombstone,
        TombstoneStore, Uses, Work,
    };

    fn relation(kind: RelationKind, from: &str, to: &str) -> Relation {
        Relation::between(kind, issue(from), issue(to))
    }

    fn read(store: &mut Sqlite, of: &str, relations: &[Relation]) {
        let read = IssueRelations {
            issue: issue(of),
            relations: relations.to_vec(),
            ends: Vec::new(),
        };
        store.record_relations(&destination().sync, &read).unwrap();
    }

    /// A state with the issues 1 to 4 of `acme/widgets`, by the keys `1` to `4`.
    fn widgets(dir: &tempfile::TempDir) -> Sqlite {
        let mut store = open(dir);
        let (public, at) = (Visibility::Public, Timestamp::UNIX_EPOCH);
        store
            .record_repository(&repository(), "acme/widgets", public, at)
            .unwrap();
        for (key, number) in [("1", 1), ("2", 2), ("3", 3), ("4", 4)] {
            record(&mut store, key, number, "f", &[]);
        }
        store
    }

    fn shown(store: &Sqlite, of: &str) -> Vec<Relation> {
        store
            .relations_shown(&destination().sync, &issue(of))
            .unwrap()
    }

    /// Records a copy of an issue that shows what the state holds for it.
    fn copied(store: &mut Sqlite, key: &str) {
        copied_from(store, key, "f");
    }

    /// Records a copy written from the source fingerprint `from`, or from what stands for it.
    fn copied_from(store: &mut Sqlite, key: &str, from: &str) {
        let replica = ReplicaKey {
            key: "17".into(),
            path: RepositoryPath {
                owner: "replicas".into(),
                name: "widgets".into(),
            },
        };
        let uses = Uses {
            relations: shown(store, key),
            ..Uses::default()
        };
        let record = CopyRecord {
            instance: "home",
            replica: &replica,
            copy: &CopyKey {
                key: format!("copy-{key}"),
                number: Some(key.parse().unwrap()),
            },
            written_fingerprint: Some("w"),
            field_mask: "body".into(),
            source_fingerprint: from,
            rendering_version: 1,
            rejection_stub: false,
            header_alone: false,
            closed: None,
            uses: &uses,
        };
        store
            .record_copy(&issue(key), &destination(), &record)
            .unwrap();
    }

    fn deleted(store: &mut Sqlite, key: &str) {
        let at = Timestamp::UNIX_EPOCH;
        let recorded = store.record_tombstone(&issue(key), &Tombstone::Deleted, at);
        assert!(recorded.unwrap());
    }

    /// The numbers of the issues queued, each as a change of the source.
    fn queued(store: &Sqlite) -> Vec<u64> {
        let queue = store.queue(&repository(), ObjectKind::Issue, &destination(), 1);
        let queue = queue.unwrap();
        let changes = |queued: &Queued| queued.work == Work::Changes;
        assert!(queue.iter().all(changes), "{queue:?}");
        assert!(!store.has_gradual(&repository(), &destination(), 1).unwrap());
        queue.iter().map(|queued| queued.number.unwrap()).collect()
    }

    #[test]
    fn both_ends_show_a_relation_and_only_the_duplicate_shows_its_original() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = widgets(&dir);
        for kind in [
            RelationKind::Parent,
            RelationKind::RelatesTo,
            RelationKind::DuplicateOf,
        ] {
            let one = relation(kind, "1", "2");
            read(&mut store, "1", std::slice::from_ref(&one));
            assert_eq!(shown(&store, "1"), std::slice::from_ref(&one));
            let reverse = shown(&store, "2");
            match kind {
                RelationKind::DuplicateOf => assert_eq!(reverse, []),
                _ => assert_eq!(reverse, [one]),
            }
        }
        // Read from the blocked side alone.
        let blocks = relation(RelationKind::Blocks, "3", "4");
        read(&mut store, "4", std::slice::from_ref(&blocks));
        assert_eq!(shown(&store, "3"), std::slice::from_ref(&blocks));
        assert_eq!(shown(&store, "4"), [blocks]);
    }

    /// A read says what an issue's own side holds, and nothing of what the other issues' do.
    #[test]
    fn a_read_replaces_its_issue_s_side_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = widgets(&dir);
        let child = relation(RelationKind::Parent, "2", "1");
        let blocked = relation(RelationKind::Blocks, "1", "3");
        let copy = relation(RelationKind::DuplicateOf, "4", "1");
        let related = relation(RelationKind::RelatesTo, "1", "4");
        read(&mut store, "2", std::slice::from_ref(&child));
        read(&mut store, "3", std::slice::from_ref(&blocked));
        read(&mut store, "4", &[copy.clone(), related]);
        assert_eq!(shown(&store, "1").len(), 3);

        // Read again, with nothing: its `relates_to` is gone, the rest is the others' to say.
        read(&mut store, "1", &[]);
        assert_eq!(shown(&store, "1"), [blocked, child]);
        assert_eq!(shown(&store, "4"), [copy]);
        read(&mut store, "2", &[]);
        read(&mut store, "3", &[]);
        assert_eq!(shown(&store, "1"), []);
    }

    /// ENG-52: both ends' copies are behind once a relation appears or goes.
    #[test]
    fn a_relation_that_appears_or_goes_queues_each_copy_that_shows_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = widgets(&dir);
        for key in ["1", "2", "3", "4"] {
            copied(&mut store, key);
        }
        assert!(queued(&store).is_empty());

        let blocks = relation(RelationKind::Blocks, "1", "2");
        let copy = relation(RelationKind::DuplicateOf, "2", "3");
        read(&mut store, "2", &[blocks.clone(), copy.clone()]);
        assert_eq!(queued(&store), [1, 2]);
        copied(&mut store, "1");
        assert_eq!(queued(&store), [2]);
        copied(&mut store, "2");
        assert!(queued(&store).is_empty());

        // The same relations read again leave nothing behind.
        read(&mut store, "2", &[blocks, copy.clone()]);
        assert!(queued(&store).is_empty());
        read(&mut store, "2", &[copy]);
        assert_eq!(queued(&store), [1, 2]);
    }

    /// Two syncs' tokens may not see the same issues: neither shows what the other alone read,
    /// nor takes away what the other's token doesn't see.
    #[test]
    fn a_sync_shows_what_it_read_itself_and_nothing_another_did() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = widgets(&dir);
        for key in ["1", "2", "3", "4"] {
            copied(&mut store, key);
        }
        let other = |store: &mut Sqlite, relations: &[Relation]| {
            let read = IssueRelations {
                issue: issue("2"),
                relations: relations.to_vec(),
                ends: Vec::new(),
            };
            store.record_relations("other", &read).unwrap();
        };
        let blocks = relation(RelationKind::Blocks, "1", "2");
        other(&mut store, std::slice::from_ref(&blocks));
        assert_eq!((shown(&store, "1"), shown(&store, "2")), (vec![], vec![]));
        assert!(queued(&store).is_empty());
        for key in ["1", "2"] {
            let there = store.relations_shown("other", &issue(key)).unwrap();
            assert_eq!(there, std::slice::from_ref(&blocks));
        }

        read(&mut store, "2", std::slice::from_ref(&blocks));
        assert_eq!(queued(&store), [1, 2]);
        other(&mut store, &[]);
        assert_eq!(shown(&store, "1"), [blocks]);

        // A deletion is one for both.
        deleted(&mut store, "2");
        assert_eq!(shown(&store, "1"), []);
    }

    /// ENG-A5: the other ends stop showing them, and the stub in the deleted issue's place shows
    /// none, whatever a read of another issue still says.
    #[test]
    fn a_deleted_issue_s_relations_leave_the_state() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = widgets(&dir);
        read(
            &mut store,
            "2",
            &[
                relation(RelationKind::Parent, "2", "1"),
                relation(RelationKind::Blocks, "3", "2"),
            ],
        );
        let kept = relation(RelationKind::RelatesTo, "3", "4");
        read(&mut store, "4", std::slice::from_ref(&kept));
        for key in ["1", "2", "3", "4"] {
            copied(&mut store, key);
        }
        deleted(&mut store, "2");
        assert_eq!(shown(&store, "2"), []);
        assert_eq!(shown(&store, "1"), []);
        assert_eq!(shown(&store, "3"), [kept]);
        assert_eq!(queued(&store), [1, 2, 3]);
        copied_from(&mut store, "2", "deleted");
        assert_eq!(queued(&store), [1, 3]);
        read(&mut store, "1", &[relation(RelationKind::Parent, "1", "2")]);
        assert_eq!(queued(&store), [1, 3]);
    }

    #[test]
    fn a_forgotten_copy_leaves_nothing_of_the_relations_it_showed() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = widgets(&dir);
        read(&mut store, "1", &[relation(RelationKind::Parent, "1", "2")]);
        copied(&mut store, "1");
        copied(&mut store, "2");
        store.forget_copy(&issue("1"), &destination()).unwrap();
        let left: Vec<String> = store
            .connection
            .prepare("SELECT issue FROM relation_copies")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(left, ["2"]);
    }

    /// The state says where an issue it holds is, and the read that named it for any other.
    #[test]
    fn an_issue_is_where_the_state_has_it_or_else_where_a_relation_named_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = widgets(&dir);
        let end = |key: &str, repository: &str, path: (&str, &str), number| RelationEnd {
            origin: issue(key),
            repository: Origin {
                key: repository.into(),
                ..super::super::fixtures::repository()
            },
            path: RepositoryPath {
                owner: path.0.into(),
                name: path.1.into(),
            },
            number,
        };
        let names = IssueRelations {
            issue: issue("1"),
            relations: vec![
                relation(RelationKind::Parent, "1", "2"),
                relation(RelationKind::DuplicateOf, "1", "77"),
            ],
            ends: vec![
                end("2", "4242", ("acme", "old-name"), 9),
                end("77", "88", ("acme", "secrets"), 5),
            ],
        };
        store.record_relations(&destination().sync, &names).unwrap();
        let place = |store: &Sqlite, key: &str| {
            let place = store.place(&issue(key)).unwrap()?;
            let name = format!("{}/{}", place.path.owner, place.path.name);
            Some((place.repository.key, name, place.number))
        };
        let on = Dependency::Place { issue: issue("77") };
        let current = |store: &Sqlite| store.current(&on, &issue("1"), &destination()).unwrap();
        assert_eq!(
            place(&store, "2"),
            Some(("4242".into(), "acme/widgets".into(), 2))
        );
        assert_eq!(
            place(&store, "77"),
            Some(("88".into(), "acme/secrets".into(), 5))
        );
        assert_eq!(current(&store).as_deref(), Some("acme/secrets#5"));
        assert_eq!(place(&store, "78"), None);

        // Its repository renamed, then no relation names it.
        let secrets = Origin {
            key: "88".into(),
            ..repository()
        };
        let (private, at) = (Visibility::Private, Timestamp::UNIX_EPOCH);
        store
            .record_repository(&secrets, "acme/vault", private, at)
            .unwrap();
        assert_eq!(current(&store).as_deref(), Some("acme/vault#5"));
        read(&mut store, "1", &[]);
        assert_eq!(place(&store, "77"), None);
        assert_eq!(current(&store), None);
    }
}
