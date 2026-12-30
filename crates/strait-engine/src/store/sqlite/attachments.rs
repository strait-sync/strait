// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `attachment_copies` (ST-9), and the copies whose text embeds an attachment.

use rusqlite::params;
use strait_sdk::model::Origin;

use super::{Sqlite, stored};
use crate::store::{AttachmentCopy, AttachmentStore, DestinationId, Result, WAITING};

/// Whether the text of the copy `copies` keeps the source's link to an attachment that is copied
/// for it, an issue's or a comment's: one that has no copy there, or had none yet when it was
/// rendered.
pub(super) const KEEPS_A_LINK: &str = "EXISTS (
    SELECT 1 FROM render_dependencies d
     WHERE d.instance = copies.instance AND d.kind = copies.kind AND d.key = copies.key
       AND d.sync = copies.sync AND d.destination = copies.destination
       AND d.kind IN ('issue', 'comment') AND d.target = 'attachment' AND d.seen IS NULL)";

impl AttachmentStore for Sqlite {
    fn record_attachment(
        &mut self,
        attachment: &Origin,
        destination: &DestinationId,
        copy: &AttachmentCopy<'_>,
    ) -> Result<()> {
        self.connection.execute(
            "INSERT OR REPLACE INTO attachment_copies (instance, key, sync, destination,
                                                       holder_kind, holder, copy_key,
                                                       copy_number, url)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                attachment.instance,
                attachment.key,
                destination.sync,
                destination.destination,
                copy.holder.kind.as_str(),
                copy.holder.key,
                copy.copy.key,
                copy.copy.number.map(stored),
                copy.url
            ],
        )?;
        Ok(())
    }

    fn requeue_embedding(
        &mut self,
        attachment: &Origin,
        destination: &DestinationId,
    ) -> Result<usize> {
        self.connection.execute(
            "UPDATE copies SET rendering_version = NULL
              WHERE sync = ?3 AND destination = ?4
                AND (instance, kind, key) IN (
                    SELECT instance, kind, key FROM render_dependencies
                     WHERE target = 'attachment' AND target_instance = ?1 AND target_key = ?2
                       AND sync = ?3 AND destination = ?4 AND kind IN ('issue', 'comment')
                       AND (seen IS NULL OR seen = ?5))",
            params![
                attachment.instance,
                attachment.key,
                destination.sync,
                destination.destination,
                WAITING
            ],
        )
    }
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use strait_sdk::model::{ObjectKind, Visibility};
    use strait_sdk::protocol::{CopyKey, ReplicaKey, RepositoryPath};

    use super::*;
    use crate::store::sqlite::fixtures::*;
    use crate::store::{
        CapabilityStore, CopyRecord, Dependency, ObjectStore, OrphanStore, ReferenceStore,
        RepositoryStore, Scope, Uses,
    };

    fn shot() -> Origin {
        Origin {
            instance: "github".into(),
            kind: ObjectKind::Attachment,
            key: "0a1b".into(),
        }
    }

    fn replica() -> ReplicaKey {
        ReplicaKey {
            key: "17".into(),
            path: RepositoryPath {
                owner: "replicas".into(),
                name: "widgets".into(),
            },
        }
    }

    /// Records issue `key`'s copy as `copy`, whose text embeds the attachment.
    fn copied(store: &mut Sqlite, key: &str, copy: &str) {
        let issue = issue(key);
        let embeds = Dependency::Attachment { origin: shot() };
        let seen = store.current(&embeds, &issue, &destination()).unwrap();
        let uses = Uses {
            dependencies: vec![(embeds, seen)],
            ..Uses::default()
        };
        let record = CopyRecord {
            instance: "home",
            replica: &replica(),
            copy: &CopyKey {
                key: copy.into(),
                number: Some(1),
            },
            written_fingerprint: Some("w"),
            field_mask: "body".into(),
            source_fingerprint: "f",
            rendering_version: 1,
            rejection_stub: false,
            header_alone: false,
            closed: None,
            uses: &uses,
        };
        store.record_copy(&issue, &destination(), &record).unwrap();
    }

    fn uploaded(store: &mut Sqlite, holder: &Origin, url: &str) {
        let copy = CopyKey {
            key: "secret/shot.png".into(),
            number: Some(31),
        };
        let copy = AttachmentCopy {
            holder,
            copy: &copy,
            url,
        };
        store
            .record_attachment(&shot(), &destination(), &copy)
            .unwrap();
    }

    /// The URL issue `key`'s copy links the attachment by, as its rendering would now.
    fn url(store: &Sqlite, key: &str) -> Option<String> {
        let embeds = Dependency::Attachment { origin: shot() };
        store.current(&embeds, &issue(key), &destination()).unwrap()
    }

    fn is_behind(store: &Sqlite) -> bool {
        store.has_gradual(&repository(), &destination(), 1).unwrap()
    }

    /// Issues 1 and 2 of `acme/widgets`, each with a copy that embeds the attachment, which
    /// has none yet.
    fn embedding(store: &mut Sqlite) {
        let since = Timestamp::UNIX_EPOCH;
        store
            .record_repository(&repository(), "acme/widgets", Visibility::Public, since)
            .unwrap();
        store
            .record_replica(
                &repository(),
                &destination(),
                "home",
                &replica(),
                "widgets",
                Visibility::Private,
                true,
                since,
            )
            .unwrap();
        for (key, number) in [("900001", 1), ("900002", 2)] {
            record(store, key, number, "f", &[]);
            copied(store, key, &format!("copy-{number}"));
        }
        assert!(!is_behind(store));
    }

    /// FJ-30: another object's list holds another copy.
    #[test]
    fn a_copy_an_object_holds_is_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        embedding(&mut store);
        uploaded(&mut store, &issue("900001"), "https://home/attachments/a");
        assert_eq!(
            url(&store, "900001").as_deref(),
            Some("https://home/attachments/a")
        );
        assert_eq!(url(&store, "900002"), None);
        assert!(is_behind(&store));
        copied(&mut store, "900001", "copy-1");
        assert!(!is_behind(&store));
    }

    /// GL-32: a copy the repository holds is every object's of it.
    #[test]
    fn a_copy_the_repository_holds_leaves_all_that_embeds_it_behind() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        embedding(&mut store);
        uploaded(&mut store, &repository(), "https://home/uploads/a");
        copied(&mut store, "900001", "copy-1");
        assert!(is_behind(&store));
        copied(&mut store, "900002", "copy-2");
        assert!(!is_behind(&store));
        let link = Some("https://home/uploads/a");
        assert_eq!(url(&store, "900002").as_deref(), link);
    }

    #[test]
    fn a_copy_goes_with_the_copy_that_holds_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        embedding(&mut store);
        let link = "https://home/attachments/a";
        uploaded(&mut store, &issue("900001"), link);
        // Written again as the copy it is, then as another in its place.
        copied(&mut store, "900001", "copy-1");
        assert_eq!(url(&store, "900001").as_deref(), Some(link));
        copied(&mut store, "900001", "copy-7");
        assert_eq!(url(&store, "900001"), None);

        uploaded(&mut store, &issue("900001"), link);
        store.forget_copy(&issue("900001"), &destination()).unwrap();
        assert_eq!(url(&store, "900001"), None);

        uploaded(&mut store, &repository(), link);
        store.forget_replica(&repository(), &destination()).unwrap();
        let left: i64 = store
            .connection
            .query_row("SELECT count(*) FROM attachment_copies", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(left, 0);
    }

    /// ENG-38, ENG-78: what may have a copy now is rendered again, and nothing else.
    #[test]
    fn only_a_copy_that_keeps_the_source_s_link_is_queued_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        embedding(&mut store);
        uploaded(&mut store, &issue("900001"), "https://home/attachments/a");
        copied(&mut store, "900001", "copy-1");
        let scope = |instance: &str| Scope::Instance {
            instance: instance.into(),
        };
        let attachment = ObjectKind::Attachment;
        assert_eq!(store.requeue(&scope("away"), attachment).unwrap(), 0);
        let replica = Scope::Repository {
            instance: "home".into(),
            key: "17".into(),
        };
        for scope in [scope("home"), replica] {
            assert_eq!(store.requeue(&scope, attachment).unwrap(), 1);
            assert!(is_behind(&store));
            copied(&mut store, "900002", "copy-2");
            assert!(!is_behind(&store));
        }
        let requeued = store.requeue_embedding(&shot(), &destination());
        assert_eq!(requeued.unwrap(), 1);
        assert!(is_behind(&store));
        let other = Origin {
            key: "other".into(),
            ..shot()
        };
        let requeued = store.requeue_embedding(&other, &destination());
        assert_eq!(requeued.unwrap(), 0);
    }

    /// ENG-78: a text that waits for the attachment's copy is concerned with it, and a
    /// release's, which none is copied for, isn't.
    #[test]
    fn a_text_that_waits_for_a_copy_counts_and_a_release_s_doesn_t() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        embedding(&mut store);
        for (kind, seen, concerned) in [
            ("issue", Some(WAITING), 2),
            ("comment", None, 2),
            ("release", None, 1),
        ] {
            let of = |table: &str, set: &str| {
                format!("UPDATE {table} SET kind = ?1{set} WHERE key = '900002'")
            };
            let connection = &store.connection;
            let uses = of("render_dependencies", ", seen = ?2");
            connection.execute(&uses, params![kind, seen]).unwrap();
            connection.execute(&of("copies", ""), [kind]).unwrap();
            let requeued = store.requeue_embedding(&shot(), &destination());
            assert_eq!(requeued.unwrap(), concerned, "{kind}");
        }
    }
}
