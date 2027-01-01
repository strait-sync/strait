// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The state's schema, version by version: one ordered history across every table group
//! (ST-1).

mod first;

use first::*;

/// Each version's step, in order: a file at version `n` has run the first `n` (ST-1).
pub(super) const MIGRATIONS: [&str; 33] = [
    V1, V2, V3, V4, V5, V6, V7, V8, V9, V10, V11, V12, V13, V14, V15, V16, V17, V18, V19, V20, V21,
    V22, V23, V24, V25, V26, V27, V28, V29, V30, V31, V32, V33,
];

/// Capabilities at finer scopes (ADR 0014, ADR 0016): each row's token scopes, for a
/// refusal that named them, and the hash of the probe result it was recorded with, none for
/// a row before it, which takes the next probe's; each scope's last probe result and its
/// hash, none for a scope known without a probe (ST-16).
pub(super) const V16: &str = "
ALTER TABLE capabilities ADD COLUMN lacking TEXT;
ALTER TABLE capabilities ADD COLUMN probe_hash TEXT;
CREATE TABLE probes (
    scope TEXT PRIMARY KEY,
    hash TEXT,
    result TEXT,
    at TEXT NOT NULL
);
";

/// What destinations refused, and how it is retried (ST-8, ST-15). `rejections` holds the
/// copies, each with the outcome and the keys it was refused at; `probes` is the hash of
/// each capability scope's probe result, as JSON. `unavailable_attempts` counts a copy's
/// `unavailable`s in a row (ENG-14). `refused_refs` holds the refs a hook refused, with the
/// source value they were refused at, none for a deletion, and no `config` once a person
/// asked to try them again (GIT-33). A copy that is the stub of a rejected issue is marked,
/// so that it stays queued until the issue is written. `authority.settings` is the
/// fingerprint of the settings a replica last took, none for one an earlier release wrote.
pub(super) const V17: &str = "
CREATE TABLE rejections (
    instance TEXT NOT NULL,
    kind TEXT NOT NULL,
    key TEXT NOT NULL,
    sync TEXT NOT NULL,
    destination TEXT NOT NULL,
    repository TEXT NOT NULL,
    outcome TEXT NOT NULL,
    field TEXT,
    source_fingerprint TEXT NOT NULL,
    rendering_version INTEGER NOT NULL,
    connector_version TEXT NOT NULL,
    probes TEXT NOT NULL,
    config TEXT NOT NULL,
    first TEXT NOT NULL,
    last TEXT NOT NULL,
    stub_refused INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (instance, kind, key, sync, destination)
);
CREATE INDEX rejections_repository ON rejections (instance, repository, sync, destination);
CREATE TABLE unavailable_attempts (
    instance TEXT NOT NULL,
    kind TEXT NOT NULL,
    key TEXT NOT NULL,
    sync TEXT NOT NULL,
    destination TEXT NOT NULL,
    attempts INTEGER NOT NULL,
    PRIMARY KEY (instance, kind, key, sync, destination)
);
CREATE TABLE refused_refs (
    instance TEXT NOT NULL,
    repository TEXT NOT NULL,
    sync TEXT NOT NULL,
    destination TEXT NOT NULL,
    name TEXT NOT NULL,
    source TEXT,
    config TEXT,
    first TEXT NOT NULL,
    last TEXT NOT NULL,
    PRIMARY KEY (instance, repository, sync, destination, name)
);
ALTER TABLE copies ADD COLUMN rejection_stub INTEGER NOT NULL DEFAULT 0;
ALTER TABLE authority ADD COLUMN settings TEXT;
";

/// The issues with no copy on a destination that leave their number free there, rather than
/// to a stub (ENG-81, ENG-92): one the destination refused, still queued, or one `deleted` at
/// the source, which isn't. None before it: no destination gave issues their source's number.
pub(super) const V18: &str = "
CREATE TABLE issue_gaps (
    instance TEXT NOT NULL,
    issue TEXT NOT NULL,
    sync TEXT NOT NULL,
    destination TEXT NOT NULL,
    deleted INTEGER NOT NULL,
    PRIMARY KEY (instance, issue, sync, destination)
);
";

/// Whether the destination refused to narrow a halted replica (ENG-61): as it did for each
/// one an earlier release halted, for that alone.
pub(super) const V19: &str = "
ALTER TABLE authority ADD COLUMN narrowing_refused INTEGER NOT NULL DEFAULT 0;
UPDATE authority SET narrowing_refused = 1 WHERE state = 'halted';
";

/// What each copy's last rendering used, with what it came to then (ST-10, ENG-54): nothing
/// yet of the copies an earlier release wrote, which this one renders again. A copy's go with
/// it, whatever forgets it. Whether the source reported an object not found since it was last
/// read: a copy of it can't be rendered again. And the repository each full name leads to, a
/// former one included: none yet for a name two repositories have in the state, one of which
/// was renamed since it was read, until the next sweep reads which has it.
pub(super) const V20: &str = "
ALTER TABLE objects ADD COLUMN gone INTEGER NOT NULL DEFAULT 0;
ALTER TABLE copies ADD COLUMN source_name TEXT;
CREATE TABLE render_dependencies (
    instance TEXT NOT NULL,
    kind TEXT NOT NULL,
    key TEXT NOT NULL,
    sync TEXT NOT NULL,
    destination TEXT NOT NULL,
    target TEXT NOT NULL,
    target_instance TEXT NOT NULL,
    target_key TEXT NOT NULL,
    number INTEGER NOT NULL,
    seen TEXT,
    PRIMARY KEY (instance, kind, key, sync, destination, target, target_instance, target_key,
                 number)
) WITHOUT ROWID;
CREATE TRIGGER forgotten_copy AFTER DELETE ON copies BEGIN
    DELETE FROM render_dependencies
     WHERE instance = old.instance AND kind = old.kind AND key = old.key
       AND sync = old.sync AND destination = old.destination;
END;
CREATE TABLE repository_names (
    instance TEXT NOT NULL,
    name TEXT NOT NULL,
    repository TEXT NOT NULL,
    PRIMARY KEY (instance, name)
);
INSERT INTO repository_names (instance, name, repository)
SELECT instance, lower(name), min(key) FROM objects
 WHERE kind = 'repository' AND name IS NOT NULL
 GROUP BY instance, lower(name) HAVING count(*) = 1;
";

/// Relations between issues (ST-9), each keyed by the sync that read it, whose token alone is
/// known to see both ends, its kind and its ends, on one instance; where the issue at an end of
/// one is on the source, for an issue the state may not hold; and, per copy of an issue, the
/// relations its body shows, which go with the copy whatever forgets it. An
/// issue shows each relation it is an end of, a duplicate's original aside (ENG-49):
/// `shown_relations` has a row per relation and issue that shows it. `issue_places` says where
/// each issue is, by what the state holds of it first. Nothing yet of a state an earlier
/// release wrote: its issues are read again, with their relations. That is one listing a
/// repository, for the first sync that reads it, so an issue several syncs copy is left behind
/// for each to read.
pub(super) const V21: &str = "
CREATE TABLE relations (
    instance TEXT NOT NULL,
    sync TEXT NOT NULL,
    kind TEXT NOT NULL,
    from_key TEXT NOT NULL,
    to_key TEXT NOT NULL,
    PRIMARY KEY (instance, sync, kind, from_key, to_key)
) WITHOUT ROWID;
CREATE INDEX relations_from ON relations (instance, from_key, sync);
CREATE INDEX relations_to ON relations (instance, to_key, sync);
CREATE TABLE relation_ends (
    instance TEXT NOT NULL,
    issue TEXT NOT NULL,
    repository TEXT NOT NULL,
    name TEXT NOT NULL,
    number INTEGER NOT NULL,
    PRIMARY KEY (instance, issue)
) WITHOUT ROWID;
CREATE TABLE relation_copies (
    instance TEXT NOT NULL,
    issue TEXT NOT NULL,
    sync TEXT NOT NULL,
    destination TEXT NOT NULL,
    kind TEXT NOT NULL,
    from_key TEXT NOT NULL,
    to_key TEXT NOT NULL,
    PRIMARY KEY (instance, issue, sync, destination, kind, from_key, to_key)
) WITHOUT ROWID;
CREATE TRIGGER forgotten_issue_copy AFTER DELETE ON copies WHEN old.kind = 'issue' BEGIN
    DELETE FROM relation_copies
     WHERE instance = old.instance AND issue = old.key
       AND sync = old.sync AND destination = old.destination;
END;
CREATE VIEW shown_relations AS
SELECT instance, sync, from_key AS issue, kind, from_key, to_key FROM relations
UNION ALL
SELECT instance, sync, to_key AS issue, kind, from_key, to_key FROM relations
 WHERE kind <> 'duplicate_of';
CREATE VIEW issue_places AS
SELECT o.instance, o.key AS issue, o.repository, r.name, o.number
  FROM objects o JOIN objects r
    ON r.instance = o.instance AND r.kind = 'repository' AND r.key = o.repository
 WHERE o.kind = 'issue' AND o.number IS NOT NULL AND r.name IS NOT NULL
UNION ALL
SELECT e.instance, e.issue, e.repository, coalesce(r.name, e.name), e.number
  FROM relation_ends e LEFT JOIN objects r
    ON r.instance = e.instance AND r.kind = 'repository' AND r.key = e.repository
 WHERE NOT EXISTS (SELECT 1 FROM objects o JOIN objects held
                       ON held.instance = o.instance AND held.kind = 'repository'
                      AND held.key = o.repository
                    WHERE o.instance = e.instance AND o.kind = 'issue' AND o.key = e.issue
                      AND o.number IS NOT NULL AND held.name IS NOT NULL);
UPDATE copies SET source_fingerprint = NULL
 WHERE kind = 'issue'
   AND EXISTS (SELECT 1 FROM copies other
                WHERE other.instance = copies.instance AND other.kind = 'issue'
                  AND other.key = copies.key AND other.sync <> copies.sync);
";

/// Releases (SCOPE-18): the tag each is on, by its full ref name, and the one its copy was
/// created on, which no write changes; and the objects whose copies go though the source
/// still has them, a release turned back into a draft or an asset its release no longer lists
/// (ENG-76).
pub(super) const V22: &str = "
ALTER TABLE objects ADD COLUMN tag TEXT;
ALTER TABLE objects ADD COLUMN withdrawn INTEGER NOT NULL DEFAULT 0;
ALTER TABLE copies ADD COLUMN tag TEXT;
CREATE INDEX objects_tag ON objects (instance, repository, tag) WHERE tag IS NOT NULL;
";

/// The copies of attachments (SCOPE-20, ST-9), each held by the copy of an issue or of a comment,
/// or by a replica: they go with it, and so once another copy takes its place. A body names an
/// attachment once it is rendered again: what embeds one is found by it.
pub(super) const V23: &str = "
CREATE TABLE attachment_copies (
    instance TEXT NOT NULL,
    key TEXT NOT NULL,
    sync TEXT NOT NULL,
    destination TEXT NOT NULL,
    holder_kind TEXT NOT NULL,
    holder TEXT NOT NULL,
    copy_key TEXT NOT NULL,
    copy_number INTEGER,
    url TEXT NOT NULL,
    PRIMARY KEY (instance, key, sync, destination, holder_kind, holder)
) WITHOUT ROWID;
CREATE INDEX attachment_copies_holder ON attachment_copies (instance, holder_kind, holder);
CREATE INDEX render_dependencies_attachment ON render_dependencies (target_instance, target_key)
 WHERE target = 'attachment';
CREATE TRIGGER forgotten_holder AFTER DELETE ON copies BEGIN
    DELETE FROM attachment_copies
     WHERE instance = old.instance AND holder_kind = old.kind AND holder = old.key
       AND sync = old.sync AND destination = old.destination;
END;
CREATE TRIGGER replaced_holder AFTER UPDATE OF copy_key ON copies
 WHEN new.copy_key <> old.copy_key BEGIN
    DELETE FROM attachment_copies
     WHERE instance = old.instance AND holder_kind = old.kind AND holder = old.key
       AND sync = old.sync AND destination = old.destination;
END;
";

/// Tombstones (ST-6): what became of an object its source no longer has, and where the
/// successor of a transferred issue was found. `issue_places` says where a successor the state
/// holds nothing else of is. Nothing yet of a state an earlier release wrote: an issue it knew
/// was gone counts as one the source should have, and is confirmed as any other missing one.
pub(super) const V24: &str = "
CREATE TABLE tombstones (
    instance TEXT NOT NULL,
    kind TEXT NOT NULL,
    key TEXT NOT NULL,
    recorded_at TEXT NOT NULL,
    successor TEXT,
    repository TEXT,
    name TEXT,
    number INTEGER,
    PRIMARY KEY (instance, kind, key)
) WITHOUT ROWID;
CREATE INDEX tombstones_successor ON tombstones (instance, successor)
 WHERE successor IS NOT NULL;
DROP VIEW issue_places;
CREATE VIEW issue_places AS
SELECT o.instance, o.key AS issue, o.repository, r.name, o.number
  FROM objects o JOIN objects r
    ON r.instance = o.instance AND r.kind = 'repository' AND r.key = o.repository
 WHERE o.kind = 'issue' AND o.number IS NOT NULL AND r.name IS NOT NULL
UNION ALL
SELECT e.instance, e.issue, e.repository, coalesce(r.name, e.name), e.number
  FROM relation_ends e LEFT JOIN objects r
    ON r.instance = e.instance AND r.kind = 'repository' AND r.key = e.repository
 WHERE NOT EXISTS (SELECT 1 FROM objects o JOIN objects held
                       ON held.instance = o.instance AND held.kind = 'repository'
                      AND held.key = o.repository
                    WHERE o.instance = e.instance AND o.kind = 'issue' AND o.key = e.issue
                      AND o.number IS NOT NULL AND held.name IS NOT NULL)
UNION ALL
SELECT t.instance, t.successor, t.repository, coalesce(r.name, t.name), t.number
  FROM tombstones t LEFT JOIN objects r
    ON r.instance = t.instance AND r.kind = 'repository' AND r.key = t.repository
 WHERE t.successor IS NOT NULL
   AND NOT EXISTS (SELECT 1 FROM relation_ends e
                    WHERE e.instance = t.instance AND e.issue = t.successor)
   AND NOT EXISTS (SELECT 1 FROM objects o JOIN objects held
                       ON held.instance = o.instance AND held.kind = 'repository'
                      AND held.key = o.repository
                    WHERE o.instance = t.instance AND o.kind = 'issue' AND o.key = t.successor
                      AND o.number IS NOT NULL AND held.name IS NOT NULL);
";

/// Deletions of the kinds other than issues (ENG-73 to ENG-75). `gone` tells, of a withdrawn
/// object, one its source no longer has from a release turned back into a draft. The copies of a
/// withdrawn object are `pending-delete` as long as their rows stand, and nothing says what they
/// hold: should it come back, each is read before it is written. `kept_as` is the hash of the name
/// of a label or a milestone kept for native objects, and `checked_at` when they were last listed.
/// An earlier version left as they were the copies of what it found gone, a comment's whatever its
/// repository answered: each is behind now, so that the source is asked again.
pub(super) const V25: &str = "
ALTER TABLE copies ADD COLUMN kept_as TEXT;
ALTER TABLE copies ADD COLUMN checked_at TEXT;
CREATE INDEX copies_kept ON copies (kept_as) WHERE kept_as IS NOT NULL;
CREATE INDEX copies_copy ON copies (copy_instance, kind, copy_key);
CREATE INDEX objects_withdrawn ON objects (instance, repository, kind) WHERE withdrawn;
CREATE TRIGGER withdrawn_object AFTER UPDATE OF withdrawn ON objects
 WHEN new.withdrawn AND NOT old.withdrawn BEGIN
    UPDATE copies SET status = 'pending-delete', written_fingerprint = NULL
     WHERE instance = new.instance AND kind = new.kind AND key = new.key;
END;
CREATE TRIGGER returned_object AFTER UPDATE OF withdrawn ON objects
 WHEN old.withdrawn AND NOT new.withdrawn BEGIN
    UPDATE copies SET status = 'written', kept_as = NULL, checked_at = NULL
     WHERE instance = new.instance AND kind = new.kind AND key = new.key;
END;
UPDATE copies SET status = 'pending-delete', written_fingerprint = NULL
 WHERE EXISTS (SELECT 1 FROM objects o
                WHERE o.instance = copies.instance AND o.kind = copies.kind
                  AND o.key = copies.key AND o.withdrawn);
UPDATE copies SET written_fingerprint = NULL
 WHERE kind IN ('comment', 'label', 'milestone', 'release')
   AND EXISTS (SELECT 1 FROM objects o
                WHERE o.instance = copies.instance AND o.kind = copies.kind
                  AND o.key = copies.key AND o.gone);
UPDATE objects SET gone = 0;
";

/// When each issue was last updated, in seconds, as of the last listing that read it with its
/// comments: what the reconciliation pass compares with the stamps it lists (ST-6, ENG-11).
/// None for those an earlier release read, which take the stamp the first pass lists.
pub(super) const V26: &str = "
ALTER TABLE objects ADD COLUMN updated_at INTEGER;
";

/// What re-renders the copies that name an Actor as they were (ST-11, ST-22): how many times
/// each Actor's login or kind changed, and when it last did, in seconds; and for each copy, the
/// revision of the Actors it names, but for those that never changed. `missing_at` is when the
/// source was found to have no such account any more, until a read of an object crediting the
/// Actor says what became of it; `unread` counts the reads that failed to, so that each is of
/// another object. `check_after` leaves an Actor out of the checks until then.
/// The Actors of an object take the order the source gave them, which the rows an earlier
/// release wrote are in already.
pub(super) const V27: &str = "
ALTER TABLE actors ADD COLUMN revision INTEGER NOT NULL DEFAULT 0;
ALTER TABLE actors ADD COLUMN changed_at INTEGER;
ALTER TABLE actors ADD COLUMN missing_at INTEGER;
ALTER TABLE actors ADD COLUMN unread INTEGER NOT NULL DEFAULT 0;
ALTER TABLE actors ADD COLUMN check_after INTEGER;
CREATE INDEX actors_changed ON actors (instance, id) WHERE revision > 0;
CREATE INDEX actors_missing ON actors (instance, id) WHERE missing_at IS NOT NULL;
ALTER TABLE object_actors ADD COLUMN position INTEGER NOT NULL DEFAULT 0;
UPDATE object_actors SET position = rowid;
CREATE TABLE copy_actors (
    instance TEXT NOT NULL,
    kind TEXT NOT NULL,
    key TEXT NOT NULL,
    sync TEXT NOT NULL,
    destination TEXT NOT NULL,
    actor INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    PRIMARY KEY (instance, kind, key, sync, destination, actor)
) WITHOUT ROWID;
CREATE TRIGGER forgotten_names AFTER DELETE ON copies BEGIN
    DELETE FROM copy_actors
     WHERE instance = old.instance AND kind = old.kind AND key = old.key
       AND sync = old.sync AND destination = old.destination;
END;
";

/// The neutralisation technique in use per syntax, a capability row each, with the instance's
/// version it was picked for (NEU-20), which one row for all of them stood for before; and the
/// last proof of each instance's scratch namespace: the connector's version and the instance's
/// it ran on, why it failed, if it did, and the syntaxes it proved, as JSON (NEU-19, ST-16).
pub(super) const V28: &str = "
ALTER TABLE capabilities ADD COLUMN version TEXT;
DELETE FROM capabilities WHERE capability = 'neutralisation';
CREATE TABLE scratch_proofs (
    instance TEXT PRIMARY KEY,
    namespace TEXT NOT NULL,
    connector TEXT NOT NULL,
    version TEXT NOT NULL,
    failure TEXT,
    proven TEXT NOT NULL,
    at TEXT NOT NULL
);
";

/// The creates and the uploads sent whose result isn't recorded (ENG-83, ENG-85), each with what
/// tells its copy on the destination: when it was first sent, and last, by which of Strait's
/// accounts, the fingerprint of the fields sent, and a replica's path. `holder` is what holds an
/// attachment's copy, empty for any other object. A row goes in the transaction that records the
/// copy; with the replica it is in; and, for an attachment, with the copy that was to hold it.
/// `writing_since` is when the update of a `writing` copy was sent (ENG-84).
pub(super) const V29: &str = "
CREATE TABLE pending_creates (
    instance TEXT NOT NULL,
    kind TEXT NOT NULL,
    key TEXT NOT NULL,
    sync TEXT NOT NULL,
    destination TEXT NOT NULL,
    holder_kind TEXT NOT NULL,
    holder TEXT NOT NULL,
    repository TEXT NOT NULL,
    since TEXT NOT NULL,
    sent TEXT NOT NULL,
    account INTEGER,
    login TEXT,
    fingerprint TEXT,
    field_mask TEXT NOT NULL,
    rejection_stub INTEGER NOT NULL,
    owner TEXT,
    name TEXT,
    PRIMARY KEY (instance, kind, key, sync, destination, holder_kind, holder)
);
CREATE INDEX pending_creates_repository ON pending_creates (instance, repository, kind);
ALTER TABLE copies ADD COLUMN writing_since TEXT;
CREATE TRIGGER created_copy AFTER INSERT ON copies BEGIN
    DELETE FROM pending_creates
     WHERE instance = new.instance AND kind = new.kind AND key = new.key
       AND sync = new.sync AND destination = new.destination AND holder_kind = '';
END;
CREATE TRIGGER created_copy_again AFTER UPDATE OF copy_key ON copies BEGIN
    DELETE FROM pending_creates
     WHERE instance = new.instance AND kind = new.kind AND key = new.key
       AND sync = new.sync AND destination = new.destination AND holder_kind = '';
END;
CREATE TRIGGER uploaded_attachment AFTER INSERT ON attachment_copies BEGIN
    DELETE FROM pending_creates
     WHERE instance = new.instance AND kind = 'attachment' AND key = new.key
       AND sync = new.sync AND destination = new.destination
       AND holder_kind = new.holder_kind AND holder = new.holder;
END;
CREATE TRIGGER forgotten_upload AFTER DELETE ON copies BEGIN
    DELETE FROM pending_creates
     WHERE instance = old.instance AND sync = old.sync AND destination = old.destination
       AND ((holder_kind = old.kind AND holder = old.key)
            OR (old.kind = 'repository' AND repository = old.key));
END;
CREATE TRIGGER replaced_upload AFTER UPDATE OF copy_key ON copies
 WHEN new.copy_key <> old.copy_key BEGIN
    DELETE FROM pending_creates
     WHERE instance = old.instance AND sync = old.sync AND destination = old.destination
       AND holder_kind = old.kind AND holder = old.key;
END;
";

/// The account behind each credential: the one it resolved to at first use, or the last one
/// a person accepted, and every account Strait has written as on each instance, by its id and
/// login, as `find` looks for them (ST-17, ADR 0010). A credential used before has the account
/// its budgets were last shared by, so that one replaced along with the upgrade is noticed.
pub(super) const V30: &str = "
CREATE TABLE credential_accounts (
    instance TEXT NOT NULL,
    credential TEXT NOT NULL,
    account TEXT NOT NULL,
    found TEXT,
    found_at TEXT,
    PRIMARY KEY (instance, credential)
);
INSERT INTO credential_accounts (instance, credential, account)
SELECT instance, credential, account FROM budget_accounts;
CREATE TABLE written_as (
    instance TEXT NOT NULL,
    account INTEGER NOT NULL,
    login TEXT NOT NULL,
    PRIMARY KEY (instance, account)
);
";

/// The namespaces whose instance is stale: earlier releases kept the one the first load of a
/// file named, even once the file was corrected, and a load refuses to change a known one
/// (CLI-12). One whose replicas are elsewhere is forgotten, and the next probe records it anew.
pub(super) const V31: &str = "
UPDATE config_syncs SET source_id = NULL, source_node_id = NULL
 WHERE EXISTS (SELECT 1 FROM copies
                WHERE copies.kind = 'repository' AND copies.sync = config_syncs.key
                  AND copies.instance <> config_syncs.source_instance);
UPDATE config_destinations SET namespace_id = NULL, node_id = NULL
 WHERE EXISTS (SELECT 1 FROM copies
                WHERE copies.kind = 'repository' AND copies.sync = config_destinations.sync
                  AND copies.destination = config_destinations.key
                  AND copies.copy_instance <> config_destinations.instance);
";

/// Whether a milestone's copy is closed on its destination, none where nothing says: one an
/// earlier release wrote, or one whose last write got no answer. A destination that takes no
/// closed milestone on an issue is asked (GL-37).
pub(super) const V32: &str = "
ALTER TABLE copies ADD COLUMN closed INTEGER;
CREATE INDEX render_dependencies_milestone ON render_dependencies (target_instance, target_key)
 WHERE target IN ('milestone', 'open_milestone');
";

/// How far each sync's detection read its source namespace, by its login, and when its relation
/// probe and its collection listing are next due (ENG-10, ENG-19, ST-14, ST-18). The syncs of a
/// namespace shared one of each before, and every one goes on from there. Each sync gets those
/// of every namespace: the instance and the login the state has for it may be stale, 0.0.3
/// having kept the first ones its file named, and what is under another's is never read.
pub(super) const V33: &str = "
CREATE TABLE detection_cursors (
    sync TEXT NOT NULL,
    instance TEXT NOT NULL,
    login TEXT NOT NULL,
    blob BLOB NOT NULL,
    PRIMARY KEY (sync, instance, login)
);
INSERT INTO detection_cursors (sync, instance, login, blob)
SELECT config_syncs.key, cursors.instance, cursors.scope, cursors.blob
  FROM cursors CROSS JOIN config_syncs
 WHERE cursors.kind = 'repository';
DELETE FROM cursors WHERE kind = 'repository';
INSERT INTO schedule (instance, scope, slot, due)
SELECT schedule.instance, config_syncs.key || '/' || schedule.scope, schedule.slot, schedule.due
  FROM schedule CROSS JOIN config_syncs
 WHERE schedule.slot IN ('relation_probe', 'collection_listing');
DELETE FROM schedule
 WHERE slot IN ('relation_probe', 'collection_listing')
   AND instr(scope, '/') = 0;
";

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use rusqlite::Connection;
    use strait_sdk::model::{Actor, ActorKind, ObjectKind};
    use strait_sdk::protocol::Cursor;

    use super::*;
    use crate::store::sqlite::Sqlite;
    use crate::store::sqlite::fixtures::*;
    use crate::store::{
        ActorStore, ConfigStore, NamespaceOf, ObjectStore, PacingStore, RefStore, ReferenceStore,
        Refs, RepositoryStore, ScheduleStore, TombstoneStore,
    };

    #[test]
    fn a_version_2_state_keeps_its_pushed_refs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        {
            let connection = Connection::open(&path).unwrap();
            connection.execute_batch(V1).unwrap();
            connection.execute_batch(V2).unwrap();
            connection
                .execute_batch(
                    "INSERT INTO pushed_refs VALUES ('github', '4242', 'main', 'home',
                                                     'refs/heads/main', 'abc');
                     PRAGMA user_version = 2;",
                )
                .unwrap();
        }
        let store = Sqlite::open(&path).unwrap();
        assert_eq!(
            store.pushed_refs(&repository(), &destination()).unwrap(),
            Refs::from([("refs/heads/main".into(), "abc".into())])
        );
        assert!(
            store
                .intents(&repository(), &destination())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_version_1_state_reads_its_namespaces_as_organizations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        {
            let connection = Connection::open(&path).unwrap();
            connection.execute_batch(V1).unwrap();
            connection
                .execute_batch(
                    "INSERT INTO config_syncs VALUES ('main', 'github', 'acme');
                     INSERT INTO config_destinations VALUES ('main', 'home', 'home', 'replicas');
                     PRAGMA user_version = 1;",
                )
                .unwrap();
        }
        let store = Sqlite::open(&path).unwrap();
        assert_eq!(
            recorded(&store, &NamespaceOf::Source("main".into())),
            ("organization".into(), "acme".into(), None, None)
        );
        assert_eq!(
            recorded(&store, &NamespaceOf::Destination(destination())),
            ("organization".into(), "replicas".into(), None, None)
        );
    }

    /// GIT-24: a replica created before Strait copied LFS objects holds its pointers as
    /// plain files, and keeps them so.
    #[test]
    fn a_replica_an_earlier_release_created_takes_no_lfs_objects() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        {
            let connection = Connection::open(&path).unwrap();
            for step in &MIGRATIONS[..14] {
                connection.execute_batch(step).unwrap();
            }
            connection
                .execute_batch(
                    "INSERT INTO copies (instance, kind, key, sync, destination, copy_instance,
                                         copy_key, copy_owner, copy_name, status)
                     VALUES ('github', 'repository', '4242', 'main', 'home', 'home', '17',
                             'replicas', 'widgets', 'written');
                     INSERT INTO authority (instance, repository, sync, destination, state,
                                            since, visibility)
                     VALUES ('github', '4242', 'main', 'home', 'replicating',
                             '1970-01-01T00:00:00Z', 'private');
                     PRAGMA user_version = 14;",
                )
                .unwrap();
        }
        let mut store = Sqlite::open(&path).unwrap();
        let replica = store
            .replica(&repository(), &destination())
            .unwrap()
            .unwrap();
        assert!(!replica.lfs);
        assert!(replica.lfs_unreported, "its degradation is logged once");
        store
            .set_lfs_reported(&repository(), &destination())
            .unwrap();
        let replica = store
            .replica(&repository(), &destination())
            .unwrap()
            .unwrap();
        assert_eq!((replica.lfs, replica.lfs_unreported), (false, false));
    }

    /// ENG-61: an earlier release halted a repository for a narrowing refused, and nothing
    /// else, which isn't asked for again.
    #[test]
    fn a_repository_an_earlier_release_halted_had_its_narrowing_refused() {
        for (state, refused) in [("halted", true), ("replicating", false)] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("state.sqlite");
            {
                let connection = Connection::open(&path).unwrap();
                for step in &MIGRATIONS[..18] {
                    connection.execute_batch(step).unwrap();
                }
                connection
                    .execute_batch(&format!(
                        "INSERT INTO copies (instance, kind, key, sync, destination,
                                             copy_instance, copy_key, copy_owner, copy_name,
                                             status)
                         VALUES ('github', 'repository', '4242', 'main', 'home', 'home', '17',
                                 'replicas', 'widgets', 'written');
                         INSERT INTO authority (instance, repository, sync, destination, state,
                                                since, visibility)
                         VALUES ('github', '4242', 'main', 'home', '{state}',
                                 '1970-01-01T00:00:00Z', 'public');
                         PRAGMA user_version = 18;"
                    ))
                    .unwrap();
            }
            let store = Sqlite::open(&path).unwrap();
            let replica = store.replica(&repository(), &destination()).unwrap();
            assert_eq!(replica.unwrap().narrowing_refused, refused, "{state}");
        }
    }

    /// ST-9: the first sync to list a repository's issues again takes the listing: an issue
    /// another copies too is read again for each.
    #[test]
    fn an_issue_two_syncs_copied_before_relations_is_behind_on_both() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        {
            let connection = Connection::open(&path).unwrap();
            for version in &MIGRATIONS[..20] {
                connection.execute_batch(version).unwrap();
            }
            connection
                .execute_batch(
                    "INSERT INTO copies (instance, kind, key, sync, destination, copy_instance,
                                         copy_key, copy_owner, copy_name, status,
                                         source_fingerprint)
                     VALUES ('github', 'issue', '1', 'main', 'home', 'home', '1', 'replicas',
                             'widgets', 'written', 'f'),
                            ('github', 'issue', '1', 'other', 'home', 'away', '1', 'replicas',
                             'widgets', 'written', 'f'),
                            ('github', 'issue', '2', 'main', 'home', 'home', '2', 'replicas',
                             'widgets', 'written', 'f'),
                            ('github', 'issue', '2', 'main', 'away', 'away', '2', 'replicas',
                             'widgets', 'written', 'f');
                     PRAGMA user_version = 20;",
                )
                .unwrap();
        }
        let store = Sqlite::open(&path).unwrap();
        let behind: Vec<(String, String)> = store
            .connection
            .prepare("SELECT key, sync FROM copies WHERE source_fingerprint IS NULL ORDER BY sync")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let expected = [("1", "main"), ("1", "other")];
        assert_eq!(
            behind,
            expected.map(|(key, sync)| (key.into(), sync.into()))
        );
    }

    /// ENG-73, ENG-75: what an earlier version found gone, whose copy it left as it was, may still
    /// be there, since it took any `404` for a comment's: it is behind, for the source to be asked
    /// again. The copy of a release it withdrew goes.
    #[test]
    fn what_an_earlier_version_found_gone_is_asked_for_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        {
            let connection = Connection::open(&path).unwrap();
            for version in &MIGRATIONS[..24] {
                connection.execute_batch(version).unwrap();
            }
            connection
                .execute_batch(
                    "INSERT INTO objects (instance, kind, key, repository, fingerprint, detected_at,
                                          gone, withdrawn)
                     VALUES ('github', 'comment', '1', '4242', 'f', '2026-01-01T00:00:00Z', 1, 0),
                            ('github', 'comment', '2', '4242', 'f', '2026-01-01T00:00:00Z', 0, 0),
                            ('github', 'label', '3', '4242', 'f', '2026-01-01T00:00:00Z', 1, 0),
                            ('github', 'release', '4', '4242', NULL, '2026-01-01T00:00:00Z', 0, 1);
                     INSERT INTO copies (instance, kind, key, sync, destination, copy_instance,
                                         copy_key, copy_owner, copy_name, status,
                                         source_fingerprint, written_fingerprint)
                     SELECT instance, kind, key, 'main', 'home', 'home', key, 'replicas',
                            'widgets', 'written', 'f', 'w' FROM objects;
                     PRAGMA user_version = 24;",
                )
                .unwrap();
        }
        let store = Sqlite::open(&path).unwrap();
        let copies: Vec<(String, String, bool, bool, bool)> = store
            .connection
            .prepare(
                "SELECT o.key, c.status, o.withdrawn, o.gone, c.written_fingerprint IS NULL
                 FROM objects o JOIN copies c
                   ON c.instance = o.instance AND c.kind = o.kind AND c.key = o.key
                 ORDER BY o.key",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let expected = [
            ("1", "written", false, false, true),
            ("2", "written", false, false, false),
            ("3", "written", false, false, true),
            ("4", "pending-delete", true, false, true),
        ];
        assert_eq!(
            copies,
            expected.map(|(key, status, withdrawn, gone, behind)| (
                key.into(),
                status.into(),
                withdrawn,
                gone,
                behind
            ))
        );
    }

    /// ST-22: the copies an earlier version made name their Actors as the state knew them, in the
    /// order the source gave them: a login that changes has them due.
    #[test]
    fn a_copy_an_earlier_version_made_is_due_once_an_actor_is_renamed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        {
            let connection = Connection::open(&path).unwrap();
            for version in &MIGRATIONS[..26] {
                connection.execute_batch(version).unwrap();
            }
            connection
                .execute_batch(
                    "INSERT INTO objects (instance, kind, key, repository, number, fingerprint,
                                          detected_at)
                     VALUES ('github', 'issue', '1', '4242', 7, 'f', '2026-01-01T00:00:00Z');
                     INSERT INTO actors VALUES ('github', 1, 'ada', 'user'),
                                               ('github', 2, 'bea', 'user'),
                                               ('github', 3, 'cat', 'user');
                     INSERT INTO object_actors
                     VALUES ('github', 'issue', '1', 1, 'author'),
                            ('github', 'issue', '1', 3, 'assignee'),
                            ('github', 'issue', '1', 2, 'assignee');
                     INSERT INTO copies (instance, kind, key, sync, destination, copy_instance,
                                         copy_key, copy_owner, copy_name, status, field_mask,
                                         source_fingerprint, written_fingerprint,
                                         rendering_version)
                     VALUES ('github', 'issue', '1', 'main', 'home', 'home', '1', 'replicas',
                             'widgets', 'written', '[\"body\"]', 'f', 'w', 1);
                     PRAGMA user_version = 26;",
                )
                .unwrap();
        }
        let mut store = Sqlite::open(&path).unwrap();
        assert!(store.outdated("github", &destination()).unwrap().is_empty());

        let renamed = Actor {
            instance: "github".into(),
            id: 2,
            login: "beatrix".into(),
            kind: ActorKind::User,
            url: "https://github.com/beatrix".into(),
        };
        let now = Timestamp::UNIX_EPOCH;
        assert_eq!(store.record_actors(&[&renamed], now).unwrap(), [2]);

        assert_eq!(
            store.outdated("github", &destination()).unwrap()["4242"].copies,
            1
        );
        let people = store.people(&issue("1")).unwrap().unwrap();
        let assignees = people.assignees.iter().map(|named| named.login.as_str());
        assert_eq!(Vec::from_iter(assignees), ["cat", "beatrix"]);
    }

    /// ST-6: the first reconciliation pass gives it the one it lists.
    #[test]
    fn an_issue_an_earlier_version_read_has_no_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        {
            let connection = Connection::open(&path).unwrap();
            for version in &MIGRATIONS[..25] {
                connection.execute_batch(version).unwrap();
            }
            connection
                .execute_batch(
                    "INSERT INTO objects (instance, kind, key, repository, number, fingerprint,
                                          detected_at)
                     VALUES ('github', 'issue', '1', '4242', 7, 'f', '2026-01-01T00:00:00Z');
                     PRAGMA user_version = 25;",
                )
                .unwrap();
        }
        let store = Sqlite::open(&path).unwrap();
        let live = store.live_issues(&repository()).unwrap();
        let live: Vec<_> = live
            .into_iter()
            .map(|live| (live.number, live.updated_at))
            .collect();
        assert_eq!(live, [(7, None)]);
    }

    /// A repository renamed since it was read still has, in the state, the name another took.
    #[test]
    fn a_name_two_repositories_have_leads_to_neither() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        {
            let connection = Connection::open(&path).unwrap();
            for version in &MIGRATIONS[..19] {
                connection.execute_batch(version).unwrap();
            }
            connection
                .execute_batch(
                    "INSERT INTO objects (instance, kind, key, detected_at, name)
                     VALUES ('github', 'repository', '1', '1970-01-01T00:00:00Z', 'acme/Taken'),
                            ('github', 'repository', '2', '1970-01-01T00:00:00Z', 'acme/taken'),
                            ('github', 'repository', '3', '1970-01-01T00:00:00Z', 'acme/Own');
                     PRAGMA user_version = 19;",
                )
                .unwrap();
        }
        let store = Sqlite::open(&path).unwrap();
        let named = |name| {
            let named = store.repository_named("github", name).unwrap();
            named.map(|named| named.origin.key)
        };
        assert_eq!(named("acme/taken"), None);
        assert_eq!(named("acme/own").as_deref(), Some("3"));
    }

    /// CLI-12: earlier releases kept the instance the first load of a file named, even once the
    /// file was corrected. Replicas elsewhere say so, and the file is believed again; a
    /// namespace whose replicas agree with it stays known.
    #[test]
    fn a_namespace_recorded_on_an_instance_its_replicas_arent_on_isnt_known() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        {
            let connection = Connection::open(&path).unwrap();
            for step in &MIGRATIONS[..30] {
                connection.execute_batch(step).unwrap();
            }
            connection
                .execute_batch(
                    "INSERT INTO config_syncs (key, source_instance, source_login, source_id)
                     VALUES ('main', 'github', 'acme', 1), ('stale', 'home', 'acme', 1);
                     INSERT INTO config_destinations (sync, key, instance, login, namespace_id)
                     VALUES ('main', 'home', 'home', 'replicas', 3),
                            ('main', 'stale', 'github', 'replicas', 3);
                     INSERT INTO copies (instance, kind, key, sync, destination, copy_instance,
                                         copy_key, copy_owner, copy_name, status)
                     VALUES ('github', 'repository', '1', 'main', 'home', 'home', '7',
                             'replicas', 'api', 'active'),
                            ('github', 'repository', '1', 'main', 'stale', 'home', '8',
                             'replicas', 'api-1', 'active'),
                            ('github', 'repository', '1', 'stale', 'home', 'home', '9',
                             'replicas', 'api-2', 'active');
                     PRAGMA user_version = 30;",
                )
                .unwrap();
        }
        let known = Sqlite::open(&path).unwrap().known_config_keys().unwrap();
        let syncs: Vec<_> = known.syncs.iter().map(|(key, ..)| key.as_str()).collect();
        assert_eq!(syncs, ["main"]);
        let destinations: Vec<_> = known.destinations.iter().map(|(id, ..)| id).collect();
        assert_eq!(destinations, [&destination()]);
    }

    /// ENG-19, ST-14: the syncs of one namespace shared its cursor, its relation probe and its
    /// collection listing. Each goes on from there with its own, and reads nothing whole again;
    /// a repository's own cursor and the Actor checks are every sync's still.
    #[test]
    fn each_sync_goes_on_from_where_its_namespace_was_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        {
            let connection = Connection::open(&path).unwrap();
            for step in &MIGRATIONS[..32] {
                connection.execute_batch(step).unwrap();
            }
            connection
                .execute_batch(
                    "INSERT INTO config_syncs (key, source_instance, source_login, source_id)
                     VALUES ('main', 'github', 'acme', 1), ('second', 'github', 'acme', 1),
                            ('personal', 'github', 'ada', 2), ('mirror', 'forgejo', 'acme', 1),
                            ('corrected', 'home', 'acme', NULL),
                            ('renamed', 'github', 'initech', 3);
                     INSERT INTO cursors (instance, scope, kind, blob)
                     VALUES ('github', 'acme', 'repository', CAST('of acme' AS BLOB)),
                            ('github', 'ada', 'repository', CAST('of ada' AS BLOB)),
                            ('github', 'initech', 'repository', CAST('before' AS BLOB)),
                            ('github', 'initrode', 'repository', CAST('since' AS BLOB)),
                            ('github', '4242', 'issue', CAST('of widgets' AS BLOB));
                     INSERT INTO schedule (instance, scope, slot, due)
                     VALUES ('github', 'acme', 'relation_probe', '2027-01-01T10:00:00Z'),
                            ('github', 'acme', 'collection_listing', '2027-01-01T11:00:00Z'),
                            ('github', 'initrode', 'relation_probe', '2027-01-01T14:00:00Z'),
                            ('github', 'main/4242', 'reconciliation.issue',
                             '2027-01-01T12:00:00Z'),
                            ('github', '', 'actor_check', '2027-01-01T13:00:00Z');
                     PRAGMA user_version = 32;",
                )
                .unwrap();
        }
        let store = Sqlite::open(&path).unwrap();
        let detected = |sync, instance, login| {
            let cursor = store.detection_cursor(sync, instance, login).unwrap();
            cursor.map(|Cursor(blob)| blob)
        };
        for sync in ["main", "second", "corrected"] {
            assert_eq!(detected(sync, "github", "acme").as_deref(), Some("of acme"));
        }
        assert_eq!(
            detected("personal", "github", "ada").as_deref(),
            Some("of ada")
        );
        // 0.0.3 kept the login a sync was first probed at, and its cursor under the one its
        // file names since.
        assert_eq!(
            detected("renamed", "github", "initrode").as_deref(),
            Some("since")
        );
        assert_eq!(detected("mirror", "forgejo", "acme"), None);
        let issues = store.cursor("github", "4242", ObjectKind::Issue).unwrap();
        assert_eq!(issues, Some(Cursor("of widgets".into())));

        let due = |scope, slot| {
            let due = store.due("github", scope, slot).unwrap();
            due.map(|due| due.to_string())
        };
        for (scope, slot, at) in [
            ("main/acme", "relation_probe", "2027-01-01T10:00:00Z"),
            ("second/acme", "relation_probe", "2027-01-01T10:00:00Z"),
            ("main/acme", "collection_listing", "2027-01-01T11:00:00Z"),
            ("second/acme", "collection_listing", "2027-01-01T11:00:00Z"),
            ("renamed/initrode", "relation_probe", "2027-01-01T14:00:00Z"),
            ("main/4242", "reconciliation.issue", "2027-01-01T12:00:00Z"),
            ("", "actor_check", "2027-01-01T13:00:00Z"),
        ] {
            assert_eq!(due(scope, slot).as_deref(), Some(at), "{scope} {slot}");
        }
    }

    #[test]
    fn a_state_0_0_3_left_is_read_as_this_release_will_have_it_and_stays_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        {
            let connection = Connection::open(&path).unwrap();
            connection
                .pragma_update(None, "journal_mode", "WAL")
                .unwrap();
            for step in &MIGRATIONS[..9] {
                connection.execute_batch(step).unwrap();
            }
            connection
                .execute_batch(
                    "INSERT INTO config_destinations (sync, key, instance, login, namespace_id)
                     VALUES ('main', 'home', 'home', 'replicas', 3),
                            ('main', 'stale', 'github', 'replicas', 3);
                     INSERT INTO copies (instance, kind, key, sync, destination, copy_instance,
                                         copy_key, copy_owner, copy_name, status)
                     VALUES ('github', 'repository', '1', 'main', 'stale', 'home', '8',
                             'replicas', 'api-1', 'active');
                     INSERT INTO origin_failures (origin, since)
                     VALUES ('https://forgejo.example', '2026-12-01T00:00:00Z');
                     PRAGMA user_version = 9;",
                )
                .unwrap();
        }
        let left = std::fs::read(&path).unwrap();
        let read = Sqlite::read(&path).unwrap().unwrap();
        let known = read.known_config_keys().unwrap().destinations;
        let known: Vec<_> = known.iter().map(|(id, ..)| id).collect();
        assert_eq!(known, [&destination()]);
        assert_eq!(read.failure_starts().unwrap().len(), 1);
        assert_eq!(std::fs::read(&path).unwrap(), left);
        let files = std::fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(files, 1);
    }

    #[test]
    fn a_state_a_newer_release_migrated_is_refused_and_0_0_3_still_reads_this_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        drop(Sqlite::open(&path).unwrap());
        {
            let connection = Connection::open(&path).unwrap();
            // 0.0.3's collection-listing cadence is still there to read.
            connection
                .execute_batch("SELECT instance, scope, cadence, at FROM cadences")
                .unwrap();
            connection
                .pragma_update(None, "user_version", MIGRATIONS.len() as i64 + 1)
                .unwrap();
        }
        let refused = Sqlite::open(&path).err().unwrap().to_string();
        assert_eq!(
            refused,
            format!(
                "the sync state is version {}, from a newer Strait: this one reads up to version {}",
                MIGRATIONS.len() + 1,
                MIGRATIONS.len()
            )
        );
    }
}
