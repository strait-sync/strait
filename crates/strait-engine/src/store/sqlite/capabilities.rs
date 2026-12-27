// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `capabilities` and `probes` (ST-16).

use std::collections::BTreeMap;

use jiff::Timestamp;
use rusqlite::{OptionalExtension, params};
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{ReplicaKey, RepositoryPath};

use super::attachments::KEEPS_A_LINK;
use super::techniques::TECHNIQUES;
use super::{Sqlite, count, parse_time, stored, time};
use crate::store::capabilities::{Lowered, Probed, Row, Scope, Source};
use crate::store::{CapabilityStore, DestinationId, Result};

/// A capability's value once an outcome lowered it.
const DOWNGRADED: &str = "downgraded";

/// A condition on `copies` holding those of the destinations whose namespace is `?1`'s
/// instance and the id `id` binds.
fn in_namespace(id: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM config_destinations d
                  WHERE d.sync = copies.sync AND d.key = copies.destination
                    AND d.instance = ?1 AND d.namespace_id = {id})"
    )
}

fn source(text: &str) -> Source {
    if text == Source::Probe.as_str() {
        Source::Probe
    } else {
        Source::Outcome
    }
}

fn row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    Ok(Row {
        scope: row.get(0)?,
        lowered: Lowered {
            capability: row.get(1)?,
            value: row.get(2)?,
            reason: row.get(5)?,
            lacking: row.get(6)?,
        },
        source: source(&row.get::<_, String>(3)?),
        since: parse_time(row.get(4)?)?,
    })
}

const ROW: &str = "SELECT scope, capability, value, source, since, reason, lacking
                   FROM capabilities";

impl CapabilityStore for Sqlite {
    fn capability(&self, scope: &str, capability: &str) -> Result<Option<Row>> {
        self.connection
            .query_row(
                &format!("{ROW} WHERE scope = ?1 AND capability = ?2"),
                params![scope, capability],
                row,
            )
            .optional()
    }

    fn lowered(&self, scopes: &[String], capability: &str) -> Result<bool> {
        for scope in scopes {
            if self.capability(scope, capability)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn downgrade(&mut self, scope: &str, lowered: &Lowered, since: Timestamp) -> Result<bool> {
        let changed = self.connection.execute(
            "INSERT INTO capabilities (scope, capability, value, source, since, reason, lacking,
                                       probe_hash)
             VALUES (?1, ?2, ?3, 'outcome', ?4, ?5, ?6,
                     (SELECT hash FROM probes WHERE scope = ?1))
             ON CONFLICT (scope, capability) DO UPDATE
                SET value = excluded.value, since = excluded.since, reason = excluded.reason,
                    lacking = excluded.lacking, probe_hash = excluded.probe_hash
              WHERE capabilities.source = 'outcome'
                AND (capabilities.value <> excluded.value
                     OR capabilities.reason <> excluded.reason
                     OR capabilities.lacking IS NOT excluded.lacking)",
            params![
                scope,
                lowered.capability,
                DOWNGRADED,
                time(since),
                lowered.reason,
                lowered.lacking
            ],
        )?;
        Ok(changed > 0)
    }

    fn probe_changes(&self, scope: &str, hash: &str, lower: &[Lowered]) -> Result<Probed> {
        let mut probed = Probed::default();
        let mut statement = self.connection.prepare(
            "SELECT capability FROM capabilities
              WHERE scope = ?1 AND source = 'outcome'
                AND probe_hash IS NOT NULL AND probe_hash <> ?2
              ORDER BY capability",
        )?;
        probed.lifted = statement
            .query_map(params![scope, hash], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut statement = self.connection.prepare(&format!(
            "SELECT capability, value, reason FROM capabilities
              WHERE scope = ?1 AND source = 'probe' AND NOT {TECHNIQUES}"
        ))?;
        let before: BTreeMap<String, (String, String)> = statement
            .query_map(params![scope], |row| {
                Ok((row.get(0)?, (row.get(1)?, row.get(2)?)))
            })?
            .collect::<rusqlite::Result<_>>()?;
        for lowered in lower {
            let was = before.get(&lowered.capability);
            if was == Some(&(lowered.value.clone(), lowered.reason.clone())) {
                continue;
            }
            let was = was.map(|(value, _)| value.clone());
            probed.lowered.push((lowered.clone(), was));
        }
        for (capability, (value, _)) in before {
            if !lower.iter().any(|lowered| lowered.capability == capability) {
                probed.upgraded.push((capability, value));
            }
        }
        Ok(probed)
    }

    fn probed(
        &mut self,
        scope: &str,
        (hash, result): (&str, &str),
        lower: &[Lowered],
        at: Timestamp,
    ) -> Result<Probed> {
        let probed = self.probe_changes(scope, hash, lower)?;
        let transaction = self.connection.transaction()?;
        transaction.execute(
            "INSERT INTO probes (scope, hash, result, at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (scope) DO UPDATE
                SET hash = excluded.hash, result = excluded.result, at = excluded.at",
            params![scope, hash, result, time(at)],
        )?;
        for capability in &probed.lifted {
            transaction.execute(
                "DELETE FROM capabilities
                  WHERE scope = ?1 AND capability = ?2 AND source = 'outcome'",
                params![scope, capability],
            )?;
        }
        transaction.execute(
            "UPDATE capabilities SET probe_hash = ?2
              WHERE scope = ?1 AND source = 'outcome' AND probe_hash IS NULL",
            params![scope, hash],
        )?;
        for (lowered, _) in &probed.lowered {
            transaction.execute(
                "INSERT INTO capabilities (scope, capability, value, source, since, reason,
                                           lacking, probe_hash)
                 VALUES (?1, ?2, ?3, 'probe', ?4, ?5, NULL, ?6)
                 ON CONFLICT (scope, capability) DO UPDATE
                    SET value = excluded.value, source = excluded.source,
                        since = excluded.since, reason = excluded.reason, lacking = NULL,
                        probe_hash = excluded.probe_hash",
                params![
                    scope,
                    lowered.capability,
                    lowered.value,
                    time(at),
                    lowered.reason,
                    hash
                ],
            )?;
        }
        for (capability, _) in &probed.upgraded {
            transaction.execute(
                "DELETE FROM capabilities WHERE scope = ?1 AND capability = ?2",
                params![scope, capability],
            )?;
        }
        transaction.commit()?;
        Ok(probed)
    }

    fn probe_result(&self, scope: &str) -> Result<Option<String>> {
        self.connection
            .query_row(
                "SELECT result FROM probes WHERE scope = ?1",
                params![scope],
                |row| row.get(0),
            )
            .optional()
            .map(Option::flatten)
    }

    fn probe_hash(&self, scope: &str) -> Result<Option<String>> {
        self.connection
            .query_row(
                "SELECT hash FROM probes WHERE scope = ?1",
                params![scope],
                |row| row.get(0),
            )
            .optional()
            .map(Option::flatten)
    }

    fn known(&mut self, scope: &str, at: Timestamp) -> Result<()> {
        self.connection.execute(
            "INSERT INTO probes (scope, hash, at) VALUES (?1, NULL, ?2)
             ON CONFLICT (scope) DO NOTHING",
            params![scope, time(at)],
        )?;
        Ok(())
    }

    fn has_probe(&self, scope: &str) -> Result<bool> {
        self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM probes WHERE scope = ?1)",
            params![scope],
            |row| row.get(0),
        )
    }

    fn outcome_rows(&self) -> Result<Vec<Row>> {
        let mut statement = self.connection.prepare(&format!(
            "{ROW} WHERE source = 'outcome' ORDER BY scope, capability"
        ))?;
        statement.query_map([], row)?.collect()
    }

    fn lift(&mut self, scope: &str, capability: &str) -> Result<bool> {
        let changed = self.connection.execute(
            "DELETE FROM capabilities
              WHERE scope = ?1 AND capability = ?2 AND source = 'outcome'",
            params![scope, capability],
        )?;
        Ok(changed > 0)
    }

    fn requeue(&mut self, scope: &Scope, kind: ObjectKind) -> Result<usize> {
        // An attachment has no copy of its own to render: the texts that embed it do.
        let of_kind = match kind {
            ObjectKind::Attachment => format!("(kind = ?2 OR {KEEPS_A_LINK})"),
            _ => "kind = ?2".to_string(),
        };
        let copies = &format!(
            "UPDATE copies SET rendering_version = NULL WHERE copy_instance = ?1 AND {of_kind}"
        );
        match scope {
            Scope::Instance { instance } => self
                .connection
                .execute(copies, params![instance, kind.as_str()]),
            Scope::Namespace { instance, id } => self.connection.execute(
                &format!("{copies} AND {}", in_namespace("?3")),
                params![instance, kind.as_str(), stored(*id)],
            ),
            // The copies of the replica's repository's objects, on its destination.
            Scope::Repository { instance, key } => self.connection.execute(
                &format!(
                    "{copies} AND EXISTS (
                         SELECT 1 FROM copies r JOIN objects o
                           ON o.instance = r.instance AND o.repository = r.key
                          WHERE r.kind = 'repository' AND r.copy_instance = ?1
                            AND r.copy_key = ?3 AND r.sync = copies.sync
                            AND r.destination = copies.destination
                            AND o.instance = copies.instance AND o.kind = copies.kind
                            AND o.key = copies.key)"
                ),
                params![instance, kind.as_str(), key],
            ),
        }
    }

    fn resignpost(&mut self, scope: &Scope) -> Result<usize> {
        let replicas = "UPDATE authority SET signposted_for = NULL
                         WHERE EXISTS (SELECT 1 FROM copies
                                        WHERE copies.kind = 'repository'
                                          AND copies.instance = authority.instance
                                          AND copies.key = authority.repository
                                          AND copies.sync = authority.sync
                                          AND copies.destination = authority.destination
                                          AND copies.copy_instance = ?1";
        match scope {
            Scope::Instance { instance } => self
                .connection
                .execute(&format!("{replicas})"), params![instance]),
            Scope::Namespace { instance, id } => self.connection.execute(
                &format!("{replicas} AND {})", in_namespace("?2")),
                params![instance, stored(*id)],
            ),
            Scope::Repository { instance, key } => self.connection.execute(
                &format!("{replicas} AND copies.copy_key = ?2)"),
                params![instance, key],
            ),
        }
    }

    fn held(&self, destination: &DestinationId) -> Result<Vec<ReplicaKey>> {
        let mut statement = self.connection.prepare(
            "SELECT c.copy_key, c.copy_owner, c.copy_name
             FROM copies c JOIN authority a
               ON a.instance = c.instance AND a.repository = c.key
              AND a.sync = c.sync AND a.destination = c.destination
             WHERE c.kind = 'repository' AND c.sync = ?1 AND c.destination = ?2
               AND a.state IN ('provisioning', 'replicating')
             ORDER BY c.copy_key",
        )?;
        statement
            .query_map(params![destination.sync, destination.destination], |row| {
                Ok(ReplicaKey {
                    key: row.get(0)?,
                    path: RepositoryPath {
                        owner: row.get(1)?,
                        name: row.get(2)?,
                    },
                })
            })?
            .collect()
    }

    fn within(&self, destination: &DestinationId) -> Result<Vec<Scope>> {
        let namespace = self
            .connection
            .query_row(
                "SELECT instance, namespace_id FROM config_destinations
                 WHERE sync = ?1 AND key = ?2 AND namespace_id IS NOT NULL",
                params![destination.sync, destination.destination],
                |row| {
                    Ok(Scope::Namespace {
                        instance: row.get(0)?,
                        id: count(row.get(1)?),
                    })
                },
            )
            .optional()?;
        let mut statement = self.connection.prepare(
            "SELECT copy_instance, copy_key FROM copies
             WHERE kind = 'repository' AND sync = ?1 AND destination = ?2
             ORDER BY copy_key",
        )?;
        let replicas = statement
            .query_map(params![destination.sync, destination.destination], |row| {
                Ok(Scope::Repository {
                    instance: row.get(0)?,
                    key: row.get(1)?,
                })
            })?
            .collect::<Result<Vec<_>>>()?;
        Ok(namespace.into_iter().chain(replicas).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::sqlite::fixtures::*;

    fn dropped(capability: &str) -> Lowered {
        Lowered {
            capability: capability.into(),
            value: DOWNGRADED.into(),
            reason: "dropped".into(),
            lacking: None,
        }
    }

    fn not_held(capability: &str) -> Lowered {
        Lowered {
            capability: capability.into(),
            value: "not_held".into(),
            reason: "role".into(),
            lacking: None,
        }
    }

    fn at(second: i64) -> Timestamp {
        Timestamp::from_second(second).unwrap()
    }

    #[test]
    fn a_capability_is_downgraded_once_and_keeps_its_since() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let visibility = dropped("repository.visibility");
        assert!(
            store
                .capability("home", &visibility.capability)
                .unwrap()
                .is_none()
        );
        assert!(store.downgrade("home", &visibility, at(1_000)).unwrap());
        assert!(!store.downgrade("home", &visibility, at(2_000)).unwrap());
        let row = store
            .capability("home", "repository.visibility")
            .unwrap()
            .unwrap();
        assert_eq!((row.source, row.since), (Source::Outcome, at(1_000)));
        assert!(
            !store
                .lowered(&["other".into()], "repository.visibility")
                .unwrap()
        );
        assert!(
            store
                .lowered(&["other".into(), "home".into()], "repository.visibility")
                .unwrap()
        );
        // Kept across a restart (ST-A3).
        drop(store);
        let store = open(&dir);
        assert!(
            store
                .capability("home", "repository.visibility")
                .unwrap()
                .is_some()
        );
    }

    /// ENG-38: only a probe whose result hash differs from the one recorded with a
    /// downgrade lifts it; one recorded before any probe takes the next probe's hash.
    #[test]
    fn a_downgrade_is_lifted_by_a_probe_with_another_result_only() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let milestone = dropped("issue.milestone");
        store.downgrade("home", &milestone, at(1)).unwrap();
        // Recorded before any probe: the first probe's hash becomes its own.
        let probed = store.probed("home", ("a", "{}"), &[], at(2)).unwrap();
        assert!(probed.lifted.is_empty());
        let probed = store.probed("home", ("a", "{}"), &[], at(3)).unwrap();
        assert!(probed.lifted.is_empty(), "the same result lifts nothing");
        assert!(
            store
                .capability("home", "issue.milestone")
                .unwrap()
                .is_some()
        );
        let probed = store.probed("home", ("b", "{}"), &[], at(4)).unwrap();
        assert_eq!(probed.lifted, ["issue.milestone"]);
        assert!(
            store
                .capability("home", "issue.milestone")
                .unwrap()
                .is_none()
        );

        // A downgrade after a probe is recorded with its hash.
        store.downgrade("home", &milestone, at(5)).unwrap();
        assert!(
            store
                .probed("home", ("b", "{}"), &[], at(6))
                .unwrap()
                .lifted
                .is_empty()
        );
        assert_eq!(
            store
                .probed("home", ("c", "{}"), &[], at(7))
                .unwrap()
                .lifted,
            ["issue.milestone"]
        );
    }

    #[test]
    fn a_probes_rows_follow_its_result_and_an_outcome_never_overrides_them() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let settings = not_held("replica_settings");
        let probed = store
            .probed(
                "home:repository:17",
                ("a", "{}"),
                std::slice::from_ref(&settings),
                at(1),
            )
            .unwrap();
        assert_eq!(probed.lowered, [(settings.clone(), None)]);
        let again = store
            .probed(
                "home:repository:17",
                ("a", "{}"),
                std::slice::from_ref(&settings),
                at(2),
            )
            .unwrap();
        assert!(again.lowered.is_empty(), "recorded once");
        let row = store
            .capability("home:repository:17", "replica_settings")
            .unwrap()
            .unwrap();
        assert_eq!((row.source, row.since), (Source::Probe, at(1)));
        // An outcome doesn't turn a probe's row into its own, and `retry` lifts none.
        assert!(
            !store
                .downgrade("home:repository:17", &dropped("replica_settings"), at(3))
                .unwrap()
        );
        assert!(store.outcome_rows().unwrap().is_empty());
        assert!(
            !store
                .lift("home:repository:17", "replica_settings")
                .unwrap()
        );
        let upgraded = store
            .probed("home:repository:17", ("b", "{}"), &[], at(4))
            .unwrap();
        assert_eq!(
            upgraded.upgraded,
            [("replica_settings".to_string(), "not_held".to_string())]
        );
        assert!(
            store
                .capability("home:repository:17", "replica_settings")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_scope_known_without_a_probe_takes_its_first_probes_hash() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        assert!(!store.has_probe("home:repository:17").unwrap());
        store.known("home:repository:17", at(1)).unwrap();
        assert!(store.has_probe("home:repository:17").unwrap());
        store
            .downgrade("home:repository:17", &dropped("issue.milestone"), at(2))
            .unwrap();
        let probed = store
            .probed("home:repository:17", ("a", "{}"), &[], at(3))
            .unwrap();
        assert!(probed.lifted.is_empty());
    }

    #[test]
    fn a_scope_parses_back_from_its_key_whatever_its_instance_is_named() {
        for instance in ["home", "home:backup", "a:namespace:x"] {
            for scope in [
                Scope::Instance {
                    instance: instance.into(),
                },
                Scope::Namespace {
                    instance: instance.into(),
                    id: 3,
                },
                Scope::Repository {
                    instance: instance.into(),
                    key: "17".into(),
                },
            ] {
                assert_eq!(Scope::parse(&scope.key()), scope);
            }
        }
        // A key naming no finer scope is an instance's.
        assert_eq!(
            Scope::parse("home:project:1"),
            Scope::Instance {
                instance: "home:project:1".into()
            }
        );
    }
}
