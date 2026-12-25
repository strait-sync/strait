// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The sync log: the append-only record of what Strait did to replicas beyond replicating
//! the source, in its own file, `log.sqlite`, so that a backup of the state can leave it out
//! (ST-23). Losing the file loses that history and nothing else: it is created again empty,
//! and sync goes on (ST-30).
//!
//! For a write the sync log records, the entry is committed first, then the destination
//! write, then the sync state (ENG-86): two SQLite files don't commit together, so a crash
//! leaves at worst an entry for a write that didn't happen. An entry records an attempt.

use std::path::Path;

use jiff::Timestamp;
use rusqlite::{Connection, params};
use strait_sdk::model::{ObjectKind, Origin};

/// Each version's step, in order: a file at version `n` has run the first `n`.
const MIGRATIONS: [&str; 1] = [V1];

/// One table, appended to and never updated (ST-24).
const V1: &str = "
CREATE TABLE entries (
    id INTEGER PRIMARY KEY,
    at TEXT NOT NULL,
    kind TEXT NOT NULL,
    origin_instance TEXT,
    origin_kind TEXT,
    origin_key TEXT,
    sync TEXT,
    destination TEXT,
    copy_key TEXT,
    scope TEXT,
    ref TEXT,
    field TEXT,
    before TEXT,
    after TEXT,
    content TEXT,
    actor TEXT,
    after_crash INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX entries_origin ON entries (origin_instance, origin_kind, origin_key);
";

/// What an entry records (ST-25). Kind names are part of the versioned control surface
/// (`strait log --kind`), so they are spelled here once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Strait overwrote drift on a replica; marked "after a crash" when it follows an
    /// interrupted write.
    Correction,
    NativeObjectFound,
    /// A loss that depends on the object's value, one entry per object (ENG-39).
    Degraded,
    FailedEscape,
    Halted,
    Rejected,
    Cleared,
    Condition,
    Gap,
    Capability,
    /// Kept tips deleted by `strait refs purge` (GIT-19).
    RefPurge,
    Handover,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Correction => "correction",
            Kind::NativeObjectFound => "native object found",
            Kind::Degraded => "degraded",
            Kind::FailedEscape => "failed escape",
            Kind::Halted => "halted",
            Kind::Rejected => "rejected",
            Kind::Cleared => "cleared",
            Kind::Condition => "condition",
            Kind::Gap => "gap",
            Kind::Capability => "capability",
            Kind::RefPurge => "ref purge",
            Kind::Handover => "handover",
        }
    }

    fn parse(text: &str) -> Option<Kind> {
        [
            Kind::Correction,
            Kind::NativeObjectFound,
            Kind::Degraded,
            Kind::FailedEscape,
            Kind::Halted,
            Kind::Rejected,
            Kind::Cleared,
            Kind::Condition,
            Kind::Gap,
            Kind::Capability,
            Kind::RefPurge,
            Kind::Handover,
        ]
        .into_iter()
        .find(|kind| kind.as_str() == text)
    }
}

/// The copy an entry is about: a destination of a sync, and the object's key there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyOf {
    pub sync: String,
    pub destination: String,
    /// None for a copy the destination refused to create.
    pub key: Option<String>,
}

/// One entry (ST-24). What it names depends on its kind: a ref correction names the ref,
/// the destination's tip it overwrote as `before` and the source's as `after`, absent for a
/// deletion; a `degraded` entry names the field; a `native object found` entry of a label or a
/// milestone kept for native objects names its kind, and those objects as `before`, each by its
/// kind and number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub at: Timestamp,
    pub kind: Kind,
    pub origin: Option<Origin>,
    pub copy: Option<CopyOf>,
    /// A capability scope or another condition scope, instead of an object.
    pub scope: Option<String>,
    /// The Git ref, for an entry about one.
    pub r#ref: Option<String>,
    /// The field, for a `degraded`, a `rejected` or a `cleared` entry, or the kind of a kept copy.
    pub field: Option<String>,
    /// The fingerprint or the commit before, the outcome a `cleared` rejection had, or the native
    /// objects a copy is kept for.
    pub before: Option<String>,
    /// The fingerprint or the commit after, or the outcome of a `rejected` entry.
    pub after: Option<String>,
    /// The overwritten content, if any.
    pub content: Option<String>,
    /// Who made the change, when the forge attributes it.
    pub actor: Option<String>,
    /// A correction that follows a write a crash interrupted.
    pub after_crash: bool,
}

impl Entry {
    /// An entry of `kind` at `at`, naming nothing yet.
    pub fn new(kind: Kind, at: Timestamp) -> Entry {
        Entry {
            at,
            kind,
            origin: None,
            copy: None,
            scope: None,
            r#ref: None,
            field: None,
            before: None,
            after: None,
            content: None,
            actor: None,
            after_crash: false,
        }
    }
}

/// An entry as the log holds it, with its id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Logged {
    pub id: i64,
    pub entry: Entry,
}

/// The open sync log.
pub struct SyncLog {
    connection: Connection,
}

impl SyncLog {
    /// Opens `log.sqlite`, creating it empty if it is gone (ST-30).
    pub fn open(path: &Path) -> rusqlite::Result<SyncLog> {
        let mut connection = Connection::open(path)?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        migrate(&mut connection)?;
        Ok(SyncLog { connection })
    }

    /// Appends an entry, committed when this returns, and returns its id.
    pub fn append(&mut self, entry: &Entry) -> rusqlite::Result<i64> {
        let origin = entry.origin.as_ref();
        let copy = entry.copy.as_ref();
        self.connection.execute(
            "INSERT INTO entries (at, kind, origin_instance, origin_kind, origin_key,
                                  sync, destination, copy_key, scope, ref, field,
                                  before, after, content, actor, after_crash)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                entry.at.to_string(),
                entry.kind.as_str(),
                origin.map(|origin| &origin.instance),
                origin.map(|origin| origin.kind.as_str()),
                origin.map(|origin| &origin.key),
                copy.map(|copy| &copy.sync),
                copy.map(|copy| &copy.destination),
                copy.and_then(|copy| copy.key.as_ref()),
                entry.scope,
                entry.r#ref,
                entry.field,
                entry.before,
                entry.after,
                entry.content,
                entry.actor,
                entry.after_crash,
            ],
        )?;
        Ok(self.connection.last_insert_rowid())
    }

    /// Whether an entry of `kind` names `scope` and `field`: a loss recorded once per
    /// capability scope is recorded only if none is (ADR 0014).
    pub fn has_scoped(&self, kind: Kind, scope: &str, field: &str) -> rusqlite::Result<bool> {
        self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM entries WHERE kind = ?1 AND scope = ?2 AND field = ?3)",
            rusqlite::params![kind.as_str(), scope, field],
            |row| row.get(0),
        )
    }

    /// Whether an entry says that `copy`, of an object of `kind`, holds `field` degraded, alone
    /// or among others.
    pub fn has_degraded(
        &self,
        kind: ObjectKind,
        copy: &CopyOf,
        field: &str,
    ) -> rusqlite::Result<bool> {
        self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM entries
                             WHERE kind = ?1 AND sync = ?2 AND destination = ?3
                               AND copy_key = ?4 AND origin_kind = ?5
                               AND instr(', ' || field || ', ', ', ' || ?6 || ', ') > 0)",
            params![
                Kind::Degraded.as_str(),
                copy.sync,
                copy.destination,
                copy.key,
                kind.as_str(),
                field,
            ],
            |row| row.get(0),
        )
    }

    /// Every entry, oldest first.
    pub fn entries(&self) -> rusqlite::Result<Vec<Logged>> {
        let mut statement = self.connection.prepare(
            "SELECT id, at, kind, origin_instance, origin_kind, origin_key,
                    sync, destination, copy_key, scope, ref, field,
                    before, after, content, actor, after_crash
             FROM entries ORDER BY id",
        )?;
        statement
            .query_map([], |row| {
                let invalid = |column: usize| {
                    rusqlite::Error::InvalidColumnType(
                        column,
                        "entries".into(),
                        rusqlite::types::Type::Text,
                    )
                };
                let at: String = row.get(1)?;
                let kind: String = row.get(2)?;
                let origin = match (
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ) {
                    (Some(instance), Some(kind), Some(key)) => Some(Origin {
                        instance,
                        kind: ObjectKind::parse(&kind).ok_or_else(|| invalid(4))?,
                        key,
                    }),
                    _ => None,
                };
                let copy = match (
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                ) {
                    (Some(sync), Some(destination)) => Some(CopyOf {
                        sync,
                        destination,
                        key: row.get(8)?,
                    }),
                    _ => None,
                };
                Ok(Logged {
                    id: row.get(0)?,
                    entry: Entry {
                        at: at.parse().map_err(|_| invalid(1))?,
                        kind: Kind::parse(&kind).ok_or_else(|| invalid(2))?,
                        origin,
                        copy,
                        scope: row.get(9)?,
                        r#ref: row.get(10)?,
                        field: row.get(11)?,
                        before: row.get(12)?,
                        after: row.get(13)?,
                        content: row.get(14)?,
                        actor: row.get(15)?,
                        after_crash: row.get(16)?,
                    },
                })
            })?
            .collect()
    }
}

fn migrate(connection: &mut Connection) -> rusqlite::Result<()> {
    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let done = usize::try_from(version).unwrap_or(0);
    if done >= MIGRATIONS.len() {
        return Ok(());
    }
    let transaction = connection.transaction()?;
    for step in &MIGRATIONS[done..] {
        transaction.execute_batch(step)?;
    }
    transaction.pragma_update(None, "user_version", MIGRATIONS.len() as i64)?;
    transaction.commit()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn correction(at: i64) -> Entry {
        Entry {
            origin: Some(Origin {
                instance: "alpha".into(),
                kind: ObjectKind::Repository,
                key: "7".into(),
            }),
            copy: Some(CopyOf {
                sync: "main".into(),
                destination: "home".into(),
                key: Some("12".into()),
            }),
            r#ref: Some("refs/heads/main".into()),
            before: Some("a".repeat(40)),
            after: Some("b".repeat(40)),
            after_crash: true,
            ..Entry::new(Kind::Correction, Timestamp::from_second(at).unwrap())
        }
    }

    #[test]
    fn entries_are_appended_and_read_back_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.sqlite");
        let mut log = SyncLog::open(&path).unwrap();
        let first = log.append(&correction(1_000)).unwrap();
        let degraded = Entry {
            field: Some("signpost".into()),
            ..Entry::new(Kind::Degraded, Timestamp::from_second(2_000).unwrap())
        };
        let second = log.append(&degraded).unwrap();
        assert!(second > first);
        drop(log);

        let log = SyncLog::open(&path).unwrap();
        let entries = log.entries().unwrap();
        assert_eq!(
            entries,
            [
                Logged {
                    id: first,
                    entry: correction(1_000)
                },
                Logged {
                    id: second,
                    entry: degraded
                }
            ]
        );
    }

    #[test]
    fn a_field_a_copy_holds_degraded_is_found_for_that_copy_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = SyncLog::open(&dir.path().join("log.sqlite")).unwrap();
        let of = |kind, key: &str| Entry {
            origin: Some(Origin {
                instance: "alpha".into(),
                kind,
                key: "7".into(),
            }),
            copy: Some(CopyOf {
                key: Some(key.into()),
                ..correction(0).copy.unwrap()
            }),
            field: Some("name, color".into()),
            ..Entry::new(Kind::Degraded, Timestamp::from_second(1_000).unwrap())
        };
        let label = of(ObjectKind::Label, "12");
        log.append(&label).unwrap();
        // Another kind's copy may have the same key.
        let milestone = of(ObjectKind::Milestone, "13");
        log.append(&milestone).unwrap();
        let told = |entry: &Entry, field| {
            let origin = entry.origin.as_ref().unwrap();
            let copy = entry.copy.as_ref().unwrap();
            log.has_degraded(origin.kind, copy, field).unwrap()
        };
        assert!(told(&label, "name") && told(&label, "color"));
        assert!(!told(&label, "description") && !told(&label, "nam"));
        assert!(!told(&of(ObjectKind::Label, "13"), "name"));
    }

    #[test]
    fn a_lost_log_is_created_again_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.sqlite");
        let mut log = SyncLog::open(&path).unwrap();
        log.append(&correction(1_000)).unwrap();
        drop(log);
        for file in ["log.sqlite", "log.sqlite-wal", "log.sqlite-shm"] {
            let _ = std::fs::remove_file(dir.path().join(file));
        }
        let mut log = SyncLog::open(&path).unwrap();
        assert!(log.entries().unwrap().is_empty());
        log.append(&correction(2_000)).unwrap();
        assert_eq!(log.entries().unwrap().len(), 1);
    }

    #[test]
    fn kind_names_round_trip() {
        for kind in [
            Kind::Correction,
            Kind::NativeObjectFound,
            Kind::Degraded,
            Kind::FailedEscape,
            Kind::Halted,
            Kind::Rejected,
            Kind::Cleared,
            Kind::Condition,
            Kind::Gap,
            Kind::Capability,
            Kind::RefPurge,
            Kind::Handover,
        ] {
            assert_eq!(Kind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(Kind::RefPurge.as_str(), "ref purge");
    }
}
