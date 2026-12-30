// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Whether the milestones' copies are closed, in `copies` (GL-37).

use rusqlite::params;
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::CopyKey;

use super::Sqlite;
use super::references::CURRENT;
use crate::store::{DestinationId, MilestoneStore, Result, UnknownMilestone};

impl MilestoneStore for Sqlite {
    fn unknown_milestones(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<Vec<UnknownMilestone>> {
        self.connection
            .prepare_cached(
                "SELECT o.key, o.fingerprint, c.copy_key FROM objects o JOIN copies c
                   ON c.instance = o.instance AND c.kind = o.kind AND c.key = o.key
                 WHERE o.instance = ?1 AND o.repository = ?2 AND o.kind = 'milestone'
                   AND c.sync = ?3 AND c.destination = ?4 AND c.closed IS NULL
                   AND o.fingerprint IS NOT NULL AND NOT o.withdrawn
                 ORDER BY o.number",
            )?
            .query_map(
                params![
                    repository.instance,
                    repository.key,
                    destination.sync,
                    destination.destination
                ],
                |row| {
                    Ok(UnknownMilestone {
                        origin: Origin {
                            instance: repository.instance.clone(),
                            kind: ObjectKind::Milestone,
                            key: row.get(0)?,
                        },
                        fingerprint: row.get(1)?,
                        copy: CopyKey {
                            key: row.get(2)?,
                            number: None,
                        },
                    })
                },
            )?
            .collect()
    }

    fn record_closed(
        &mut self,
        milestone: &Origin,
        destination: &DestinationId,
        closed: bool,
    ) -> Result<()> {
        self.connection.execute(
            "UPDATE copies SET closed = ?5
             WHERE instance = ?1 AND kind = 'milestone' AND key = ?2 AND sync = ?3
               AND destination = ?4",
            params![
                milestone.instance,
                milestone.key,
                destination.sync,
                destination.destination,
                closed
            ],
        )?;
        Ok(())
    }

    fn requeue_milestone(&mut self, milestone: &Origin, destination: &DestinationId) -> Result<()> {
        self.connection.execute(
            "UPDATE copies SET source_fingerprint = NULL, written_fingerprint = NULL
             WHERE instance = ?1 AND kind = 'milestone' AND key = ?2 AND sync = ?3
               AND destination = ?4",
            params![
                milestone.instance,
                milestone.key,
                destination.sync,
                destination.destination
            ],
        )?;
        Ok(())
    }

    fn issues_awaiting(
        &self,
        milestone: &Origin,
        destination: &DestinationId,
    ) -> Result<Vec<(Origin, Option<u64>)>> {
        self.connection
            .prepare_cached(&format!(
                "SELECT DISTINCT o.instance, o.key, o.number
                   FROM render_dependencies d JOIN objects o
                     ON o.instance = d.instance AND o.kind = d.kind AND o.key = d.key
                  WHERE o.fingerprint IS NOT NULL AND NOT o.withdrawn
                    AND d.target IN ('milestone', 'open_milestone')
                    AND d.target_instance = ?1 AND d.target_key = ?2
                    AND d.sync = ?3 AND d.destination = ?4 AND d.kind = 'issue'
                    AND d.seen IS NOT {CURRENT}
                    AND NOT EXISTS (
                        SELECT 1 FROM rejections r
                         WHERE r.instance = d.instance AND r.kind = d.kind AND r.key = d.key
                           AND r.sync = d.sync AND r.destination = d.destination)
                    AND NOT EXISTS (
                        SELECT 1 FROM issue_gaps g
                         WHERE g.instance = d.instance AND g.issue = d.key
                           AND g.sync = d.sync AND g.destination = d.destination
                           AND g.deleted)
                  ORDER BY o.number, o.key"
            ))?
            .query_map(
                params![
                    milestone.instance,
                    milestone.key,
                    destination.sync,
                    destination.destination
                ],
                |row| {
                    let origin = Origin {
                        instance: row.get(0)?,
                        kind: ObjectKind::Issue,
                        key: row.get(1)?,
                    };
                    let number: Option<i64> = row.get(2)?;
                    Ok((origin, number.map(i64::cast_unsigned)))
                },
            )?
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use strait_sdk::protocol::{ReplicaKey, RepositoryPath};

    use super::*;
    use crate::store::sqlite::fixtures::*;
    use crate::store::{
        CopyRecord, DeletionStore, Dependency, ObjectRecord, ObjectStore, ReferenceStore, Uses,
        Work,
    };

    fn milestone() -> Origin {
        Origin {
            kind: ObjectKind::Milestone,
            ..issue("70")
        }
    }

    fn known(store: &mut Sqlite) {
        store
            .record_object(
                &ObjectRecord {
                    origin: &milestone(),
                    repository: &repository(),
                    number: Some(1),
                    parent: None,
                    tag: None,
                    created_at: None,
                    fingerprint: "f",
                    actors: Vec::new(),
                },
                Timestamp::UNIX_EPOCH,
            )
            .unwrap();
    }

    /// Records the copy `key` of `of`, closed or not, rendered from what `uses` holds.
    fn copied(store: &mut Sqlite, of: &Origin, key: &str, closed: Option<bool>, uses: &Uses) {
        let replica = ReplicaKey {
            key: "17".into(),
            path: RepositoryPath {
                owner: "replicas".into(),
                name: "widgets".into(),
            },
        };
        let record = CopyRecord {
            instance: "home",
            replica: &replica,
            copy: &CopyKey {
                key: key.into(),
                number: None,
            },
            written_fingerprint: Some("w"),
            field_mask: "title".into(),
            source_fingerprint: "f",
            rendering_version: 1,
            rejection_stub: false,
            header_alone: false,
            closed,
            uses,
        };
        store.record_copy(of, &destination(), &record).unwrap();
    }

    fn uses(store: &Sqlite, dependency: Dependency) -> Uses {
        let current = store.current(&dependency, &issue("1"), &destination());
        Uses {
            dependencies: [(dependency, current.unwrap())].into(),
            ..Uses::default()
        }
    }

    fn awaits(store: &Sqlite) -> bool {
        let awaiting = store.issues_awaiting(&milestone(), &destination());
        let awaiting = awaiting.unwrap();
        assert!(awaiting.is_empty() || awaiting == [(issue("1"), Some(1))]);
        !awaiting.is_empty()
    }

    fn unknown(store: &Sqlite) -> Vec<UnknownMilestone> {
        let unknown = store.unknown_milestones(&repository(), &destination());
        unknown.unwrap()
    }

    #[test]
    fn a_milestone_is_unknown_until_its_copy_is_written_or_read() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        known(&mut store);
        assert!(unknown(&store).is_empty(), "it has no copy");
        copied(&mut store, &milestone(), "9", None, &Uses::default());
        let copy = CopyKey {
            key: "9".into(),
            number: None,
        };
        assert_eq!(
            unknown(&store),
            [UnknownMilestone {
                origin: milestone(),
                fingerprint: "f".into(),
                copy,
            }]
        );
        store
            .record_closed(&milestone(), &destination(), true)
            .unwrap();
        assert!(unknown(&store).is_empty());
        let copy = store.copy(&milestone(), &destination()).unwrap().unwrap();
        assert_eq!(copy.closed, Some(true));

        copied(&mut store, &milestone(), "9", None, &Uses::default());
        store.withdraw(&milestone()).unwrap();
        assert!(unknown(&store).is_empty(), "the source has it no more");
    }

    #[test]
    fn a_milestone_found_deleted_there_is_queued_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        known(&mut store);
        copied(&mut store, &milestone(), "9", Some(true), &Uses::default());
        let queue = |store: &Sqlite| {
            let kind = ObjectKind::Milestone;
            store
                .queue(&repository(), kind, &destination(), 1)
                .unwrap()
                .into_iter()
                .map(|queued| queued.work)
                .collect::<Vec<_>>()
        };
        assert!(queue(&store).is_empty());
        store
            .requeue_milestone(&milestone(), &destination())
            .unwrap();
        assert_eq!(queue(&store), [Work::Changes]);
    }

    /// What an issue on whose fields line it is waits for: the milestone open, by whichever copy,
    /// and nothing else that becomes of it.
    #[test]
    fn a_milestone_awaits_the_issues_that_named_it_once_it_is_open() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        known(&mut store);
        record(&mut store, "1", 1, "f", &[]);
        copied(&mut store, &milestone(), "9", Some(true), &Uses::default());
        let on = || Dependency::OpenMilestone {
            origin: milestone(),
        };
        let named = uses(&store, on());
        copied(&mut store, &issue("1"), "31", None, &named);
        assert!(!awaits(&store));
        for (key, closed) in [("9", None), ("10", Some(true))] {
            copied(&mut store, &milestone(), key, closed, &Uses::default());
            assert!(!awaits(&store), "{closed:?}");
        }
        copied(
            &mut store,
            &milestone(),
            "10",
            Some(false),
            &Uses::default(),
        );
        assert!(awaits(&store));
        let native = uses(
            &store,
            Dependency::Copy {
                origin: milestone(),
            },
        );
        copied(&mut store, &issue("1"), "31", None, &native);
        assert!(!awaits(&store));

        // In it, the issue is no business of its closing, unless its copy is another.
        copied(&mut store, &milestone(), "10", Some(true), &Uses::default());
        assert!(!awaits(&store));
        copied(
            &mut store,
            &milestone(),
            "11",
            Some(false),
            &Uses::default(),
        );
        assert!(awaits(&store));
    }

    /// An issue nothing renders again holds no milestone open.
    #[test]
    fn a_milestone_awaits_no_issue_the_source_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        known(&mut store);
        record(&mut store, "1", 1, "f", &[]);
        copied(&mut store, &milestone(), "9", Some(true), &Uses::default());
        let named = uses(
            &store,
            Dependency::OpenMilestone {
                origin: milestone(),
            },
        );
        copied(&mut store, &issue("1"), "31", None, &named);
        copied(&mut store, &milestone(), "9", Some(false), &Uses::default());
        assert!(awaits(&store));
        store.withdraw(&issue("1")).unwrap();
        assert!(!awaits(&store));
    }
}
