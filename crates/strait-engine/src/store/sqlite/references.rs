// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `render_dependencies` and `repository_names` (ST-10, ENG-54).

use rusqlite::{OptionalExtension, Transaction, params};
use strait_sdk::model::{ObjectKind, Origin};

use super::{Sqlite, stored};
use crate::address::Repository;
use crate::store::{Dependency, DestinationId, ReferenceStore, Result, Uses};

/// What the dependency `d` comes to now: `d` is a row of `render_dependencies`, or one of its
/// shape. A `target` that is none of the first seven is an object's kind. A tag's is its
/// repository's key and its name, with a space between. An attachment's copy is the one the
/// object itself holds, or its repository. The copy of an object withdrawn since is as good as
/// gone: it is to be removed, or kept for native objects alone.
pub(super) const CURRENT: &str = "
    CASE d.target
    WHEN 'name' THEN
        (SELECT o.key || ' ' || o.name FROM repository_names n JOIN objects o
            ON o.instance = n.instance AND o.kind = 'repository' AND o.key = n.repository
          WHERE n.instance = d.target_instance AND n.name = d.target_key)
    WHEN 'path' THEN
        (SELECT r.copy_owner || '/' || r.copy_name FROM copies r
          WHERE r.instance = d.target_instance AND r.kind = 'repository'
            AND r.key = d.target_key AND r.sync = d.sync AND r.destination = d.destination)
    WHEN 'number' THEN
        (SELECT o.key FROM objects o
          WHERE o.instance = d.target_instance AND o.repository = d.target_key
            AND o.kind = 'issue' AND o.number = d.number LIMIT 1)
    WHEN 'place' THEN
        (SELECT p.name || '#' || p.number FROM issue_places p
          WHERE p.instance = d.target_instance AND p.issue = d.target_key)
    WHEN 'tag' THEN
        (SELECT t.copy_key FROM objects o JOIN copies t
            ON t.instance = o.instance AND t.kind = o.kind AND t.key = o.key AND t.tag = o.tag
           AND t.sync = d.sync AND t.destination = d.destination
          WHERE o.instance = d.target_instance AND o.kind = 'release' AND NOT o.withdrawn
            AND o.repository = substr(d.target_key, 1, instr(d.target_key, ' ') - 1)
            AND o.tag = substr(d.target_key, instr(d.target_key, ' ') + 1) LIMIT 1)
    WHEN 'open_milestone' THEN
        (SELECT CASE t.closed WHEN 0 THEN t.copy_key ELSE 'closed' END FROM copies t
          WHERE t.instance = d.target_instance AND t.kind = 'milestone' AND t.key = d.target_key
            AND t.sync = d.sync AND t.destination = d.destination
            AND NOT EXISTS (SELECT 1 FROM objects w
                             WHERE w.instance = t.instance AND w.kind = t.kind
                               AND w.key = t.key AND w.withdrawn))
    WHEN 'attachment' THEN
        (SELECT a.url FROM attachment_copies a
          WHERE a.instance = d.target_instance AND a.key = d.target_key
            AND a.sync = d.sync AND a.destination = d.destination
            AND ((a.holder_kind = d.kind AND a.holder = d.key)
                 OR (a.holder_kind = 'repository'
                     AND a.holder = (SELECT o.repository FROM objects o
                                      WHERE o.instance = d.instance AND o.kind = d.kind
                                        AND o.key = d.key))) LIMIT 1)
    ELSE coalesce(
        (SELECT 'moved' FROM tombstones m
          WHERE m.instance = d.target_instance AND m.kind = d.target AND m.key = d.target_key
            AND m.successor IS NOT NULL),
        (SELECT CASE t.kind WHEN 'issue' THEN CAST(t.copy_number AS TEXT) ELSE t.copy_key END
           FROM copies t
          WHERE t.instance = d.target_instance AND t.kind = d.target AND t.key = d.target_key
            AND t.sync = d.sync AND t.destination = d.destination
            AND NOT EXISTS (SELECT 1 FROM objects w
                             WHERE w.instance = t.instance AND w.kind = t.kind
                               AND w.key = t.key AND w.withdrawn)),
        (SELECT 'deleted' FROM tombstones m
          WHERE m.instance = d.target_instance AND m.kind = d.target AND m.key = d.target_key))
    END";

/// A dependency as `render_dependencies` holds it: its target, the target's instance and key,
/// and the number, 0 for a target without one.
fn row(dependency: &Dependency) -> (&'static str, &str, String, i64) {
    match dependency {
        Dependency::Repository { instance, name } => {
            ("name", instance, name.to_ascii_lowercase(), 0)
        }
        Dependency::Path { repository } => {
            ("path", &repository.instance, repository.key.clone(), 0)
        }
        Dependency::Number { repository, number } => (
            "number",
            &repository.instance,
            repository.key.clone(),
            stored(*number),
        ),
        Dependency::Release { repository, tag } => (
            "tag",
            &repository.instance,
            format!("{} {tag}", repository.key),
            0,
        ),
        Dependency::OpenMilestone { origin } => {
            ("open_milestone", &origin.instance, origin.key.clone(), 0)
        }
        Dependency::Place { issue } => ("place", &issue.instance, issue.key.clone(), 0),
        Dependency::Attachment { origin } | Dependency::Copy { origin } => (
            origin.kind.as_str(),
            &origin.instance,
            origin.key.clone(),
            0,
        ),
    }
}

/// Replaces what the state records that the last rendering of a copy used.
pub(super) fn replace(
    transaction: &Transaction<'_>,
    origin: &Origin,
    destination: &DestinationId,
    uses: &Uses,
) -> Result<()> {
    let kind = origin.kind.as_str();
    transaction.execute(
        "DELETE FROM render_dependencies
         WHERE instance = ?1 AND kind = ?2 AND key = ?3 AND sync = ?4 AND destination = ?5",
        params![
            origin.instance,
            kind,
            origin.key,
            destination.sync,
            destination.destination
        ],
    )?;
    let mut insert = transaction.prepare_cached(
        "INSERT OR IGNORE INTO render_dependencies (instance, kind, key, sync, destination,
                                                    target, target_instance, target_key,
                                                    number, seen)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )?;
    for (dependency, seen) in &uses.dependencies {
        let (target, target_instance, target_key, number) = row(dependency);
        insert.execute(params![
            origin.instance,
            kind,
            origin.key,
            destination.sync,
            destination.destination,
            target,
            target_instance,
            target_key,
            number,
            seen
        ])?;
    }
    Ok(())
}

impl ReferenceStore for Sqlite {
    fn current(
        &self,
        dependency: &Dependency,
        object: &Origin,
        destination: &DestinationId,
    ) -> Result<Option<String>> {
        let (target, target_instance, target_key, number) = row(dependency);
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT {CURRENT}
             FROM (SELECT ?1 AS target, ?2 AS target_instance, ?3 AS target_key, ?4 AS number,
                          ?5 AS sync, ?6 AS destination, ?7 AS instance, ?8 AS kind,
                          ?9 AS key) d"
        ))?;
        statement.query_row(
            params![
                target,
                target_instance,
                target_key,
                number,
                destination.sync,
                destination.destination,
                object.instance,
                object.kind.as_str(),
                object.key
            ],
            |row| row.get(0),
        )
    }

    fn repository_named(&self, instance: &str, name: &str) -> Result<Option<Repository>> {
        self.connection
            .query_row(
                "SELECT o.key, o.name FROM repository_names n JOIN objects o
                   ON o.instance = n.instance AND o.kind = 'repository' AND o.key = n.repository
                 WHERE n.instance = ?1 AND n.name = lower(?2)",
                params![instance, name],
                |row| {
                    Ok(Repository {
                        origin: Origin {
                            instance: instance.to_string(),
                            kind: ObjectKind::Repository,
                            key: row.get(0)?,
                        },
                        name: row.get(1)?,
                    })
                },
            )
            .optional()
    }

    fn issue_numbered(&self, repository: &Origin, number: u64) -> Result<Option<Origin>> {
        self.connection
            .query_row(
                "SELECT key FROM objects
                  WHERE instance = ?1 AND repository = ?2 AND kind = 'issue' AND number = ?3
                  LIMIT 1",
                params![repository.instance, repository.key, stored(number)],
                |row| {
                    Ok(Origin {
                        instance: repository.instance.clone(),
                        kind: ObjectKind::Issue,
                        key: row.get(0)?,
                    })
                },
            )
            .optional()
    }
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use strait_sdk::model::Visibility;
    use strait_sdk::protocol::{CopyKey, ReplicaKey, RepositoryPath};

    use super::*;
    use crate::store::sqlite::fixtures::*;
    use crate::store::{
        CopyRecord, ObjectStore, OrphanStore, Queued, RepositoryStore, Tombstone, TombstoneStore,
        Work,
    };

    fn origin(kind: ObjectKind, key: &str) -> Origin {
        Origin {
            instance: "github".into(),
            kind,
            key: key.into(),
        }
    }

    fn named(store: &mut Sqlite, key: &str, name: &str) {
        let repository = origin(ObjectKind::Repository, key);
        store
            .record_repository(&repository, name, Visibility::Public, Timestamp::UNIX_EPOCH)
            .unwrap();
    }

    /// Records a copy of `of` as number `number`, rendered from what `uses` holds.
    fn copied(store: &mut Sqlite, of: &Origin, number: u64, uses: &Uses) {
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
                key: format!("copy-{number}"),
                number: (of.kind == ObjectKind::Issue).then_some(number),
            },
            written_fingerprint: Some("w"),
            field_mask: "body".into(),
            source_fingerprint: "f",
            rendering_version: 1,
            rejection_stub: false,
            header_alone: false,
            closed: None,
            uses,
        };
        store.record_copy(of, &destination(), &record).unwrap();
    }

    /// What a rendering that uses each of `dependencies` now records.
    fn uses(store: &Sqlite, dependencies: &[Dependency]) -> Uses {
        Uses {
            dependencies: dependencies
                .iter()
                .map(|used| {
                    let current = store.current(used, &issue("900001"), &destination());
                    (used.clone(), current.unwrap())
                })
                .collect(),
            ..Uses::default()
        }
    }

    fn queue(store: &Sqlite) -> Vec<Queued> {
        store
            .queue(&repository(), ObjectKind::Issue, &destination(), 1)
            .unwrap()
    }

    /// The issues whose rendering is behind, and nothing else of them.
    fn stale(store: &Sqlite) -> Vec<u64> {
        let queue = queue(store).into_iter();
        let stale: Vec<u64> = queue
            .filter(|queued| queued.work == Work::Gradual)
            .map(|queued| queued.number.unwrap())
            .collect();
        assert_eq!(
            store.has_gradual(&repository(), &destination(), 1).unwrap(),
            !stale.is_empty()
        );
        stale
    }

    /// Issues 1 and 2 of `acme/widgets`, the first with a copy that used `dependency`.
    fn referrer(store: &mut Sqlite, dependency: Dependency) {
        named(store, "4242", "acme/widgets");
        record(store, "900001", 1, "f", &[]);
        let used = uses(store, &[dependency]);
        copied(store, &issue("900001"), 1, &used);
        assert!(stale(store).is_empty());
    }

    #[test]
    fn a_copy_that_appears_changes_number_or_goes_leaves_its_referrer_behind() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let target = issue("900002");
        let on = Dependency::Copy {
            origin: target.clone(),
        };
        referrer(&mut store, on.clone());
        record(&mut store, "900002", 2, "f", &[]);

        copied(&mut store, &target, 2, &Uses::default());
        assert_eq!(stale(&store), [1]);
        let again = uses(&store, std::slice::from_ref(&on));
        copied(&mut store, &issue("900001"), 1, &again);
        assert!(stale(&store).is_empty());

        copied(&mut store, &target, 7, &Uses::default());
        assert_eq!(stale(&store), [1]);
        let again = uses(&store, &[on]);
        copied(&mut store, &issue("900001"), 1, &again);

        store.forget_copy(&target, &destination()).unwrap();
        assert_eq!(stale(&store), [1]);
    }

    #[test]
    fn another_key_at_the_same_number_changes_no_reference() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let target = issue("900002");
        copied(&mut store, &target, 2, &Uses::default());
        referrer(&mut store, Dependency::Copy { origin: target });
        store
            .connection
            .execute(
                "UPDATE copies SET copy_key = 'other' WHERE key = '900002'",
                [],
            )
            .unwrap();
        assert!(stale(&store).is_empty());
    }

    #[test]
    fn a_label_s_copy_appearing_leaves_the_issues_that_use_it_behind() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let label = origin(ObjectKind::Label, "55");
        referrer(
            &mut store,
            Dependency::Copy {
                origin: label.clone(),
            },
        );
        copied(&mut store, &label, 3, &Uses::default());
        assert_eq!(stale(&store), [1]);
    }

    #[test]
    fn an_issue_deleted_at_the_source_before_any_copy_leaves_its_referrer_behind() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let target = issue("900002");
        referrer(
            &mut store,
            Dependency::Copy {
                origin: target.clone(),
            },
        );
        record(&mut store, "900002", 2, "f", &[]);
        assert!(stale(&store).is_empty());
        store
            .record_tombstone(&target, &Tombstone::Deleted, Timestamp::UNIX_EPOCH)
            .unwrap();
        assert_eq!(stale(&store), [1]);
    }

    #[test]
    fn an_issue_appearing_at_a_recorded_number_leaves_its_referrer_behind() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let on = |number| Dependency::Number {
            repository: repository(),
            number,
        };
        referrer(&mut store, on(5));
        record(&mut store, "900004", 4, "f", &[]);
        assert!(stale(&store).is_empty());
        record(&mut store, "900005", 5, "f", &[]);
        assert_eq!(stale(&store), [1]);
        assert_eq!(
            store.issue_numbered(&repository(), 5).unwrap(),
            Some(issue("900005"))
        );
        assert_eq!(store.issue_numbered(&repository(), 6).unwrap(), None);
    }

    #[test]
    fn a_replica_s_new_path_leaves_the_copies_that_used_it_behind() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let path = |name: &str| RepositoryPath {
            owner: "replicas".into(),
            name: name.into(),
        };
        let gadgets = origin(ObjectKind::Repository, "77");
        referrer(
            &mut store,
            Dependency::Path {
                repository: gadgets.clone(),
            },
        );
        let key = ReplicaKey {
            key: "18".into(),
            path: path("gadgets"),
        };
        let (named_for, private) = ("gadgets", Visibility::Private);
        let since = Timestamp::UNIX_EPOCH;
        store
            .record_replica(
                &gadgets,
                &destination(),
                "home",
                &key,
                named_for,
                private,
                true,
                since,
            )
            .unwrap();
        assert_eq!(stale(&store), [1]);
        let again = uses(
            &store,
            &[Dependency::Path {
                repository: gadgets.clone(),
            }],
        );
        copied(&mut store, &issue("900001"), 1, &again);
        assert!(stale(&store).is_empty());
        store
            .set_path(&gadgets, &destination(), &path("gizmos"), "gizmos")
            .unwrap();
        assert_eq!(stale(&store), [1]);
    }

    #[test]
    fn a_name_leads_to_the_repository_that_has_it_then_to_the_last_that_had_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let on = |name: &str| Dependency::Repository {
            instance: "github".into(),
            name: name.into(),
        };
        let leads_to = |store: &Sqlite, name: &str| {
            let found = store.repository_named("github", name).unwrap();
            found.map(|found| (found.origin.key, found.name))
        };
        referrer(&mut store, on("acme/Gadgets"));
        assert_eq!(leads_to(&store, "acme/gadgets"), None);

        named(&mut store, "77", "acme/gadgets");
        assert_eq!(stale(&store), [1]);
        assert_eq!(
            leads_to(&store, "Acme/gadgets"),
            Some(("77".into(), "acme/gadgets".into()))
        );
        let again = uses(&store, &[on("acme/Gadgets")]);
        copied(&mut store, &issue("900001"), 1, &again);
        assert!(stale(&store).is_empty());

        // Renamed: the forge redirects its old name, and a link form takes the new one.
        named(&mut store, "77", "acme/gizmos");
        assert_eq!(stale(&store), [1]);
        assert_eq!(
            leads_to(&store, "acme/gadgets"),
            Some(("77".into(), "acme/gizmos".into()))
        );
        // Until another repository takes the name.
        named(&mut store, "88", "acme/gadgets");
        assert_eq!(leads_to(&store, "acme/gadgets").unwrap().0, "88");
        assert_eq!(leads_to(&store, "acme/gizmos").unwrap().0, "77");
    }

    #[test]
    fn a_renamed_source_leaves_the_copies_that_hold_its_name_behind() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        named(&mut store, "4242", "acme/widgets");
        record(&mut store, "900001", 1, "f", &[]);
        record(&mut store, "900002", 2, "f", &[]);
        let holds = Uses {
            source_name: Some("acme/widgets".into()),
            ..Uses::default()
        };
        copied(&mut store, &issue("900001"), 1, &holds);
        copied(&mut store, &issue("900002"), 2, &Uses::default());
        assert!(stale(&store).is_empty());
        named(&mut store, "4242", "acme/gizmos");
        assert_eq!(stale(&store), [1]);
    }

    /// ENG-7: what the source changed comes before what only renders otherwise.
    #[test]
    fn only_a_copy_written_from_what_the_source_holds_is_gradual_work() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        named(&mut store, "4242", "acme/widgets");
        for (key, number) in [("900001", 1), ("900002", 2), ("900003", 3)] {
            record(&mut store, key, number, "f", &[]);
        }
        copied(&mut store, &issue("900001"), 1, &Uses::default());
        copied(&mut store, &issue("900002"), 2, &Uses::default());
        record(&mut store, "900002", 2, "edited", &[]);
        let behind = store
            .queue(&repository(), ObjectKind::Issue, &destination(), 2)
            .unwrap();
        let work: Vec<(u64, Work)> = behind
            .iter()
            .map(|queued| (queued.number.unwrap(), queued.work))
            .collect();
        assert_eq!(
            work,
            [(1, Work::Gradual), (2, Work::Changes), (3, Work::Changes)]
        );
    }

    #[test]
    fn a_forgotten_copy_leaves_nothing_of_what_it_used() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        referrer(
            &mut store,
            Dependency::Copy {
                origin: issue("900002"),
            },
        );
        let left = |store: &Sqlite| -> i64 {
            let count = "SELECT count(*) FROM render_dependencies";
            let row = store.connection.query_row(count, [], |row| row.get(0));
            row.unwrap()
        };
        assert_eq!(left(&store), 1);
        store.forget_replica(&repository(), &destination()).unwrap();
        assert_eq!(left(&store), 0);
        assert_eq!(
            store.repository_named("github", "acme/widgets").unwrap(),
            None
        );
    }
}
