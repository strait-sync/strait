// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `pending_creates`, and `copies.status` while a copy is `writing` (ST-7, ENG-83 to ENG-85).
//! The state's own triggers delete a pending row in the transaction that records its copy, and
//! with what it depends on.

use jiff::Timestamp;
use rusqlite::{OptionalExtension, params};
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{Account, CopyKey, ReplicaKey, RepositoryPath};

use super::objects::mask;
use super::{Sqlite, count, parse_time, stored, time};
use crate::store::{Creating, DestinationId, Earlier, Pending, PendingStore, Result};

/// The columns that name the holder of an attachment to be: empty for any other object.
fn holder_of(holder: Option<&Origin>) -> (&str, &str) {
    holder.map_or(("", ""), |holder| (holder.kind.as_str(), &holder.key))
}

fn account(id: Option<i64>, login: Option<String>) -> Option<Account> {
    let id = id.map(count);
    id.zip(login).map(|(id, login)| Account { id, login })
}

fn path(owner: Option<String>, name: Option<String>) -> Option<RepositoryPath> {
    let named = owner.zip(name);
    named.map(|(owner, name)| RepositoryPath { owner, name })
}

impl PendingStore for Sqlite {
    fn pend(
        &mut self,
        creating: &Creating<'_>,
        destination: &DestinationId,
        at: Timestamp,
    ) -> Result<Option<Earlier>> {
        let origin = creating.origin;
        let (holder_kind, holder) = holder_of(creating.holder);
        let transaction = self.connection.transaction()?;
        let earlier = transaction
            .query_row(
                "SELECT since, account, login, sent, owner, name FROM pending_creates
                 WHERE instance = ?1 AND kind = ?2 AND key = ?3 AND sync = ?4
                   AND destination = ?5 AND holder_kind = ?6 AND holder = ?7",
                params![
                    origin.instance,
                    origin.kind.as_str(),
                    origin.key,
                    destination.sync,
                    destination.destination,
                    holder_kind,
                    holder
                ],
                |row| {
                    Ok(Earlier {
                        since: parse_time(row.get(0)?)?,
                        account: account(row.get(1)?, row.get(2)?),
                        sent: parse_time(row.get(3)?)?,
                        path: path(row.get(4)?, row.get(5)?),
                    })
                },
            )
            .optional()?;
        transaction.execute(
            "INSERT INTO pending_creates (instance, kind, key, sync, destination, holder_kind,
                                          holder, repository, since, account, login,
                                          fingerprint, field_mask, rejection_stub, owner, name,
                                          sent)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?9)
             ON CONFLICT DO UPDATE SET
                 sent = excluded.sent, account = coalesce(account, excluded.account),
                 login = coalesce(login, excluded.login),
                 fingerprint = excluded.fingerprint, field_mask = excluded.field_mask,
                 rejection_stub = excluded.rejection_stub,
                 owner = excluded.owner, name = excluded.name",
            params![
                origin.instance,
                origin.kind.as_str(),
                origin.key,
                destination.sync,
                destination.destination,
                holder_kind,
                holder,
                creating.repository.key,
                time(at),
                creating.account.map(|account| stored(account.id)),
                creating.account.map(|account| &account.login),
                creating.fingerprint,
                creating.field_mask.join(","),
                creating.rejection_stub,
                creating.path.map(|path| &path.owner),
                creating.path.map(|path| &path.name)
            ],
        )?;
        transaction.commit()?;
        Ok(earlier)
    }

    fn unsend(
        &mut self,
        origin: &Origin,
        destination: &DestinationId,
        earlier: &Earlier,
    ) -> Result<()> {
        let path = earlier.path.as_ref();
        self.connection.execute(
            "UPDATE pending_creates SET sent = ?6, owner = ?7, name = ?8
             WHERE instance = ?1 AND kind = ?2 AND key = ?3 AND sync = ?4 AND destination = ?5
               AND holder_kind = ''",
            params![
                origin.instance,
                origin.kind.as_str(),
                origin.key,
                destination.sync,
                destination.destination,
                time(earlier.sent),
                path.map(|path| &path.owner),
                path.map(|path| &path.name)
            ],
        )?;
        Ok(())
    }

    fn pending(
        &self,
        repository: &Origin,
        kind: ObjectKind,
        destination: &DestinationId,
    ) -> Result<Vec<Pending>> {
        self.connection
            .prepare_cached(
                "SELECT p.key, o.number, p.since, p.account, p.login, p.fingerprint,
                        p.field_mask, p.rejection_stub, p.owner, p.name
                 FROM pending_creates p LEFT JOIN objects o
                   ON o.instance = p.instance AND o.kind = p.kind AND o.key = p.key
                 WHERE p.instance = ?1 AND p.repository = ?2 AND p.kind = ?3 AND p.sync = ?4
                   AND p.destination = ?5
                 ORDER BY o.number, p.since, p.rowid",
            )?
            .query_map(
                params![
                    repository.instance,
                    repository.key,
                    kind.as_str(),
                    destination.sync,
                    destination.destination
                ],
                |row| {
                    Ok(Pending {
                        origin: Origin {
                            instance: repository.instance.clone(),
                            kind,
                            key: row.get(0)?,
                        },
                        number: row.get::<_, Option<i64>>(1)?.map(count),
                        since: parse_time(row.get(2)?)?,
                        account: account(row.get(3)?, row.get(4)?),
                        fingerprint: row.get(5)?,
                        field_mask: mask(row.get(6)?),
                        rejection_stub: row.get(7)?,
                        path: path(row.get(8)?, row.get(9)?),
                    })
                },
            )?
            .collect()
    }

    fn is_pending(&self, origin: &Origin, destination: &DestinationId) -> Result<bool> {
        self.connection
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM pending_creates
                                 WHERE instance = ?1 AND kind = ?2 AND key = ?3 AND sync = ?4
                                   AND destination = ?5)",
            )?
            .query_row(
                params![
                    origin.instance,
                    origin.kind.as_str(),
                    origin.key,
                    destination.sync,
                    destination.destination
                ],
                |row| row.get(0),
            )
    }

    fn pending_repositories(&self, destination: &DestinationId) -> Result<Vec<String>> {
        self.connection
            .prepare_cached(
                "SELECT key FROM pending_creates
                 WHERE kind = 'repository' AND sync = ?1 AND destination = ?2
                 ORDER BY sent, rowid",
            )?
            .query_map(params![destination.sync, destination.destination], |row| {
                row.get(0)
            })?
            .collect()
    }

    fn forget_pending(&mut self, origin: &Origin, destination: &DestinationId) -> Result<()> {
        self.connection.execute(
            "DELETE FROM pending_creates
             WHERE instance = ?1 AND kind = ?2 AND key = ?3 AND sync = ?4 AND destination = ?5
               AND holder_kind = ''",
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

    fn complete(
        &mut self,
        pending: &Pending,
        destination: &DestinationId,
        (instance, replica): (&str, &ReplicaKey),
        copy: &CopyKey,
    ) -> Result<()> {
        let origin = &pending.origin;
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO copies (instance, kind, key, sync, destination, copy_instance, copy_key,
                                 copy_owner, copy_name, status, writing_since, copy_number,
                                 written_fingerprint, field_mask, rejection_stub, tag)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9,
                    CASE WHEN gone THEN 'pending-delete' ELSE 'writing' END,
                    CASE WHEN NOT gone THEN ?10 END, ?11, CASE WHEN NOT gone THEN ?12 END,
                    ?13, ?14, tag
             FROM (SELECT coalesce(max(withdrawn), 0) AS gone, max(tag) AS tag FROM objects
                    WHERE instance = ?1 AND kind = ?2 AND key = ?3)
             WHERE true
             ON CONFLICT (instance, kind, key, sync, destination) DO UPDATE SET
                 copy_instance = excluded.copy_instance, copy_key = excluded.copy_key,
                 copy_owner = excluded.copy_owner, copy_name = excluded.copy_name,
                 status = excluded.status, writing_since = excluded.writing_since,
                 copy_number = excluded.copy_number,
                 written_fingerprint = excluded.written_fingerprint,
                 field_mask = excluded.field_mask, source_fingerprint = NULL,
                 rendering_version = NULL, rejection_stub = excluded.rejection_stub,
                 closed = NULL, tag = excluded.tag",
            params![
                origin.instance,
                origin.kind.as_str(),
                origin.key,
                destination.sync,
                destination.destination,
                instance,
                copy.key,
                replica.path.owner,
                replica.path.name,
                time(pending.since),
                copy.number.map(stored),
                pending.fingerprint,
                pending.field_mask.join(","),
                pending.rejection_stub
            ],
        )?;
        if origin.kind == ObjectKind::Issue {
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

    fn begin_update(
        &mut self,
        origin: &Origin,
        destination: &DestinationId,
        at: Timestamp,
    ) -> Result<()> {
        self.connection.execute(
            "UPDATE copies SET status = 'writing', writing_since = ?6, closed = NULL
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

    fn uploads_beside(
        &self,
        repository: &Origin,
        holder: &Origin,
        destination: &DestinationId,
    ) -> Result<Vec<CopyKey>> {
        self.connection
            .prepare_cached(
                "SELECT copy_key, copy_number FROM attachment_copies
                  WHERE instance = ?1 AND sync = ?3 AND destination = ?4
                    AND ((holder_kind = ?5 AND holder = ?6)
                         OR (holder_kind = 'repository' AND holder = ?2))
                 UNION ALL
                 SELECT c.copy_key, c.copy_number FROM copies c JOIN objects o
                     ON o.instance = c.instance AND o.kind = c.kind AND o.key = c.key
                  WHERE c.instance = ?1 AND c.kind = 'asset' AND c.sync = ?3
                    AND c.destination = ?4 AND o.repository = ?2",
            )?
            .query_map(
                params![
                    repository.instance,
                    repository.key,
                    destination.sync,
                    destination.destination,
                    holder.kind.as_str(),
                    holder.key
                ],
                |row| {
                    Ok(CopyKey {
                        key: row.get(0)?,
                        number: row.get::<_, Option<i64>>(1)?.map(count),
                    })
                },
            )?
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::sqlite::fixtures::*;
    use crate::store::{
        AttachmentCopy, AttachmentStore, CopyRecord, DeletionStore, ObjectStore, RecordedCopy,
        RepositoryStore, Uses,
    };

    const T0: Timestamp = Timestamp::UNIX_EPOCH;

    fn bot() -> Account {
        Account {
            id: 7,
            login: "strait-bot".into(),
        }
    }

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_second(seconds).unwrap()
    }

    fn creating<'a>(origin: &'a Origin, repository: &'a Origin) -> Creating<'a> {
        Creating {
            origin,
            repository,
            holder: None,
            account: None,
            fingerprint: Some("sent"),
            field_mask: &[],
            rejection_stub: false,
            path: None,
        }
    }

    fn key(key: &str, number: Option<u64>) -> CopyKey {
        CopyKey {
            key: key.into(),
            number,
        }
    }

    fn replica() -> ReplicaKey {
        ReplicaKey {
            key: "77".into(),
            path: RepositoryPath {
                owner: "replicas".into(),
                name: "widgets".into(),
            },
        }
    }

    fn record_replica(store: &mut Sqlite) {
        let private = strait_sdk::model::Visibility::Private;
        store
            .record_replica(
                &repository(),
                &destination(),
                "codeberg",
                &replica(),
                "widgets",
                private,
                false,
                T0,
            )
            .unwrap();
    }

    fn copy_record<'a>(
        copy: &'a CopyKey,
        replica: &'a ReplicaKey,
        uses: &'a Uses,
    ) -> CopyRecord<'a> {
        CopyRecord {
            instance: "codeberg",
            copy,
            replica,
            written_fingerprint: Some("sent"),
            field_mask: "title".into(),
            source_fingerprint: "f3",
            rendering_version: 1,
            rejection_stub: false,
            header_alone: false,
            closed: None,
            uses,
        }
    }

    fn copy(store: &Sqlite, origin: &Origin) -> RecordedCopy {
        store.copy(origin, &destination()).unwrap().unwrap()
    }

    /// A create sent again keeps the time and the account of the first: what either made is found
    /// from then on. One refused leaves what the last one nothing answered asked for.
    #[test]
    fn a_pending_create_keeps_its_first_time_and_what_was_last_sent() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let (origin, repository, destination) = (issue("900003"), repository(), destination());
        record(&mut store, "900003", 3, "f3", &[]);
        let account = bot();
        let mask = ["title".to_string(), "body".to_string()];
        let path = replica().path;
        let first = creating(&origin, &repository);
        assert_eq!(store.pend(&first, &destination, at(10)).unwrap(), None);
        let again = Creating {
            account: Some(&account),
            fingerprint: Some("sent again"),
            field_mask: &mask,
            rejection_stub: true,
            path: Some(&path),
            ..first
        };
        assert_eq!(
            store.pend(&again, &destination, at(20)).unwrap(),
            Some(Earlier {
                since: at(10),
                account: None,
                sent: at(10),
                path: None,
            })
        );
        assert_eq!(
            store
                .pending(&repository, ObjectKind::Issue, &destination)
                .unwrap(),
            [Pending {
                origin: origin.clone(),
                number: Some(3),
                since: at(10),
                account: Some(account.clone()),
                fingerprint: Some("sent again".into()),
                field_mask: mask.to_vec(),
                rejection_stub: true,
                path: Some(path.clone()),
            }]
        );
        let others = store.pending(&repository, ObjectKind::Label, &destination);
        assert_eq!(others.unwrap(), []);

        // Each one after it is refused: it stays the last that nothing answered.
        let earlier = Earlier {
            since: at(10),
            account: Some(account),
            sent: at(20),
            path: Some(path.clone()),
        };
        let other = Account {
            id: 8,
            login: "strait-after".into(),
        };
        let elsewhere = RepositoryPath {
            name: "renamed".into(),
            ..path
        };
        for sent in [at(30), at(40)] {
            let creating = Creating {
                account: Some(&other),
                path: Some(&elsewhere),
                ..creating(&origin, &repository)
            };
            let before = store.pend(&creating, &destination, sent).unwrap();
            assert_eq!(before.as_ref(), Some(&earlier));
            store.unsend(&origin, &destination, &earlier).unwrap();
        }

        assert!(store.is_pending(&origin, &destination).unwrap());
        store.forget_pending(&origin, &destination).unwrap();
        assert!(!store.is_pending(&origin, &destination).unwrap());
    }

    /// ENG-83: the row goes with the record of what it made, in one transaction.
    #[test]
    fn a_recorded_copy_is_pending_no_more() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let (origin, repository, destination) = (issue("900003"), repository(), destination());
        record(&mut store, "900003", 3, "f3", &[]);
        record_replica(&mut store);
        for (created, replica) in [("501", replica()), ("502", replica())] {
            store
                .pend(&creating(&origin, &repository), &destination, T0)
                .unwrap();
            let copy = key(created, Some(1));
            store
                .record_copy(
                    &origin,
                    &destination,
                    &copy_record(&copy, &replica, &Uses::default()),
                )
                .unwrap();
            assert!(!store.is_pending(&origin, &destination).unwrap());
        }

        // The replica's own, as it is recorded.
        let mut store = {
            let dir = tempfile::tempdir().unwrap();
            open(&dir)
        };
        record(&mut store, "900003", 3, "f3", &[]);
        store
            .pend(&creating(&repository, &repository), &destination, T0)
            .unwrap();
        record_replica(&mut store);
        assert!(!store.is_pending(&repository, &destination).unwrap());
    }

    /// ENG-83, ENG-84: a copy found is `writing`, with what was sent, so that the next write
    /// compares it first; one whose object went since is to be removed.
    #[test]
    fn a_create_found_is_a_copy_to_compare() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let (repository, destination) = (repository(), destination());
        record_replica(&mut store);
        record(&mut store, "900003", 3, "f3", &[]);
        record(&mut store, "900004", 4, "f4", &[]);
        let mask = ["title".to_string()];
        for origin in [issue("900003"), issue("900004")] {
            let creating = Creating {
                field_mask: &mask,
                ..creating(&origin, &repository)
            };
            store.pend(&creating, &destination, T0).unwrap();
        }
        store.withdraw(&issue("900004")).unwrap();
        let pending = store
            .pending(&repository, ObjectKind::Issue, &destination)
            .unwrap();
        let replica = replica();
        for (pending, copy) in pending
            .iter()
            .zip([key("501", Some(1)), key("502", Some(2))])
        {
            store
                .complete(pending, &destination, ("codeberg", &replica), &copy)
                .unwrap();
        }
        let left = store.pending(&repository, ObjectKind::Issue, &destination);
        assert_eq!(left.unwrap(), []);

        let found = copy(&store, &issue("900003"));
        assert!(found.writing);
        assert_eq!(found.key, key("501", Some(1)));
        assert_eq!(found.written_fingerprint.as_deref(), Some("sent"));
        assert_eq!(found.field_mask, mask);
        let withdrawn = store
            .withdrawn(&repository, ObjectKind::Issue, &destination)
            .unwrap();
        assert_eq!(withdrawn.len(), 1);
        assert_eq!(withdrawn[0].copy, key("502", Some(2)));
    }

    /// ENG-84: an update is `writing` from before it is sent until its result is recorded.
    #[test]
    fn a_copy_is_writing_while_its_update_has_no_answer() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let (origin, destination) = (issue("900003"), destination());
        record(&mut store, "900003", 3, "f3", &[]);
        record_replica(&mut store);
        let (copy_key, replica) = (key("501", Some(1)), replica());
        let uses = Uses::default();
        let written = copy_record(&copy_key, &replica, &uses);
        store.record_copy(&origin, &destination, &written).unwrap();
        assert!(!copy(&store, &origin).writing);

        store.begin_update(&origin, &destination, at(10)).unwrap();
        assert!(copy(&store, &origin).writing);
        store.record_copy(&origin, &destination, &written).unwrap();
        assert!(!copy(&store, &origin).writing);
        let since: Option<String> = store
            .connection
            .query_row(
                "SELECT writing_since FROM copies WHERE kind = 'issue'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(since, None);
    }

    /// ENG-85: an attachment uploaded for one holder is pending for that one alone, and what
    /// others of the same list hold can't be what its upload made.
    #[test]
    fn an_upload_is_pending_by_its_holder() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let (repository, destination) = (repository(), destination());
        record_replica(&mut store);
        record(&mut store, "900003", 3, "f3", &[]);
        record(&mut store, "900004", 4, "f4", &[]);
        let (first, second) = (issue("900003"), issue("900004"));
        for (number, origin) in [(1, &first), (2, &second)] {
            let copy = key(&format!("50{number}"), Some(number));
            store
                .record_copy(
                    origin,
                    &destination,
                    &copy_record(&copy, &replica(), &Uses::default()),
                )
                .unwrap();
        }
        let attachment = |key: &str| Origin {
            kind: ObjectKind::Attachment,
            ..issue(key)
        };
        let shot = attachment("shot");
        for holder in [&first, &second] {
            let creating = Creating {
                holder: Some(holder),
                ..creating(&shot, &repository)
            };
            assert_eq!(store.pend(&creating, &destination, T0).unwrap(), None);
        }
        let holds = |copy: &'static str, holder| (key(copy, None), holder);
        for (origin, (copy, holder)) in [
            (attachment("log"), holds("901", &first)),
            (attachment("log"), holds("902", &second)),
            (shot.clone(), holds("903", &first)),
        ] {
            store
                .record_attachment(
                    &origin,
                    &destination,
                    &AttachmentCopy {
                        holder,
                        copy: &copy,
                        url: "https://codeberg.example/attachments/1",
                    },
                )
                .unwrap();
        }
        let left = |store: &Sqlite| {
            let rows: i64 = store
                .connection
                .query_row(
                    "SELECT count(*) FROM pending_creates WHERE kind = 'attachment'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            rows
        };
        assert_eq!(left(&store), 1, "the second issue's is still pending");
        let beside = store.uploads_beside(&repository, &first, &destination);
        assert_eq!(beside.unwrap(), [key("901", None), key("903", None)]);
    }
}
