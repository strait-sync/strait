// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `actors`, `object_actors` and `copy_actors`: whom objects credit, and which revision of each
//! Actor a copy names (ST-11, ST-22).

use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use rusqlite::{Transaction, params};
use strait_sdk::model::{Actor, ActorKind, ObjectKind, Origin};
use strait_sdk::protocol::Cursor;

use super::objects::{behind, cursor, set_cursor};
use super::{Sqlite, count, stored};
use crate::store::{
    ActorStore, Crediting, DestinationId, Named, ObjectRecord, Outdated, People, Result, ToCheck,
};

/// What an Actor check's cursor is kept as: it is of a whole instance, and no object kind's.
const CURSOR: &str = "actor";

/// The login of an Actor whose account is gone: that of the shared `ghost`, never their own.
const GHOST: &str = "ghost";

impl ActorStore for Sqlite {
    fn actors_cursor(&self, instance: &str) -> Result<Option<Cursor>> {
        cursor(&self.connection, instance, "", CURSOR)
    }

    fn set_actors_cursor(&mut self, instance: &str, cursor: Option<&Cursor>) -> Result<()> {
        if let Some(cursor) = cursor {
            return set_cursor(&self.connection, instance, "", CURSOR, cursor);
        }
        self.connection.execute(
            "DELETE FROM cursors WHERE instance = ?1 AND scope = '' AND kind = ?2",
            params![instance, CURSOR],
        )?;
        Ok(())
    }

    fn actors_to_check(&self, instance: &str, now: Timestamp) -> Result<ToCheck> {
        let mut statement = self.connection.prepare(
            "SELECT id, check_after IS NOT NULL FROM actors
              WHERE instance = ?1 AND kind <> 'ghost'
                AND (check_after IS NULL OR check_after <= ?2)
              ORDER BY id",
        )?;
        let mut rows = statement.query(params![instance, now.as_second()])?;
        let mut check = ToCheck::default();
        while let Some(row) = rows.next()? {
            let id = count(row.get(0)?);
            check.ids.push(id);
            if row.get(1)? {
                check.afresh.push(id);
            }
        }
        Ok(check)
    }

    fn record_actors(&mut self, found: &[&Actor], at: Timestamp) -> Result<Vec<u64>> {
        let transaction = self.connection.transaction()?;
        let mut changed = Vec::new();
        for actor in found {
            transaction.execute(HERE, params![actor.instance, stored(actor.id)])?;
            let (login, kind) = (actor.login.as_str(), actor.kind);
            if rename(&transaction, (&actor.instance, actor.id), (login, kind), at)? {
                changed.push(actor.id);
            }
        }
        transaction.commit()?;
        Ok(changed)
    }

    fn record_unchanged(&mut self, instance: &str, actor: u64) -> Result<()> {
        self.connection
            .execute(HERE, params![instance, stored(actor)])?;
        Ok(())
    }

    fn record_missing(&mut self, instance: &str, actor: u64, at: Timestamp) -> Result<()> {
        self.connection.execute(
            "UPDATE actors SET missing_at = coalesce(missing_at, ?3)
              WHERE instance = ?1 AND id = ?2 AND kind <> 'ghost'",
            params![instance, stored(actor), at.as_second()],
        )?;
        Ok(())
    }

    fn missing_actors(&self, instance: &str) -> Result<Vec<u64>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT id FROM actors WHERE instance = ?1 AND missing_at IS NOT NULL ORDER BY id",
        )?;
        statement
            .query_map(params![instance], |row| row.get(0).map(count))?
            .collect()
    }

    fn record_ghost(&mut self, instance: &str, actor: u64, at: Timestamp) -> Result<()> {
        let transaction = self.connection.transaction()?;
        let ghost = (GHOST, ActorKind::Ghost);
        transaction.execute(HERE, params![instance, stored(actor)])?;
        rename(&transaction, (instance, actor), ghost, at)?;
        transaction.commit()
    }

    fn check_actor_after(&mut self, instance: &str, actor: u64, after: Timestamp) -> Result<()> {
        self.connection.execute(
            "UPDATE actors SET check_after = ?3, missing_at = NULL, unread = 0
              WHERE instance = ?1 AND id = ?2",
            params![instance, stored(actor), after.as_second()],
        )?;
        Ok(())
    }

    fn record_unread(&mut self, instance: &str, actor: u64) -> Result<()> {
        self.connection.execute(
            "UPDATE actors SET unread = unread + 1 WHERE instance = ?1 AND id = ?2",
            params![instance, stored(actor)],
        )?;
        Ok(())
    }

    fn credited(&self, instance: &str, actor: u64) -> Result<Vec<Origin>> {
        let mut statement = self.connection.prepare(CREDITED)?;
        let mut rows = statement.query(params![instance, stored(actor)])?;
        let mut credited = Vec::new();
        while let Some(row) = rows.next()? {
            if let Some(kind) = ObjectKind::parse(&row.get::<_, String>(0)?) {
                credited.push(Origin {
                    instance: instance.to_string(),
                    kind,
                    key: row.get(1)?,
                });
            }
        }
        Ok(credited)
    }

    fn crediting(
        &self,
        instance: &str,
        actor: u64,
        repositories: &BTreeSet<&str>,
    ) -> Result<Option<Crediting>> {
        let mut statement = self.connection.prepare(CREDITING)?;
        let mut rows = statement.query(params![instance, stored(actor)])?;
        let (mut found, mut unread) = (Vec::new(), 0);
        while let Some(row) = rows.next()? {
            let (kind, repository): (String, String) = (row.get(0)?, row.get(2)?);
            unread = count(row.get(6)?);
            if let Some(kind) = ObjectKind::parse(&kind)
                && repositories.contains(repository.as_str())
            {
                found.push(Crediting {
                    origin: Origin {
                        instance: instance.to_string(),
                        kind,
                        key: row.get(1)?,
                    },
                    role: row.get(5)?,
                    repository,
                    number: row.get::<_, Option<i64>>(3)?.map(count),
                    parent: row.get(4)?,
                });
            }
        }
        if found.is_empty() {
            return Ok(None);
        }
        let next = unread % found.len() as u64;
        Ok(Some(found.swap_remove(next as usize)))
    }

    fn people(&self, object: &Origin) -> Result<Option<People>> {
        let mut statement = self.connection.prepare_cached(
            "SELECT credit.role, a.id, a.login, a.kind
               FROM object_actors credit JOIN actors a
                 ON a.instance = credit.instance AND a.id = credit.actor
              WHERE credit.instance = ?1 AND credit.kind = ?2 AND credit.key = ?3
              ORDER BY credit.position",
        )?;
        let of = params![object.instance, object.kind.as_str(), object.key];
        let mut rows = statement.query(of)?;
        let (mut author, mut assignees, mut closed_by) = (None, Vec::new(), None);
        while let Some(row) = rows.next()? {
            let named = Named {
                id: count(row.get(1)?),
                login: row.get(2)?,
                kind: kind(3, row.get(3)?)?,
            };
            match row.get::<_, String>(0)?.as_str() {
                "author" => author = Some(named),
                "assignee" => assignees.push(named),
                _ => closed_by = Some(named),
            }
        }
        Ok(author.map(|author| People {
            author,
            assignees,
            closed_by,
        }))
    }

    fn outdated(
        &self,
        instance: &str,
        destination: &DestinationId,
    ) -> Result<BTreeMap<String, Outdated>> {
        let mut statement = self.connection.prepare(&outdated())?;
        let on = params![instance, destination.sync, destination.destination];
        statement
            .query_map(on, |row| {
                let since = row.get::<_, Option<i64>>(2)?;
                let outdated = Outdated {
                    copies: count(row.get(1)?),
                    since: since.and_then(|second| Timestamp::from_second(second).ok()),
                };
                Ok((row.get(0)?, outdated))
            })?
            .collect()
    }
}

/// The objects crediting an Actor, those they are the author of first, then a repository's best
/// one before the next of any, with how many of them couldn't be read.
const CREDITING: &str = "
    SELECT o.kind, o.key, o.repository, o.number, o.parent, credit.role, a.unread
      FROM object_actors credit
      JOIN actors a ON a.instance = credit.instance AND a.id = credit.actor
      JOIN objects o
        ON o.instance = credit.instance AND o.kind = credit.kind AND o.key = credit.key
     WHERE credit.instance = ?1 AND credit.actor = ?2
       AND o.repository IS NOT NULL AND NOT o.withdrawn
     ORDER BY credit.role <> 'author',
              row_number() OVER (
                  PARTITION BY credit.role <> 'author', o.repository
                  ORDER BY credit.role <> 'closed_by',
                           CASE o.kind WHEN 'issue' THEN 0 WHEN 'comment' THEN 1 ELSE 2 END,
                           o.rowid DESC),
              o.rowid DESC";

/// Nothing more is to be found out of an Actor: they are checked with the others.
const HERE: &str = "UPDATE actors SET check_after = NULL, missing_at = NULL, unread = 0
                     WHERE instance = ?1 AND id = ?2
                       AND (check_after IS NOT NULL OR missing_at IS NOT NULL)";

/// An Actor's kind as the state holds it, in the model's words.
fn kind(column: usize, text: String) -> Result<ActorKind> {
    text.parse().map_err(|_| {
        let reason = format!("{text:?} is no kind of Actor").into();
        rusqlite::Error::FromSqlConversionFailure(column, rusqlite::types::Type::Text, reason)
    })
}

/// Gives an Actor the state holds the login and the kind they have now. Whether either changed.
fn rename(
    transaction: &Transaction<'_>,
    (instance, id): (&str, u64),
    (login, kind): (&str, ActorKind),
    at: Timestamp,
) -> Result<bool> {
    let changed = transaction.execute(
        "UPDATE actors SET login = ?3, kind = ?4, revision = revision + 1, changed_at = ?5
          WHERE instance = ?1 AND id = ?2 AND (login <> ?3 OR kind <> ?4)",
        params![
            instance,
            stored(id),
            login,
            kind.to_string(),
            at.as_second()
        ],
    )?;
    Ok(changed > 0)
}

/// Replaces whom an object credits, each Actor recorded as it was read with it.
pub(super) fn replace_credits(
    transaction: &Transaction<'_>,
    record: &ObjectRecord<'_>,
    at: Timestamp,
) -> Result<()> {
    let origin = record.origin;
    transaction.execute(
        "DELETE FROM object_actors WHERE instance = ?1 AND kind = ?2 AND key = ?3",
        params![origin.instance, origin.kind.as_str(), origin.key],
    )?;
    for (position, (actor, role)) in record.actors.iter().enumerate() {
        let (login, kind) = (actor.login.as_str(), actor.kind);
        transaction.execute(
            "INSERT INTO actors (instance, id, login, kind) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT DO NOTHING",
            params![actor.instance, stored(actor.id), login, kind.to_string()],
        )?;
        rename(transaction, (&actor.instance, actor.id), (login, kind), at)?;
        transaction.execute(
            "INSERT INTO object_actors (instance, kind, key, actor, role, position)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT DO NOTHING",
            params![
                origin.instance,
                origin.kind.as_str(),
                origin.key,
                stored(actor.id),
                role,
                stored(position as u64)
            ],
        )?;
    }
    Ok(())
}

/// Records whom a copy's header names, by the revision of each: none for an Actor the state
/// knows by another login than the header holds, so that the copy is behind.
pub(super) fn replace_named(
    transaction: &Transaction<'_>,
    origin: &Origin,
    destination: &DestinationId,
    named: &[Named],
) -> Result<()> {
    let kind = origin.kind.as_str();
    transaction.execute(
        "DELETE FROM copy_actors
          WHERE instance = ?1 AND kind = ?2 AND key = ?3 AND sync = ?4 AND destination = ?5",
        params![
            origin.instance,
            kind,
            origin.key,
            destination.sync,
            destination.destination
        ],
    )?;
    for actor in named {
        transaction.execute(
            "INSERT INTO copy_actors (instance, kind, key, sync, destination, actor, revision)
             SELECT ?1, ?2, ?3, ?4, ?5, id, revision FROM actors
              WHERE instance = ?1 AND id = ?6 AND login = ?7 AND kind = ?8 AND revision > 0
             ON CONFLICT DO NOTHING",
            params![
                origin.instance,
                kind,
                origin.key,
                destination.sync,
                destination.destination,
                stored(actor.id),
                actor.login,
                actor.kind.to_string()
            ],
        )?;
    }
    Ok(())
}

/// The revision of the Actor `a` that the copy `c` names, as `seen`.
const SEEN: &str = "LEFT JOIN copy_actors seen
      ON seen.instance = c.instance AND seen.kind = c.kind AND seen.key = c.key
     AND seen.sync = c.sync AND seen.destination = c.destination AND seen.actor = a.id";

/// Whether the copy `c` of the object `o` names an Actor `o` credits as they were.
pub(super) fn names_otherwise() -> String {
    format!(
        "EXISTS (SELECT 1 FROM object_actors credit
                   JOIN actors a ON a.instance = credit.instance AND a.id = credit.actor
                   {SEEN}
                  WHERE credit.instance = o.instance AND credit.kind = o.kind
                    AND credit.key = o.key AND a.revision > coalesce(seen.revision, 0))"
    )
}

/// The objects crediting an Actor, through the Actor-id index (ST-A2).
const CREDITED: &str = "SELECT DISTINCT kind, key FROM object_actors
                        WHERE instance = ?1 AND actor = ?2 ORDER BY kind, key";

/// The copies that name an Actor as they were, by repository, from the Actors of the instance
/// that ever changed to the objects crediting them (ST-22). The joins keep that order.
fn outdated() -> String {
    format!(
        "SELECT o.repository,
                count(DISTINCT CASE WHEN r.key IS NULL THEN o.kind || ' ' || o.key END),
                min(CASE WHEN r.key IS NULL THEN a.changed_at END)
           FROM actors a
          CROSS JOIN object_actors credit
             ON credit.instance = a.instance AND credit.actor = a.id
          CROSS JOIN objects o
             ON o.instance = credit.instance AND o.kind = credit.kind AND o.key = credit.key
          CROSS JOIN copies c
             ON c.instance = o.instance AND c.kind = o.kind AND c.key = o.key
            AND c.sync = ?2 AND c.destination = ?3
           {SEEN}
           LEFT JOIN rejections r
             ON r.instance = c.instance AND r.kind = c.kind AND r.key = c.key
            AND r.sync = c.sync AND r.destination = c.destination
          WHERE a.instance = ?1 AND a.revision > 0 AND a.revision > coalesce(seen.revision, 0)
            AND o.repository IS NOT NULL AND o.fingerprint IS NOT NULL AND NOT {}
          GROUP BY o.repository",
        behind()
    )
}

#[cfg(test)]
mod tests {
    use strait_sdk::model::ObjectKind;
    use strait_sdk::protocol::{CopyKey, ReplicaKey, RepositoryPath};

    use super::*;
    use crate::store::sqlite::fixtures::*;
    use crate::store::{CopyRecord, ObjectStore, Uses, Work};

    /// Records a copy of an issue on `destination`, whose header names `actors`.
    fn copied(store: &mut Sqlite, key: &str, destination: &DestinationId, actors: &[&Actor]) {
        let fingerprint = store.fingerprint(&issue(key)).unwrap().unwrap();
        let uses = Uses {
            actors: actors.iter().map(|actor| Named::from(*actor)).collect(),
            ..Uses::default()
        };
        store
            .record_copy(
                &issue(key),
                destination,
                &CopyRecord {
                    instance: "codeberg",
                    replica: &ReplicaKey {
                        key: "77".into(),
                        path: RepositoryPath {
                            owner: "replicas".into(),
                            name: "widgets".into(),
                        },
                    },
                    copy: &CopyKey {
                        key: format!("{}{key}", destination.destination.len()),
                        number: Some(1),
                    },
                    written_fingerprint: Some("w"),
                    field_mask: "body".into(),
                    source_fingerprint: &fingerprint,
                    rendering_version: 1,
                    rejection_stub: false,
                    header_alone: false,
                    closed: None,
                    uses: &uses,
                },
            )
            .unwrap();
    }

    fn at(minutes: i64) -> Timestamp {
        Timestamp::from_second(1_780_000_000 + minutes * 60).unwrap()
    }

    /// The keys of the issues whose copies on `destination` are due, each with what is due.
    fn due(store: &Sqlite, destination: &DestinationId) -> Vec<(String, Work)> {
        let queued = store
            .queue(&repository(), ObjectKind::Issue, destination, 1)
            .unwrap();
        let due = queued
            .into_iter()
            .map(|queued| (queued.origin.key, queued.work));
        due.collect()
    }

    /// ST-22: a renamed Actor's objects are found through their id, on each destination until
    /// its copy names them anew, and nobody else's are.
    #[test]
    fn a_renamed_actor_has_the_copies_crediting_them_due() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let (ada, bea) = (actor(1, "ada"), actor(2, "bea"));
        record(&mut store, "900001", 1, "f1", &[(&bea, "author")]);
        record(
            &mut store,
            "900002",
            2,
            "f2",
            &[(&ada, "author"), (&bea, "assignee")],
        );
        record(&mut store, "900003", 3, "f3", &[(&ada, "author")]);
        let away = DestinationId {
            destination: "away-too".into(),
            ..destination()
        };
        for destination in [&destination(), &away] {
            copied(&mut store, "900001", destination, &[&bea]);
            copied(&mut store, "900002", destination, &[&ada, &bea]);
            copied(&mut store, "900003", destination, &[&ada]);
        }
        assert_eq!(due(&store, &destination()), []);
        // Read again as they are, nobody changed.
        assert!(
            store
                .record_actors(&[&ada, &bea], at(0))
                .unwrap()
                .is_empty()
        );
        assert_eq!(due(&store, &destination()), []);

        let beatrix = actor(2, "beatrix");
        assert_eq!(store.record_actors(&[&ada, &beatrix], at(5)).unwrap(), [2]);

        let both = ["900001", "900002"].map(|key| (key.to_string(), Work::Attribution));
        assert_eq!(due(&store, &destination()), both);
        assert_eq!(due(&store, &away), both);
        assert_eq!(
            store.credited("github", 2).unwrap(),
            [issue("900001"), issue("900002")]
        );
        let outdated = store.outdated("github", &destination()).unwrap();
        let expected = Outdated {
            copies: 2,
            since: Some(at(5)),
        };
        assert_eq!(outdated, BTreeMap::from([("4242".into(), expected)]));

        copied(&mut store, "900001", &destination(), &[&beatrix]);
        assert_eq!(due(&store, &destination()), both[1..]);
        copied(&mut store, "900002", &destination(), &[&ada, &beatrix]);
        assert_eq!(due(&store, &destination()), []);
        assert_eq!(
            store.outdated("github", &destination()).unwrap(),
            BTreeMap::new()
        );
        assert_eq!(due(&store, &away), both);
    }

    /// A copy whose source changed is written whole, whoever it credits (ENG-55).
    #[test]
    fn a_copy_behind_its_source_is_never_a_matter_of_its_header_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let bea = actor(2, "bea");
        record(&mut store, "900001", 1, "f1", &[(&bea, "author")]);
        copied(&mut store, "900001", &destination(), &[&bea]);
        store.record_actors(&[&actor(2, "beatrix")], at(0)).unwrap();
        let alone = |store: &Sqlite| {
            let queued = store.queue(&repository(), ObjectKind::Issue, &destination(), 1);
            let queued = queued.unwrap();
            queued
                .iter()
                .map(|queued| (queued.work, queued.header_alone))
                .collect::<Vec<_>>()
        };
        assert_eq!(alone(&store), [(Work::Attribution, true)]);

        let beatrix = actor(2, "beatrix");
        record(&mut store, "900001", 1, "f2", &[(&beatrix, "author")]);

        assert_eq!(alone(&store), [(Work::Changes, false)]);
    }

    /// Whatever read finds a login changed, every object crediting it is due: a listing of one
    /// issue says it before the check does.
    #[test]
    fn a_login_an_objects_read_finds_changed_counts_too() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let bea = actor(2, "bea");
        for (key, number) in [("900001", 1), ("900002", 2)] {
            record(&mut store, key, number, "f", &[(&bea, "author")]);
            copied(&mut store, key, &destination(), &[&bea]);
        }

        let beatrix = actor(2, "beatrix");
        record(&mut store, "900001", 1, "f'", &[(&beatrix, "author")]);

        assert_eq!(
            due(&store, &destination()),
            [
                ("900001".to_string(), Work::Changes),
                ("900002".to_string(), Work::Attribution)
            ]
        );
        assert!(store.record_actors(&[&beatrix], at(5)).unwrap().is_empty());
        // Rendered from a read that lagged behind, a copy with the old login is still due.
        copied(&mut store, "900002", &destination(), &[&bea]);
        assert_eq!(due(&store, &destination())[1].1, Work::Attribution);
    }

    #[test]
    fn an_actor_whose_objects_went_to_ghost_leaves_no_login_and_isnt_checked_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let (ada, bea) = (actor(1, "ada"), actor(2, "bea"));
        let credited = [(&bea, "author"), (&ada, "closed_by")];
        record(&mut store, "900001", 1, "f1", &credited);
        copied(&mut store, "900001", &destination(), &[&bea, &ada]);
        assert_eq!(store.actors_to_check("github", at(0)).unwrap().ids, [1, 2]);

        store.record_missing("github", 2, at(0)).unwrap();
        assert_eq!(store.missing_actors("github").unwrap(), [2]);
        assert_eq!(due(&store, &destination()), []);

        store.record_ghost("github", 2, at(0)).unwrap();

        assert!(store.missing_actors("github").unwrap().is_empty());
        assert_eq!(store.actors_to_check("github", at(0)).unwrap().ids, [1]);
        assert_eq!(due(&store, &destination())[0].1, Work::Attribution);
        let people = store.people(&issue("900001")).unwrap().unwrap();
        assert_eq!(
            (people.author.id, people.author.kind),
            (2, ActorKind::Ghost)
        );
        assert_ne!(people.author.login, "bea");
        assert_eq!(people.closed_by.unwrap().login, "ada");
    }

    #[test]
    fn an_actor_set_aside_is_checked_again_once_their_time_comes() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let (ada, bea) = (actor(1, "ada"), actor(2, "bea"));
        record(&mut store, "900001", 1, "f1", &[(&bea, "author")]);
        record(&mut store, "900002", 2, "f2", &[(&ada, "author")]);

        store.record_missing("github", 2, at(0)).unwrap();
        store.check_actor_after("github", 2, at(60)).unwrap();

        assert!(store.missing_actors("github").unwrap().is_empty());
        assert_eq!(store.actors_to_check("github", at(59)).unwrap().ids, [1]);
        assert_eq!(store.actors_to_check("github", at(60)).unwrap().ids, [1, 2]);
        // Found again, they are checked with the others.
        store.record_missing("github", 2, at(60)).unwrap();
        store.record_unchanged("github", 2).unwrap();
        assert!(store.missing_actors("github").unwrap().is_empty());
        assert_eq!(store.actors_to_check("github", at(0)).unwrap().ids, [1, 2]);
    }

    #[test]
    fn the_people_of_an_object_keep_the_order_the_source_gave_them() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let people: Vec<Actor> = [(4, "dan"), (3, "cyd"), (2, "bea"), (1, "ada")]
            .map(|(id, login)| actor(id, login))
            .into();
        let credited = [
            (&people[2], "author"),
            (&people[0], "assignee"),
            (&people[3], "assignee"),
            (&people[1], "closed_by"),
        ];
        record(&mut store, "900001", 1, "f1", &credited);

        let people = store.people(&issue("900001")).unwrap().unwrap();

        assert_eq!(people.author.login, "bea");
        let assignees: Vec<_> = people.assignees.iter().map(|a| a.login.as_str()).collect();
        assert_eq!(assignees, ["dan", "ada"]);
        assert_eq!(people.closed_by.unwrap().login, "cyd");
        assert_eq!(store.people(&issue("900009")).unwrap(), None);
    }

    #[test]
    fn an_object_an_actor_wrote_is_read_before_one_they_are_assigned_to() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let (ada, bea) = (actor(1, "ada"), actor(2, "bea"));
        let credited = [(&ada, "author"), (&bea, "assignee")];
        record(&mut store, "900001", 1, "f1", &credited);
        let crediting = |store: &Sqlite, repository| {
            let found = store.crediting("github", 2, &BTreeSet::from([repository]));
            found.unwrap().map(|crediting| crediting.origin.key)
        };
        assert_eq!(crediting(&store, "4242").as_deref(), Some("900001"));
        record(&mut store, "900002", 2, "f2", &[(&bea, "author")]);
        assert_eq!(crediting(&store, "4242").as_deref(), Some("900002"));
        assert_eq!(crediting(&store, "1"), None);
    }

    /// An Actor's objects may all be unreadable in one repository, such as one whose issues were
    /// turned off.
    #[test]
    fn once_an_object_could_not_be_read_another_repositorys_is() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let (ada, bea) = (actor(1, "ada"), actor(2, "bea"));
        let assigned = [(&ada, "author"), (&bea, "assignee")];
        record(&mut store, "900001", 1, "f1", &assigned);
        for number in 2..=5 {
            let key = format!("90000{number}");
            record(&mut store, &key, number, "f", &[(&bea, "author")]);
        }
        let moved = "UPDATE objects SET repository = '4343' WHERE key = '900002'";
        store.connection.execute(moved, []).unwrap();
        let next = |store: &Sqlite| {
            let found = store.crediting("github", 2, &BTreeSet::from(["4242", "4343"]));
            found.unwrap().unwrap().origin.key
        };

        let mut given = Vec::new();
        for _ in 0..6 {
            given.push(next(&store));
            store.record_unread("github", 2).unwrap();
        }
        let every = ["900005", "900002", "900004", "900003", "900001", "900005"];
        assert_eq!(given, every);

        // Once what became of the account is known, it starts over.
        store.record_missing("github", 2, at(0)).unwrap();
        store.record_unchanged("github", 2).unwrap();
        assert_eq!(next(&store), "900005");
    }

    /// ST-22: neither every object is gone through, nor any body read, the state holding none.
    #[test]
    fn outdated_copies_are_found_from_the_actors_that_changed() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        for (query, parameters) in [(CREDITED.to_string(), 2), (outdated(), 3)] {
            let mut statement = store
                .connection
                .prepare(&format!("EXPLAIN QUERY PLAN {query}"))
                .unwrap();
            let parameters = rusqlite::params_from_iter(vec!["1"; parameters]);
            let plan: Vec<String> = statement
                .query_map(parameters, |row| row.get(3))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            let through = |index| plan.iter().any(|step| step.contains(index));
            assert!(through("object_actors_actor"), "{plan:#?}");
            assert!(!through("SCAN"), "{plan:#?}");
        }
    }
}
