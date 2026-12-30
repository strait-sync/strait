// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Releases and their assets, in the `objects` and `copies` tables (SCOPE-18, ENG-76).

use std::collections::BTreeMap;

use rusqlite::params;
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::CopyKey;

use super::{Sqlite, count};
use crate::store::{Cause, DestinationId, Leaving, ReleaseStore, Result};

impl ReleaseStore for Sqlite {
    fn withdraw_release(&mut self, release: &Origin) -> Result<bool> {
        let transaction = self.connection.transaction()?;
        let withdrawn = transaction.execute(
            "UPDATE objects SET withdrawn = 1, gone = 0, fingerprint = NULL
             WHERE instance = ?1 AND kind = 'release' AND key = ?2 AND (gone OR NOT withdrawn)",
            params![release.instance, release.key],
        )?;
        transaction.execute(
            "UPDATE objects SET withdrawn = 1, gone = 0, fingerprint = NULL
             WHERE instance = ?1 AND kind = 'asset' AND parent = ?2",
            params![release.instance, release.key],
        )?;
        transaction.commit()?;
        Ok(withdrawn > 0)
    }

    fn withdraw_assets(&mut self, release: &Origin, listed: &[&Origin]) -> Result<()> {
        let transaction = self.connection.transaction()?;
        let recorded: Vec<String> = transaction
            .prepare(
                "SELECT key FROM objects
                 WHERE instance = ?1 AND kind = 'asset' AND parent = ?2 AND NOT withdrawn",
            )?
            .query_map(params![release.instance, release.key], |row| row.get(0))?
            .collect::<Result<_>>()?;
        for key in recorded {
            if !listed.iter().any(|asset| asset.key == key) {
                transaction.execute(
                    "UPDATE objects SET withdrawn = 1, gone = 1, fingerprint = NULL
                     WHERE instance = ?1 AND kind = 'asset' AND key = ?2",
                    params![release.instance, key],
                )?;
            }
        }
        transaction.commit()
    }

    fn tags_held(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<BTreeMap<String, String>> {
        self.connection
            .prepare(
                "SELECT c.tag, c.key FROM copies c JOIN objects o
                   ON o.instance = c.instance AND o.kind = c.kind AND o.key = c.key
                 WHERE c.instance = ?1 AND c.kind = 'release' AND c.sync = ?3
                   AND c.destination = ?4 AND o.repository = ?2 AND c.tag IS NOT NULL",
            )?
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

    fn leaving(&self, repository: &Origin, destination: &DestinationId) -> Result<Vec<Leaving>> {
        let mut statement = self.connection.prepare(
            "SELECT o.kind, o.key, c.copy_key, c.copy_number, o.parent, rc.copy_key,
                    rc.copy_number, coalesce(r.tag, o.tag), o.withdrawn,
                    CASE o.kind WHEN 'release' THEN o.withdrawn
                                ELSE coalesce(r.withdrawn, 0) END,
                    CASE o.kind WHEN 'release' THEN o.gone ELSE coalesce(r.gone, 0) END
             FROM objects o JOIN copies c
               ON c.instance = o.instance AND c.kind = o.kind AND c.key = o.key
              AND c.sync = ?3 AND c.destination = ?4
             LEFT JOIN objects r
               ON o.kind = 'asset' AND r.instance = o.instance AND r.kind = 'release'
              AND r.key = o.parent
             LEFT JOIN copies rc
               ON rc.instance = r.instance AND rc.kind = r.kind AND rc.key = r.key
              AND rc.sync = ?3 AND rc.destination = ?4
             WHERE o.instance = ?1 AND o.repository = ?2
               AND CASE o.kind
                   WHEN 'release' THEN o.withdrawn OR c.tag IS NOT o.tag
                   WHEN 'asset' THEN o.withdrawn OR rc.key IS NULL OR r.withdrawn
                                     OR rc.tag IS NOT r.tag
                   ELSE 0 END
             ORDER BY o.kind = 'asset', o.rowid",
        )?;
        let copy = |key: Option<String>, number: Option<i64>| {
            key.map(|key| CopyKey {
                key,
                number: number.map(count),
            })
        };
        statement
            .query_map(
                params![
                    repository.instance,
                    repository.key,
                    destination.sync,
                    destination.destination
                ],
                |row| {
                    let asset = row.get::<_, String>(0)? == ObjectKind::Asset.as_str();
                    let parent: Option<String> = row.get(4)?;
                    let released = copy(row.get(5)?, row.get(6)?);
                    Ok(Leaving {
                        origin: Origin {
                            instance: repository.instance.clone(),
                            kind: if asset {
                                ObjectKind::Asset
                            } else {
                                ObjectKind::Release
                            },
                            key: row.get(1)?,
                        },
                        copy: CopyKey {
                            key: row.get(2)?,
                            number: row.get::<_, Option<i64>>(3)?.map(count),
                        },
                        release: parent.map(|release| (release, released)),
                        tag: row.get(7)?,
                        cause: match (row.get(9)?, row.get(10)?, row.get(8)?) {
                            (true, false, _) => Cause::Hidden,
                            (true, true, _) => Cause::Deleted,
                            (false, _, true) => Cause::Dropped,
                            (false, _, false) => Cause::Replaced,
                        },
                    })
                },
            )?
            .collect()
    }

    fn requeue_release(&mut self, release: &Origin, destination: &DestinationId) -> Result<()> {
        self.connection.execute(
            "UPDATE copies SET written_fingerprint = NULL
             WHERE instance = ?1 AND kind = 'release' AND key = ?2 AND sync = ?3
               AND destination = ?4",
            params![
                release.instance,
                release.key,
                destination.sync,
                destination.destination
            ],
        )?;
        Ok(())
    }

    fn requeue_assets(&mut self, release: &Origin, destination: &DestinationId) -> Result<()> {
        self.connection.execute(
            "UPDATE copies SET written_fingerprint = NULL
             WHERE sync = ?3 AND destination = ?4 AND kind = 'asset' AND instance = ?1
               AND key IN (SELECT key FROM objects
                           WHERE instance = ?1 AND kind = 'asset' AND parent = ?2)",
            params![
                release.instance,
                release.key,
                destination.sync,
                destination.destination
            ],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use strait_sdk::protocol::{ReplicaKey, RepositoryPath};

    use super::super::fixtures::{destination, open, repository};
    use super::*;
    use crate::store::{
        CopyRecord, DeletionStore, Dependency, ObjectRecord, ObjectStore, ReferenceStore, Uses,
    };

    const V1: &str = "refs/tags/v1";

    fn of(kind: ObjectKind, key: &str) -> Origin {
        Origin {
            instance: "github".into(),
            kind,
            key: key.into(),
        }
    }

    fn release(key: &str) -> Origin {
        of(ObjectKind::Release, key)
    }

    fn asset(key: &str) -> Origin {
        of(ObjectKind::Asset, key)
    }

    fn read(store: &mut Sqlite, origin: &Origin, release: Option<&Origin>, tag: Option<&str>) {
        let record = ObjectRecord {
            origin,
            repository: &repository(),
            number: None,
            parent: release,
            tag,
            created_at: None,
            fingerprint: "read",
            actors: Vec::new(),
        };
        store.record_object(&record, Timestamp::UNIX_EPOCH).unwrap();
    }

    fn copy(store: &mut Sqlite, origin: &Origin, key: &str) {
        let record = CopyRecord {
            instance: "home",
            replica: &ReplicaKey {
                key: "7".into(),
                path: RepositoryPath {
                    owner: "acme".into(),
                    name: "widgets".into(),
                },
            },
            copy: &CopyKey {
                key: key.into(),
                number: (origin.kind == ObjectKind::Asset).then_some(90),
            },
            written_fingerprint: Some("written"),
            field_mask: "name".into(),
            source_fingerprint: "read",
            rendering_version: 1,
            rejection_stub: false,
            header_alone: false,
            closed: None,
            uses: &Uses::default(),
        };
        store.record_copy(origin, &destination(), &record).unwrap();
    }

    /// A release on [`V1`] with two assets, all copied.
    fn released(store: &mut Sqlite) {
        read(store, &release("1"), None, Some(V1));
        copy(store, &release("1"), "100");
        for (key, copied) in [("10", "110"), ("11", "111")] {
            read(store, &asset(key), Some(&release("1")), None);
            copy(store, &asset(key), copied);
        }
    }

    fn leaving(store: &Sqlite) -> Vec<(Origin, Option<String>, Cause)> {
        let leaving = store.leaving(&repository(), &destination()).unwrap();
        leaving
            .into_iter()
            .map(|leaving| {
                let release = leaving.release.and_then(|(_, copy)| copy);
                (leaving.origin, release.map(|copy| copy.key), leaving.cause)
            })
            .collect()
    }

    fn held(store: &Sqlite) -> Vec<(String, String)> {
        let held = store.tags_held(&repository(), &destination()).unwrap();
        held.into_iter().collect()
    }

    fn queued(store: &Sqlite, kind: ObjectKind) -> Vec<String> {
        let queue = store.queue(&repository(), kind, &destination(), 1).unwrap();
        queue.into_iter().map(|queued| queued.origin.key).collect()
    }

    #[test]
    fn releases_and_assets_queue_with_no_number() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        read(&mut store, &release("1"), None, Some(V1));
        read(&mut store, &asset("10"), Some(&release("1")), None);
        let queue = |kind| {
            let queue = store.queue(&repository(), kind, &destination(), 1).unwrap();
            let [queued] = queue.try_into().unwrap();
            queued
        };
        assert_eq!(queue(ObjectKind::Release).tag.as_deref(), Some(V1));
        assert_eq!(queue(ObjectKind::Asset).parent.as_deref(), Some("1"));
    }

    /// ENG-76: the copies of a release turned back into a draft leave, its own first, and
    /// nothing of it is queued until it is published again.
    #[test]
    fn a_withdrawn_release_leaves_with_its_assets_and_comes_back() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        assert!(!store.withdraw_release(&release("1")).unwrap());
        released(&mut store);
        assert_eq!(leaving(&store), []);

        assert!(store.withdraw_release(&release("1")).unwrap());
        assert!(!store.withdraw_release(&release("1")).unwrap());
        assert_eq!(
            leaving(&store),
            [
                (release("1"), None, Cause::Hidden),
                (asset("10"), Some("100".into()), Cause::Hidden),
                (asset("11"), Some("100".into()), Cause::Hidden),
            ]
        );
        assert_eq!(queued(&store, ObjectKind::Release), Vec::<String>::new());
        assert_eq!(queued(&store, ObjectKind::Asset), Vec::<String>::new());

        // Its copy gone, its assets still are to remove, whatever comes in between.
        store.forget_copy(&release("1"), &destination()).unwrap();
        read(&mut store, &release("1"), None, Some(V1));
        read(&mut store, &asset("10"), Some(&release("1")), None);
        assert_eq!(
            leaving(&store),
            [
                (asset("10"), None, Cause::Replaced),
                (asset("11"), None, Cause::Dropped)
            ]
        );
        for key in ["10", "11"] {
            store.forget_copy(&asset(key), &destination()).unwrap();
        }
        assert_eq!(leaving(&store), []);
        assert_eq!(queued(&store, ObjectKind::Release), ["1"]);
        assert_eq!(queued(&store, ObjectKind::Asset), ["10"]);
    }

    #[test]
    fn an_asset_its_release_no_longer_lists_leaves_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        released(&mut store);
        let kept = asset("11");
        store.withdraw_assets(&release("1"), &[&kept]).unwrap();
        assert_eq!(
            leaving(&store),
            [(asset("10"), Some("100".into()), Cause::Dropped)]
        );
    }

    /// No write gives a copy another tag: it goes, and is created again on the new one.
    #[test]
    fn a_release_that_takes_another_tag_leaves_the_one_it_was_on() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        released(&mut store);
        read(&mut store, &release("1"), None, Some("refs/tags/v2"));
        let of: Vec<Origin> = leaving(&store)
            .into_iter()
            .map(|leaving| leaving.0)
            .collect();
        assert_eq!(of, [release("1"), asset("10"), asset("11")]);

        store.forget_copy(&release("1"), &destination()).unwrap();
        copy(&mut store, &release("1"), "101");
        for key in ["10", "11"] {
            store.forget_copy(&asset(key), &destination()).unwrap();
        }
        assert_eq!(leaving(&store), []);
        // What a rendering that names a release's page uses is its copy on that tag.
        let on = |tag: &str| {
            let dependency = Dependency::Release {
                repository: repository(),
                tag: tag.into(),
            };
            store
                .current(&dependency, &release("1"), &destination())
                .unwrap()
        };
        assert_eq!(on("refs/tags/v2").as_deref(), Some("101"));
        assert_eq!(on(V1), None);
    }

    /// ENG-73: a release its source no longer lists leaves with its assets, and one that comes
    /// back as a draft is hidden instead (ENG-82).
    #[test]
    fn a_release_no_longer_listed_leaves_with_its_assets() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        released(&mut store);
        for (key, of) in [("2", "20"), ("3", "30")] {
            read(&mut store, &release(key), None, Some("refs/tags/v2"));
            read(&mut store, &asset(of), Some(&release(key)), None);
        }
        let withdraw = |store: &mut Sqlite| {
            let listed = ["3".to_string()].into();
            let kind = ObjectKind::Release;
            store.withdraw_unlisted(&repository(), kind, &listed)
        };
        assert_eq!(withdraw(&mut store).unwrap(), 2);
        assert_eq!(withdraw(&mut store).unwrap(), 0);
        assert_eq!(queued(&store, ObjectKind::Release), ["3"]);
        assert_eq!(queued(&store, ObjectKind::Asset), ["30"]);
        let going = |cause| {
            [
                (release("1"), None, cause),
                (asset("10"), Some("100".into()), cause),
                (asset("11"), Some("100".into()), cause),
            ]
        };
        assert_eq!(leaving(&store), going(Cause::Deleted));
        assert_eq!(held(&store), [(V1.into(), "1".into())]);

        assert!(store.withdraw_release(&release("1")).unwrap());
        assert_eq!(leaving(&store), going(Cause::Hidden));
    }

    /// The tag a copy is on is the one it was created with, wherever its release is now.
    #[test]
    fn a_copy_holds_the_tag_it_was_created_on_until_it_goes() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        assert_eq!(held(&store), []);
        released(&mut store);
        read(&mut store, &release("1"), None, Some("refs/tags/v2"));
        read(&mut store, &release("2"), None, Some(V1));
        assert_eq!(held(&store), [(V1.into(), "1".into())]);
        store.forget_copy(&release("1"), &destination()).unwrap();
        assert_eq!(held(&store), []);
    }

    #[test]
    fn the_assets_of_a_release_created_again_are_written_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        released(&mut store);
        assert_eq!(queued(&store, ObjectKind::Asset), Vec::<String>::new());
        store.requeue_assets(&release("1"), &destination()).unwrap();
        assert_eq!(queued(&store, ObjectKind::Asset), ["10", "11"]);
        assert_eq!(leaving(&store), []);
    }
}
