// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `issue_gaps` (ENG-81, ENG-92).

use rusqlite::params;
use strait_sdk::model::Origin;

use super::{Sqlite, count, stored};
use crate::store::{DestinationId, Gap, GapStore, Result};

impl GapStore for Sqlite {
    fn leave_gap(&mut self, issue: &Origin, destination: &DestinationId, gap: Gap) -> Result<()> {
        self.connection.execute(
            "INSERT INTO issue_gaps (instance, issue, sync, destination, deleted)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (instance, issue, sync, destination)
             DO UPDATE SET deleted = excluded.deleted",
            params![
                issue.instance,
                issue.key,
                destination.sync,
                destination.destination,
                gap == Gap::Deleted
            ],
        )?;
        Ok(())
    }

    fn requeue_found(&mut self, issue: &Origin) -> Result<()> {
        self.connection.execute(
            "UPDATE issue_gaps SET deleted = 0 WHERE instance = ?1 AND issue = ?2 AND deleted",
            params![issue.instance, issue.key],
        )?;
        Ok(())
    }

    fn requeue_deleted(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        above: u64,
    ) -> Result<()> {
        self.connection.execute(
            "DELETE FROM issue_gaps
             WHERE instance = ?1 AND sync = ?3 AND destination = ?4 AND deleted
               AND issue IN (SELECT key FROM objects
                              WHERE instance = ?1 AND kind = 'issue' AND repository = ?2
                                AND number > ?5)",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                stored(above)
            ],
        )?;
        Ok(())
    }

    fn highest_copied(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<Option<u64>> {
        let highest: Option<i64> = self.connection.query_row(
            "SELECT max(o.number) FROM objects o JOIN copies c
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

    fn copy_holds(
        &self,
        repository: &Origin,
        destination: &DestinationId,
        number: u64,
    ) -> Result<bool> {
        self.connection.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM objects o JOIN copies c
                   ON c.instance = o.instance AND c.kind = o.kind AND c.key = o.key
                 WHERE o.instance = ?1 AND o.repository = ?2 AND o.kind = 'issue'
                   AND c.sync = ?3 AND c.destination = ?4 AND c.copy_number = ?5)",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                stored(number)
            ],
            |row| row.get(0),
        )
    }
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use strait_sdk::model::ObjectKind;
    use strait_sdk::protocol::{CopyKey, ReplicaKey, RepositoryPath};

    use super::*;
    use crate::store::sqlite::fixtures::*;
    use crate::store::{CopyRecord, ObjectRecord, ObjectStore, OrphanStore, Queued};

    fn comment_on(store: &mut Sqlite, key: &str, issue: &Origin, number: u64) {
        let origin = Origin {
            instance: "github".into(),
            kind: ObjectKind::Comment,
            key: key.into(),
        };
        let record = ObjectRecord {
            origin: &origin,
            repository: &repository(),
            number: Some(number),
            parent: Some(issue),
            tag: None,
            created_at: Some(Timestamp::UNIX_EPOCH),
            fingerprint: "c",
            actors: Vec::new(),
        };
        store.record_object(&record, Timestamp::UNIX_EPOCH).unwrap();
    }

    fn copied(store: &mut Sqlite, key: &str, number: u64) {
        let replica = ReplicaKey {
            key: "17".into(),
            path: RepositoryPath {
                owner: "replicas".into(),
                name: "widgets".into(),
            },
        };
        let copy = CopyKey {
            key: format!("30{key}"),
            number: Some(number),
        };
        let record = CopyRecord {
            instance: "home",
            replica: &replica,
            copy: &copy,
            written_fingerprint: Some("w"),
            field_mask: "title".into(),
            source_fingerprint: "f",
            rendering_version: 1,
            rejection_stub: false,
            header_alone: false,
            closed: None,
            uses: &crate::store::Uses::default(),
        };
        store
            .record_copy(&issue(key), &destination(), &record)
            .unwrap();
    }

    /// The queued objects of `kind`, each with whether it left a gap.
    fn queued(store: &Sqlite, kind: ObjectKind, on: &DestinationId) -> Vec<(String, bool)> {
        let queue = store.queue(&repository(), kind, on, 1).unwrap();
        let key = |queued: Queued| (queued.origin.key, queued.gap);
        queue.into_iter().map(key).collect()
    }

    fn elsewhere() -> DestinationId {
        DestinationId {
            sync: "main".into(),
            destination: "elsewhere".into(),
        }
    }

    #[test]
    fn a_deleted_issue_leaves_the_queue_of_its_destination_alone_until_it_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        record(&mut store, "1", 1, "f", &[]);
        record(&mut store, "2", 2, "f", &[]);
        comment_on(&mut store, "71", &issue("1"), 1);
        store
            .leave_gap(&issue("1"), &destination(), Gap::Deleted)
            .unwrap();

        let (issues, comments) = (ObjectKind::Issue, ObjectKind::Comment);
        assert_eq!(
            queued(&store, issues, &destination()),
            [("2".into(), false)]
        );
        assert_eq!(queued(&store, comments, &destination()), []);
        assert_eq!(queued(&store, issues, &elsewhere()).len(), 2);
        assert_eq!(queued(&store, comments, &elsewhere()).len(), 1);

        store.requeue_found(&issue("1")).unwrap();
        assert_eq!(
            queued(&store, issues, &destination()),
            [("1".into(), true), ("2".into(), false)]
        );
        assert_eq!(queued(&store, comments, &destination()).len(), 1);
    }

    #[test]
    fn a_refused_issue_stays_queued_as_a_gap_until_it_has_a_copy() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        record(&mut store, "1", 1, "f", &[]);
        store
            .leave_gap(&issue("1"), &destination(), Gap::Refused)
            .unwrap();
        let issues = ObjectKind::Issue;
        assert_eq!(queued(&store, issues, &destination()), [("1".into(), true)]);
        assert_eq!(queued(&store, issues, &elsewhere()), [("1".into(), false)]);

        copied(&mut store, "1", 1);
        store.forget_copy(&issue("1"), &destination()).unwrap();
        assert_eq!(
            queued(&store, issues, &destination()),
            [("1".into(), false)],
            "its copy closed the gap"
        );
    }

    #[test]
    fn only_the_gaps_no_later_copy_follows_are_queued_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        for (key, number) in [("1", 1), ("2", 2), ("3", 3)] {
            record(&mut store, key, number, "f", &[]);
        }
        for key in ["1", "3"] {
            store
                .leave_gap(&issue(key), &destination(), Gap::Deleted)
                .unwrap();
        }
        assert_eq!(
            store.highest_copied(&repository(), &destination()).unwrap(),
            None
        );
        // Its copy took another number: a native issue held 2.
        copied(&mut store, "2", 5);
        let highest = store.highest_copied(&repository(), &destination()).unwrap();
        assert_eq!(highest, Some(2));
        let holds = |number| {
            store
                .copy_holds(&repository(), &destination(), number)
                .unwrap()
        };
        assert_eq!((holds(5), holds(2)), (true, false));

        store
            .requeue_deleted(&repository(), &destination(), 2)
            .unwrap();
        assert_eq!(
            queued(&store, ObjectKind::Issue, &destination()),
            [("3".into(), false)]
        );
    }

    #[test]
    fn a_forgotten_replica_leaves_no_gap() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        record(&mut store, "1", 1, "f", &[]);
        for on in [destination(), elsewhere()] {
            store.leave_gap(&issue("1"), &on, Gap::Deleted).unwrap();
        }
        store.forget_replica(&repository(), &destination()).unwrap();
        let left: i64 = store
            .connection
            .query_row("SELECT count(*) FROM issue_gaps", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            left, 0,
            "with no replica left, nothing of the repository stays"
        );
    }
}
