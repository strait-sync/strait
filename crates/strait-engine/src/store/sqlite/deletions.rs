// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `objects.withdrawn` and `objects.gone`, and the copies whose deletion is pending or that are
//! kept for native objects (ST-6, ENG-74, ENG-75).

use std::collections::BTreeSet;

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Transaction, params};
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::CopyKey;

use super::objects::forget_uncredited;
use super::{Sqlite, count, parse_time, time};
use crate::store::{DeletionStore, DestinationId, HeldAttachment, Result, Withdrawn};

/// Withdraws an object its source no longer has, a release with its assets. The state's own
/// trigger has their copies `pending-delete`.
fn withdraw(
    transaction: &Transaction<'_>,
    instance: &str,
    (kind, key): (ObjectKind, &str),
) -> Result<()> {
    let object = params![instance, kind.as_str(), key];
    transaction
        .prepare_cached(
            "UPDATE objects SET withdrawn = 1, gone = 1, fingerprint = NULL
             WHERE instance = ?1 AND kind = ?2 AND key = ?3",
        )?
        .execute(object)?;
    transaction
        .prepare_cached("DELETE FROM object_actors WHERE instance = ?1 AND kind = ?2 AND key = ?3")?
        .execute(object)?;
    if kind == ObjectKind::Release {
        transaction.execute(
            "UPDATE objects SET withdrawn = 1, gone = 1, fingerprint = NULL
             WHERE instance = ?1 AND kind = 'asset' AND parent = ?2",
            params![instance, key],
        )?;
    }
    Ok(())
}

fn withdraw_all(
    transaction: Transaction<'_>,
    instance: &str,
    kind: ObjectKind,
    keys: impl Iterator<Item = String>,
) -> Result<usize> {
    let mut withdrawn = 0;
    for key in keys {
        withdraw(&transaction, instance, (kind, &key))?;
        withdrawn += 1;
    }
    if withdrawn > 0 {
        forget_uncredited(&transaction, instance)?;
    }
    transaction.commit()?;
    Ok(withdrawn)
}

fn held(instance: &str) -> impl Fn(&rusqlite::Row<'_>) -> Result<HeldAttachment> {
    move |row| {
        let holder: String = row.get(3)?;
        Ok(HeldAttachment {
            origin: Origin {
                instance: instance.to_string(),
                kind: ObjectKind::Attachment,
                key: row.get(0)?,
            },
            copy: CopyKey {
                key: row.get(1)?,
                number: row.get::<_, Option<i64>>(2)?.map(count),
            },
            holder: Origin {
                instance: instance.to_string(),
                kind: ObjectKind::parse(&holder).unwrap_or(ObjectKind::Repository),
                key: row.get(4)?,
            },
        })
    }
}

impl DeletionStore for Sqlite {
    fn withdraw(&mut self, origin: &Origin) -> Result<()> {
        let transaction = self.connection.transaction()?;
        let key = std::iter::once(origin.key.clone());
        withdraw_all(transaction, &origin.instance, origin.kind, key)?;
        Ok(())
    }

    fn withdraw_unlisted(
        &mut self,
        repository: &Origin,
        kind: ObjectKind,
        listed: &BTreeSet<String>,
    ) -> Result<usize> {
        let transaction = self.connection.transaction()?;
        let recorded: Vec<String> = transaction
            .prepare_cached(
                "SELECT key FROM objects
                 WHERE instance = ?1 AND repository = ?2 AND kind = ?3
                   AND NOT (withdrawn AND gone)",
            )?
            .query_map(
                params![repository.instance, repository.key, kind.as_str()],
                |row| row.get(0),
            )?
            .collect::<Result<_>>()?;
        let unlisted = recorded.into_iter().filter(|key| !listed.contains(key));
        withdraw_all(transaction, &repository.instance, kind, unlisted)
    }

    fn withdraw_comments(&mut self, issue: &Origin, listed: &BTreeSet<&str>) -> Result<usize> {
        let transaction = self.connection.transaction()?;
        let recorded: Vec<String> = transaction
            .prepare_cached(
                "SELECT key FROM objects
                 WHERE instance = ?1 AND kind = 'comment' AND parent = ?2 AND NOT withdrawn",
            )?
            .query_map(params![issue.instance, issue.key], |row| row.get(0))?
            .collect::<Result<_>>()?;
        let unlisted = recorded
            .into_iter()
            .filter(|key| !listed.contains(key.as_str()));
        withdraw_all(transaction, &issue.instance, ObjectKind::Comment, unlisted)
    }

    fn withdrawn(
        &self,
        repository: &Origin,
        kind: ObjectKind,
        destination: &DestinationId,
    ) -> Result<Vec<Withdrawn>> {
        self.connection
            .prepare_cached(
                "SELECT o.key, c.copy_key, c.copy_number, c.checked_at
                 FROM objects o JOIN copies c
                   ON c.instance = o.instance AND c.kind = o.kind AND c.key = o.key
                 WHERE o.instance = ?1 AND o.repository = ?2 AND o.kind = ?5
                   AND o.withdrawn AND c.sync = ?3 AND c.destination = ?4
                 ORDER BY o.number, o.created_at, o.rowid",
            )?
            .query_map(
                params![
                    repository.instance,
                    repository.key,
                    destination.sync,
                    destination.destination,
                    kind.as_str()
                ],
                |row| {
                    Ok(Withdrawn {
                        origin: Origin {
                            instance: repository.instance.clone(),
                            kind,
                            key: row.get(0)?,
                        },
                        copy: CopyKey {
                            key: row.get(1)?,
                            number: row.get::<_, Option<i64>>(2)?.map(count),
                        },
                        kept: row
                            .get::<_, Option<String>>(3)?
                            .map(parse_time)
                            .transpose()?,
                    })
                },
            )?
            .collect()
    }

    fn pend_deletion(&mut self, origin: &Origin, destination: &DestinationId) -> Result<()> {
        self.connection.execute(
            "UPDATE copies SET status = 'pending-delete', written_fingerprint = NULL,
                               kept_as = NULL, checked_at = NULL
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

    fn keep(
        &mut self,
        origin: &Origin,
        destination: &DestinationId,
        name: &str,
        at: Timestamp,
    ) -> Result<()> {
        self.connection.execute(
            "UPDATE copies SET status = 'written', kept_as = ?6, checked_at = ?7
             WHERE instance = ?1 AND kind = ?2 AND key = ?3 AND sync = ?4 AND destination = ?5",
            params![
                origin.instance,
                origin.kind.as_str(),
                origin.key,
                destination.sync,
                destination.destination,
                name,
                time(at)
            ],
        )?;
        Ok(())
    }

    fn check_kept(
        &mut self,
        origin: &Origin,
        destination: &DestinationId,
        at: Timestamp,
    ) -> Result<()> {
        self.connection.execute(
            "UPDATE copies SET checked_at = ?6
             WHERE instance = ?1 AND kind = ?2 AND key = ?3 AND sync = ?4 AND destination = ?5",
            params![
                origin.instance,
                origin.kind.as_str(),
                origin.key,
                destination.sync,
                destination.destination,
                time(at)
            ],
        )?;
        Ok(())
    }

    fn kept_as(
        &self,
        repository: &Origin,
        kind: ObjectKind,
        destination: &DestinationId,
        name: &str,
    ) -> Result<Option<Origin>> {
        self.connection
            .prepare_cached(
                "SELECT c.key FROM copies c JOIN objects o
                   ON o.instance = c.instance AND o.kind = c.kind AND o.key = c.key
                 WHERE c.kept_as = ?6 AND c.instance = ?1 AND c.kind = ?3 AND c.sync = ?4
                   AND c.destination = ?5 AND o.repository = ?2 AND o.withdrawn
                 ORDER BY c.checked_at LIMIT 1",
            )?
            .query_row(
                params![
                    repository.instance,
                    repository.key,
                    kind.as_str(),
                    destination.sync,
                    destination.destination,
                    name
                ],
                |row| {
                    Ok(Origin {
                        instance: repository.instance.clone(),
                        kind,
                        key: row.get(0)?,
                    })
                },
            )
            .optional()
    }

    fn take_over(&mut self, kept: &Origin, by: &Origin, destination: &DestinationId) -> Result<()> {
        self.connection.execute(
            "UPDATE copies SET key = ?6, kept_as = NULL, checked_at = NULL,
                               source_fingerprint = NULL
             WHERE instance = ?1 AND kind = ?2 AND key = ?3 AND sync = ?4 AND destination = ?5",
            params![
                kept.instance,
                kept.kind.as_str(),
                kept.key,
                destination.sync,
                destination.destination,
                by.key
            ],
        )?;
        Ok(())
    }

    fn is_copy(&self, instance: &str, kind: ObjectKind, key: &str) -> Result<bool> {
        self.connection
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM copies
                                 WHERE copy_instance = ?1 AND kind = ?2 AND copy_key = ?3)",
            )?
            .query_row(params![instance, kind.as_str(), key], |row| row.get(0))
    }

    fn stripped(
        &self,
        issue: &Origin,
        destination: &DestinationId,
        instance: &str,
    ) -> Result<Vec<(ObjectKind, String)>> {
        self.connection
            .prepare_cached(
                "SELECT d.target, d.seen FROM render_dependencies d
                 WHERE d.instance = ?1 AND d.kind = 'issue' AND d.key = ?2 AND d.sync = ?3
                   AND d.destination = ?4 AND d.target IN ('label', 'milestone')
                   AND d.seen IS NOT NULL
                   AND EXISTS (SELECT 1 FROM objects w
                                WHERE w.instance = d.target_instance AND w.kind = d.target
                                  AND w.key = d.target_key AND w.withdrawn)
                   AND NOT EXISTS (SELECT 1 FROM copies c
                                    WHERE c.copy_instance = ?5 AND c.kind = d.target
                                      AND c.copy_key = d.seen)",
            )?
            .query_map(
                params![
                    issue.instance,
                    issue.key,
                    destination.sync,
                    destination.destination,
                    instance
                ],
                |row| {
                    let kind: String = row.get(0)?;
                    let kind = match kind.as_str() {
                        "label" => ObjectKind::Label,
                        _ => ObjectKind::Milestone,
                    };
                    Ok((kind, row.get(1)?))
                },
            )?
            .collect()
    }

    fn unreferenced_attachments(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<Vec<HeldAttachment>> {
        // What a text of the copies embeds, its rendering used: a file its own copy holds
        // counts for it alone, and one the replica holds for each of its repository.
        self.connection
            .prepare_cached(
                "SELECT a.key, a.copy_key, a.copy_number, a.holder_kind, a.holder
                 FROM attachment_copies a
                 WHERE a.instance = ?1 AND a.holder_kind = 'repository' AND a.holder = ?2
                   AND a.sync = ?3 AND a.destination = ?4
                   AND NOT EXISTS (
                       SELECT 1 FROM render_dependencies d JOIN objects o
                         ON o.instance = d.instance AND o.kind = d.kind AND o.key = d.key
                        WHERE d.target = 'attachment' AND d.target_instance = a.instance
                          AND d.target_key = a.key AND d.sync = a.sync
                          AND d.destination = a.destination AND o.repository = a.holder)
                 UNION ALL
                 SELECT a.key, a.copy_key, a.copy_number, a.holder_kind, a.holder
                 FROM objects h JOIN attachment_copies a
                   ON a.instance = h.instance AND a.holder_kind = h.kind AND a.holder = h.key
                 WHERE h.instance = ?1 AND h.repository = ?2 AND h.kind IN ('issue', 'comment')
                   AND a.sync = ?3 AND a.destination = ?4
                   AND NOT EXISTS (
                       SELECT 1 FROM render_dependencies d
                        WHERE d.target = 'attachment' AND d.target_instance = a.instance
                          AND d.target_key = a.key AND d.sync = a.sync
                          AND d.destination = a.destination AND d.instance = a.instance
                          AND d.kind = a.holder_kind AND d.key = a.holder)
                 ORDER BY 4, 5, 1",
            )?
            .query_map(
                params![
                    repository.instance,
                    repository.key,
                    destination.sync,
                    destination.destination
                ],
                held(&repository.instance),
            )?
            .collect()
    }

    fn attachments_held(
        &self,
        holder: &Origin,
        destination: &DestinationId,
    ) -> Result<Vec<HeldAttachment>> {
        self.connection
            .prepare_cached(
                "SELECT key, copy_key, copy_number, holder_kind, holder FROM attachment_copies
                 WHERE instance = ?1 AND holder_kind = ?2 AND holder = ?3 AND sync = ?4
                   AND destination = ?5
                 ORDER BY key",
            )?
            .query_map(
                params![
                    holder.instance,
                    holder.kind.as_str(),
                    holder.key,
                    destination.sync,
                    destination.destination
                ],
                held(&holder.instance),
            )?
            .collect()
    }

    fn forget_attachment(
        &mut self,
        attachment: &HeldAttachment,
        destination: &DestinationId,
    ) -> Result<()> {
        self.connection.execute(
            "DELETE FROM attachment_copies
             WHERE instance = ?1 AND key = ?2 AND sync = ?3 AND destination = ?4
               AND holder_kind = ?5 AND holder = ?6",
            params![
                attachment.origin.instance,
                attachment.origin.key,
                destination.sync,
                destination.destination,
                attachment.holder.kind.as_str(),
                attachment.holder.key
            ],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use strait_sdk::protocol::{ReplicaKey, RepositoryPath};

    use super::*;
    use crate::store::sqlite::fixtures::*;
    use crate::store::{CopyRecord, ObjectRecord, ObjectStore, Uses};

    fn label(key: &str) -> Origin {
        Origin {
            kind: ObjectKind::Label,
            ..issue(key)
        }
    }

    fn record_label(store: &mut Sqlite, key: &str) {
        let object = ObjectRecord {
            origin: &label(key),
            repository: &repository(),
            number: None,
            parent: None,
            tag: None,
            created_at: None,
            fingerprint: "f",
            actors: Vec::new(),
        };
        store.record_object(&object, Timestamp::UNIX_EPOCH).unwrap();
    }

    /// Records a label and its copy, `copy`.
    fn copied(store: &mut Sqlite, key: &str, copy: &str) {
        record_label(store, key);
        let replica = ReplicaKey {
            key: "17".into(),
            path: RepositoryPath {
                owner: "replicas".into(),
                name: "widgets".into(),
            },
        };
        let written = CopyRecord {
            instance: "home",
            replica: &replica,
            copy: &CopyKey {
                key: copy.into(),
                number: None,
            },
            written_fingerprint: Some("w"),
            field_mask: "name".into(),
            source_fingerprint: "f",
            rendering_version: 1,
            rejection_stub: false,
            header_alone: false,
            closed: None,
            uses: &Uses::default(),
        };
        store
            .record_copy(&label(key), &destination(), &written)
            .unwrap();
    }

    /// A copy's status, whether what was written to it is known, and what it is kept as.
    fn state(store: &Sqlite, key: &str) -> Option<(String, bool, Option<String>)> {
        store
            .connection
            .query_row(
                "SELECT status, written_fingerprint IS NOT NULL, kept_as FROM copies
                 WHERE kind = 'label' AND key = ?1",
                [key],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .unwrap()
    }

    fn withdrawn(store: &Sqlite) -> Vec<(String, Option<Timestamp>)> {
        store
            .withdrawn(&repository(), ObjectKind::Label, &destination())
            .unwrap()
            .into_iter()
            .map(|withdrawn| (withdrawn.origin.key, withdrawn.kept))
            .collect()
    }

    /// ENG-75: only what a listing of the same kind leaves out is withdrawn, once, and its copy
    /// is `pending-delete` as long as its row stands.
    #[test]
    fn what_the_source_no_longer_lists_is_pending_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        copied(&mut store, "1", "11");
        copied(&mut store, "2", "12");
        record(&mut store, "900003", 3, "f3", &[]);
        let listed = BTreeSet::from(["2".to_string()]);
        let mut unlisted = || {
            store
                .withdraw_unlisted(&repository(), ObjectKind::Label, &listed)
                .unwrap()
        };
        assert_eq!((unlisted(), unlisted()), (1, 0));
        assert_eq!(
            state(&store, "1"),
            Some(("pending-delete".into(), false, None))
        );
        assert_eq!(state(&store, "2"), Some(("written".into(), true, None)));
        assert_eq!(withdrawn(&store), [("1".into(), None)]);
        assert_eq!(store.fingerprint(&label("1")).unwrap(), None);
        let known = store.known("github").unwrap();
        assert!(known.iter().all(|known| known.count == 1), "{known:?}");

        store.forget_copy(&label("1"), &destination()).unwrap();
        assert_eq!(withdrawn(&store), []);
    }

    /// ENG-74: a kept copy is found by the hash of its name alone, and goes to the object of
    /// the same name, which is written over whatever it holds.
    #[test]
    fn a_kept_copy_is_taken_over_by_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        copied(&mut store, "1", "11");
        store.withdraw(&label("1")).unwrap();
        let at = "2026-12-25T00:00:00Z".parse().unwrap();
        store.keep(&label("1"), &destination(), "bug", at).unwrap();
        assert_eq!(withdrawn(&store), [("1".into(), Some(at))]);
        let kept_as = |store: &Sqlite, name| {
            store
                .kept_as(&repository(), ObjectKind::Label, &destination(), name)
                .unwrap()
        };
        assert_eq!(kept_as(&store, "area"), None);
        assert_eq!(kept_as(&store, "bug"), Some(label("1")));

        record_label(&mut store, "2");
        store
            .take_over(&label("1"), &label("2"), &destination())
            .unwrap();
        assert_eq!(kept_as(&store, "bug"), None);
        assert_eq!(state(&store, "1"), None);
        assert_eq!(withdrawn(&store), []);
        let copy = store.copy(&label("2"), &destination()).unwrap().unwrap();
        assert_eq!(copy.key.key, "11");
        assert_eq!(copy.written_fingerprint, None);
        let queued = store
            .queue(&repository(), ObjectKind::Label, &destination(), 1)
            .unwrap();
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].origin, label("2"));
    }

    /// An object the source has again has its copy as any other, which is read before it is
    /// written: nothing says what it holds.
    #[test]
    fn an_object_that_comes_back_keeps_its_copy() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        copied(&mut store, "1", "11");
        store.withdraw(&label("1")).unwrap();
        store
            .keep(&label("1"), &destination(), "bug", Timestamp::UNIX_EPOCH)
            .unwrap();
        record_label(&mut store, "1");
        assert_eq!(state(&store, "1"), Some(("written".into(), false, None)));
        assert_eq!(withdrawn(&store), []);
        assert!(store.is_copy("home", ObjectKind::Label, "11").unwrap());
        assert!(!store.is_copy("away", ObjectKind::Label, "11").unwrap());
    }
}
