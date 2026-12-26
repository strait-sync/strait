// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `tombstones` (ST-6, ENG-20).

use jiff::Timestamp;
use rusqlite::{OptionalExtension, params};
use strait_sdk::model::{ObjectKind, Origin};

use super::objects::forget_uncredited;
use super::{Sqlite, count, relations, stored, time};
use crate::store::{LiveIssue, RelationStore, Result, Tombstone, TombstoneStore};

impl TombstoneStore for Sqlite {
    fn record_tombstone(
        &mut self,
        issue: &Origin,
        tombstone: &Tombstone,
        at: Timestamp,
    ) -> Result<bool> {
        let transaction = self.connection.transaction()?;
        let changed = transaction.execute(
            "UPDATE objects SET fingerprint = ?3, fingerprint_at = ?4
             WHERE instance = ?1 AND kind = 'issue' AND key = ?2 AND fingerprint IS NOT ?3",
            params![issue.instance, issue.key, tombstone.fingerprint(), time(at)],
        )?;
        if changed == 0 {
            return Ok(false);
        }
        let (successor, place) = match tombstone {
            Tombstone::Deleted => (None, None),
            Tombstone::Moved(successor, place) => (Some(successor), Some(place)),
        };
        transaction.execute(
            "INSERT INTO tombstones (instance, kind, key, recorded_at, successor, repository,
                                     name, number)
             VALUES (?1, 'issue', ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (instance, kind, key) DO UPDATE SET
                 recorded_at = excluded.recorded_at, successor = excluded.successor,
                 repository = excluded.repository, name = excluded.name,
                 number = excluded.number",
            params![
                issue.instance,
                issue.key,
                time(at),
                successor.map(|successor| &successor.key),
                place.map(|place| &place.repository.key),
                place.map(|place| format!("{}/{}", place.path.owner, place.path.name)),
                place.map(|place| stored(place.number)),
            ],
        )?;
        match tombstone {
            Tombstone::Deleted => relations::drop_relations(&transaction, issue)?,
            Tombstone::Moved(successor, place) => {
                relations::pass_relations(&transaction, issue, (successor, place))?;
            }
        }
        transaction.execute(
            "DELETE FROM object_actors
             WHERE instance = ?1
               AND (kind = 'issue' AND key = ?2
                    OR kind = 'comment' AND key IN (SELECT key FROM objects
                                                     WHERE instance = ?1 AND kind = 'comment'
                                                       AND parent = ?2))",
            params![issue.instance, issue.key],
        )?;
        forget_uncredited(&transaction, &issue.instance)?;
        transaction.execute(
            "UPDATE objects SET withdrawn = 1, fingerprint = NULL
             WHERE instance = ?1 AND kind = 'comment' AND parent = ?2",
            params![issue.instance, issue.key],
        )?;
        transaction.commit()?;
        Ok(true)
    }

    fn tombstone(&self, issue: &Origin) -> Result<Option<Tombstone>> {
        let found: Option<Option<String>> = self
            .connection
            .query_row(
                "SELECT successor FROM tombstones
                 WHERE instance = ?1 AND kind = 'issue' AND key = ?2",
                params![issue.instance, issue.key],
                |row| row.get(0),
            )
            .optional()?;
        let Some(Some(key)) = found else {
            return Ok(found.map(|_| Tombstone::Deleted));
        };
        let successor = Origin {
            key,
            ..issue.clone()
        };
        let place = self.place(&successor)?;
        Ok(place.map(|place| Tombstone::Moved(successor, place)))
    }

    fn live_issue_count(&self, repository: &Origin) -> Result<u64> {
        let live: i64 = self
            .connection
            .prepare_cached(&format!(
                "SELECT count(*) FROM objects o
                 WHERE o.instance = ?1 AND o.repository = ?2 AND o.kind = 'issue'
                   AND o.number IS NOT NULL AND {LIVE}"
            ))?
            .query_row(params![repository.instance, repository.key], |row| {
                row.get(0)
            })?;
        Ok(count(live))
    }

    fn live_issues(&self, repository: &Origin) -> Result<Vec<LiveIssue>> {
        self.connection
            .prepare_cached(&format!(
                "SELECT o.key, o.number, o.updated_at FROM objects o
                 WHERE o.instance = ?1 AND o.repository = ?2 AND o.kind = 'issue'
                   AND o.number IS NOT NULL AND {LIVE}
                 ORDER BY o.number"
            ))?
            .query_map(params![repository.instance, repository.key], |row| {
                let origin = Origin {
                    instance: repository.instance.clone(),
                    kind: ObjectKind::Issue,
                    key: row.get(0)?,
                };
                Ok(LiveIssue {
                    origin,
                    number: count(row.get(1)?),
                    updated_at: row
                        .get::<_, Option<i64>>(2)?
                        .and_then(|second| Timestamp::from_second(second).ok()),
                })
            })?
            .collect()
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
}

/// Whether the object `o` is still its source's, as far as the state knows: it has no tombstone.
pub(super) const LIVE: &str = "NOT EXISTS (SELECT 1 FROM tombstones gone
     WHERE gone.instance = o.instance AND gone.kind = o.kind AND gone.key = o.key)";

#[cfg(test)]
mod tests {
    use strait_sdk::model::{Relation, RelationKind, Visibility};
    use strait_sdk::protocol::{CopyKey, IssueRelations, ReplicaKey, RepositoryPath};

    use super::*;
    use crate::store::sqlite::fixtures::*;
    use crate::store::{
        CopyRecord, DeletionStore, ObjectRecord, ObjectStore, Place, Queued, RepositoryStore, Uses,
    };

    const AT: Timestamp = Timestamp::UNIX_EPOCH;

    /// Acme's widgets, with the issues 1 to 3 by the keys `1` to `3`, each ada's, and bea's
    /// comment `11` on the first.
    fn widgets(dir: &tempfile::TempDir) -> Sqlite {
        let mut store = open(dir);
        let public = Visibility::Public;
        store
            .record_repository(&repository(), "acme/widgets", public, AT)
            .unwrap();
        for (key, number) in [("1", 1), ("2", 2), ("3", 3)] {
            record(
                &mut store,
                key,
                number,
                "f",
                &[(&actor(1, "ada"), "author")],
            );
        }
        let (on, bea) = (issue("1"), actor(2, "bea"));
        let record = ObjectRecord {
            origin: &comment(),
            repository: &repository(),
            number: Some(1),
            parent: Some(&on),
            tag: None,
            created_at: Some(AT),
            fingerprint: "c",
            actors: vec![(&bea, "author")],
        };
        store.record_object(&record, AT).unwrap();
        store
    }

    fn comment() -> Origin {
        Origin {
            instance: "github".into(),
            kind: ObjectKind::Comment,
            key: "11".into(),
        }
    }

    /// The issue `9`, number 7 of gadgets, which the state doesn't hold.
    fn moved() -> Tombstone {
        let place = Place {
            repository: Origin {
                key: "4343".into(),
                ..repository()
            },
            path: RepositoryPath {
                owner: "acme".into(),
                name: "gadgets".into(),
            },
            number: 7,
        };
        Tombstone::Moved(issue("9"), place)
    }

    /// Gives `main` its replica of widgets.
    fn replicated(store: &mut Sqlite) {
        let key = ReplicaKey {
            key: "17".into(),
            path: RepositoryPath {
                owner: "replicas".into(),
                name: "widgets".into(),
            },
        };
        let (of, on, public) = (repository(), destination(), Visibility::Public);
        store
            .record_replica(&of, &on, "home", &key, "widgets", public, false, AT)
            .unwrap();
    }

    /// Records a copy written from the source fingerprint `from`.
    fn copied(store: &mut Sqlite, of: &Origin, from: &str) {
        let replica = ReplicaKey {
            key: "17".into(),
            path: RepositoryPath {
                owner: "replicas".into(),
                name: "widgets".into(),
            },
        };
        let copy = CopyRecord {
            instance: "home",
            replica: &replica,
            copy: &CopyKey {
                key: format!("copy-{}", of.key),
                number: Some(1),
            },
            written_fingerprint: Some("w"),
            field_mask: "body".into(),
            source_fingerprint: from,
            rendering_version: 1,
            rejection_stub: false,
            uses: &Uses::default(),
        };
        store.record_copy(of, &destination(), &copy).unwrap();
    }

    fn queue(store: &Sqlite, kind: ObjectKind) -> Vec<Queued> {
        store.queue(&repository(), kind, &destination(), 1).unwrap()
    }

    #[test]
    fn a_tombstone_keeps_the_number_alone_and_leaves_the_counts() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = widgets(&dir);
        assert_eq!(store.tombstone(&issue("1")).unwrap(), None);
        let deleted = Tombstone::Deleted;
        assert!(store.record_tombstone(&issue("1"), &deleted, AT).unwrap());
        assert_eq!(store.tombstone(&issue("1")).unwrap(), Some(deleted.clone()));
        assert!(!store.record_tombstone(&issue("1"), &deleted, AT).unwrap());

        assert_eq!(store.live_issue_count(&repository()).unwrap(), 2);
        let live = store.live_issues(&repository()).unwrap();
        let live: Vec<_> = live
            .into_iter()
            .map(|live| (live.origin, live.number))
            .collect();
        assert_eq!(live, [(issue("2"), 2), (issue("3"), 3)]);
        let known = store.known("github").unwrap();
        let issues = known.iter().find(|known| known.kind == ObjectKind::Issue);
        assert_eq!(issues.unwrap().count, 2);
        // The issue credits ada no more, and nothing credits bea.
        assert_eq!(
            store.credited("github", 1).unwrap(),
            [issue("2"), issue("3")]
        );
        assert_eq!(store.credited("github", 2).unwrap(), []);
        // One the state doesn't hold is nothing to it.
        assert!(!store.record_tombstone(&issue("77"), &deleted, AT).unwrap());
        assert_eq!(store.tombstone(&issue("77")).unwrap(), None);
    }

    #[test]
    fn a_tombstones_copy_is_behind_until_its_stub_and_its_comments_copies_are_to_go() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = widgets(&dir);
        for key in ["1", "2", "3"] {
            copied(&mut store, &issue(key), "f");
        }
        copied(&mut store, &comment(), "c");
        assert_eq!(queue(&store, ObjectKind::Issue), []);
        let leaving = |store: &Sqlite| {
            let copies = store.withdrawn(&repository(), ObjectKind::Comment, &destination());
            let copies = copies.unwrap().into_iter().map(|withdrawn| withdrawn.copy);
            copies.collect::<Vec<_>>()
        };
        assert!(leaving(&store).is_empty());

        store
            .record_tombstone(&issue("1"), &Tombstone::Deleted, AT)
            .unwrap();
        let queued = queue(&store, ObjectKind::Issue);
        assert_eq!(queued.len(), 1);
        assert_eq!((queued[0].number, queued[0].gradual), (Some(1), false));
        copied(&mut store, &issue("1"), &queued[0].fingerprint);
        assert_eq!(queue(&store, ObjectKind::Issue), []);

        // With its issue's number, which GitLab finds it by (GL-27).
        let copy = CopyKey {
            key: "copy-11".into(),
            number: Some(1),
        };
        assert_eq!(leaving(&store), [copy]);
        assert_eq!(queue(&store, ObjectKind::Comment), []);
        store.forget_copy(&comment(), &destination()).unwrap();
        assert!(leaving(&store).is_empty());
        assert_eq!(
            queue(&store, ObjectKind::Comment),
            [],
            "never created again"
        );
    }

    #[test]
    fn an_issue_found_again_is_no_tombstone() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = widgets(&dir);
        store.record_tombstone(&issue("1"), &moved(), AT).unwrap();
        record(&mut store, "1", 1, "f", &[]);
        assert_eq!(store.tombstone(&issue("1")).unwrap(), None);
        assert_eq!(store.live_issues(&repository()).unwrap().len(), 3);
    }

    /// ST-6: to the second, whatever the source gives.
    #[test]
    fn an_issue_keeps_the_stamp_it_was_last_listed_with() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = widgets(&dir);
        let stamps = |store: &Sqlite| {
            let live = store.live_issues(&repository()).unwrap();
            live.into_iter()
                .map(|live| live.updated_at)
                .collect::<Vec<_>>()
        };
        assert_eq!(stamps(&store), [None; 3]);
        let first = Timestamp::new(1_780_000_000, 500_000_000).unwrap();
        let second = Timestamp::from_second(1_780_000_060).unwrap();
        store
            .record_stamps(&[(&issue("1"), first), (&issue("2"), first)])
            .unwrap();
        store
            .record_stamps(&[(&issue("2"), second), (&issue("77"), second)])
            .unwrap();
        let first = Timestamp::from_second(1_780_000_000).unwrap();
        assert_eq!(stamps(&store), [Some(first), Some(second), None]);
        // What records the issue otherwise leaves it.
        record(&mut store, "1", 1, "g", &[(&actor(1, "ada"), "author")]);
        assert_eq!(stamps(&store)[0], Some(first));
    }

    /// ST-6: the successor is where the state last knows it, under its repository's name now.
    #[test]
    fn a_transferred_issue_names_its_successor_where_it_is_now() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = widgets(&dir);
        store.record_tombstone(&issue("1"), &moved(), AT).unwrap();
        assert_eq!(store.tombstone(&issue("1")).unwrap(), Some(moved()));

        let Tombstone::Moved(_, mut place) = moved() else {
            unreachable!()
        };
        let public = Visibility::Public;
        store
            .record_repository(&place.repository, "acme/gizmos", public, AT)
            .unwrap();
        place.path.name = "gizmos".into();
        let renamed = Tombstone::Moved(issue("9"), place);
        assert_eq!(store.tombstone(&issue("1")).unwrap(), Some(renamed));
    }

    /// ENG-21: those another issue is read with name the successor, and one that either is read
    /// with does until the sync that read it reads the successor, whatever another sync read.
    #[test]
    fn a_deleted_issues_relations_go_and_the_others_name_a_transferred_ones_successor() {
        let relation = |kind, from: &str, to: &str| Relation::between(kind, issue(from), issue(to));
        let named = [
            relation(RelationKind::Blocks, "9", "2"),
            relation(RelationKind::Parent, "2", "9"),
        ];
        let either = relation(RelationKind::RelatesTo, "3", "9");
        for (tombstone, successor_held, left) in [
            (Tombstone::Deleted, false, vec![]),
            (
                moved(),
                false,
                [&named[..], std::slice::from_ref(&either)].concat(),
            ),
            (moved(), true, named.to_vec()),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut store = widgets(&dir);
            // `main` has a replica of its repository, and `other` reads none of it.
            replicated(&mut store);
            if successor_held {
                record(&mut store, "9", 9, "f", &[]);
            }
            for (of, held) in [
                (
                    "2",
                    vec![
                        relation(RelationKind::Parent, "2", "1"),
                        relation(RelationKind::Blocks, "1", "2"),
                    ],
                ),
                // Its own: its successor is read with those it still has.
                (
                    "1",
                    vec![
                        relation(RelationKind::Blocks, "3", "1"),
                        relation(RelationKind::Parent, "1", "3"),
                    ],
                ),
                ("3", vec![relation(RelationKind::RelatesTo, "3", "1")]),
            ] {
                let read = IssueRelations {
                    issue: issue(of),
                    relations: held,
                    ends: Vec::new(),
                };
                for sync in ["main", "other"] {
                    store.record_relations(sync, &read).unwrap();
                }
            }
            store.record_tombstone(&issue("1"), &tombstone, AT).unwrap();
            let shown = |of| store.relations_shown("main", &issue(of)).unwrap();
            assert_eq!(shown("1"), []);
            assert_eq!(shown("9"), left);
            assert_eq!(shown("3").len(), left.len().saturating_sub(named.len()));
            let others = store.relations_shown("other", &issue("3")).unwrap();
            let kept = (tombstone != Tombstone::Deleted).then_some(either.clone());
            assert_eq!(others, Vec::from_iter(kept));
        }
    }
}
