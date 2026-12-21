// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `not_provisioned`: a reason per repository and destination, with its first-seen time
//! (ST-13).

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Row, params};
use strait_sdk::model::{ObjectKind, Origin};

use super::{Sqlite, parse_time, time};
use crate::store::{
    DestinationId, NotProvisioned, NotProvisionedReason, NotProvisionedStore, Result,
};

/// A row's reason and first-seen time, from its columns `at` and `at + 1`.
fn record(row: &Row<'_>, at: usize) -> rusqlite::Result<NotProvisioned> {
    let text: String = row.get(at)?;
    let reason = NotProvisionedReason::parse(&text).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            at,
            rusqlite::types::Type::Text,
            format!("unknown not-provisioned reason {text}").into(),
        )
    })?;
    Ok(NotProvisioned {
        reason,
        since: parse_time(row.get(at + 1)?)?,
    })
}

impl NotProvisionedStore for Sqlite {
    fn not_provisioned(
        &self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<Option<NotProvisioned>> {
        self.connection
            .query_row(
                "SELECT reason, since FROM not_provisioned
                 WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4",
                params![
                    repository.instance,
                    repository.key,
                    destination.sync,
                    destination.destination
                ],
                |row| record(row, 0),
            )
            .optional()
    }

    fn not_provisioned_on(
        &self,
        destination: &DestinationId,
    ) -> Result<Vec<(Origin, NotProvisioned)>> {
        let mut statement = self.connection.prepare(
            "SELECT instance, repository, reason, since FROM not_provisioned
             WHERE sync = ?1 AND destination = ?2
             ORDER BY instance, repository",
        )?;
        statement
            .query_map(params![destination.sync, destination.destination], |row| {
                let origin = Origin {
                    instance: row.get(0)?,
                    kind: ObjectKind::Repository,
                    key: row.get(1)?,
                };
                Ok((origin, record(row, 2)?))
            })?
            .collect()
    }

    fn record_not_provisioned(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
        reason: NotProvisionedReason,
        now: Timestamp,
    ) -> Result<NotProvisioned> {
        self.connection.execute(
            "INSERT INTO not_provisioned (instance, repository, sync, destination, reason, since)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (instance, repository, sync, destination) DO UPDATE
                SET since = CASE WHEN reason = excluded.reason THEN since
                                 ELSE excluded.since END,
                    reason = excluded.reason",
            params![
                repository.instance,
                repository.key,
                destination.sync,
                destination.destination,
                reason.as_str(),
                time(now)
            ],
        )?;
        Ok(self
            .not_provisioned(repository, destination)?
            .expect("just recorded"))
    }

    fn clear_not_provisioned(
        &mut self,
        repository: &Origin,
        destination: &DestinationId,
    ) -> Result<Option<NotProvisioned>> {
        let recorded = self.not_provisioned(repository, destination)?;
        if recorded.is_some() {
            self.connection.execute(
                "DELETE FROM not_provisioned
                 WHERE instance = ?1 AND repository = ?2 AND sync = ?3 AND destination = ?4",
                params![
                    repository.instance,
                    repository.key,
                    destination.sync,
                    destination.destination
                ],
            )?;
        }
        Ok(recorded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::sqlite::fixtures::*;

    #[test]
    fn a_reason_keeps_its_first_seen_time_until_another_takes_its_place() {
        let dir = tempfile::tempdir().unwrap();
        let first = Timestamp::from_second(1_000).unwrap();
        let later = Timestamp::from_second(2_000).unwrap();
        let last = Timestamp::from_second(3_000).unwrap();
        {
            let mut store = open(&dir);
            assert_eq!(
                store
                    .not_provisioned(&repository(), &destination())
                    .unwrap(),
                None
            );
            let recorded = store
                .record_not_provisioned(
                    &repository(),
                    &destination(),
                    NotProvisionedReason::Size,
                    first,
                )
                .unwrap();
            assert_eq!(recorded.since, first);
        }
        // A restart reads it back, and the same reason seen again keeps its time.
        let mut store = open(&dir);
        let again = store
            .record_not_provisioned(
                &repository(),
                &destination(),
                NotProvisionedReason::Size,
                later,
            )
            .unwrap();
        assert_eq!(
            again,
            NotProvisioned {
                reason: NotProvisionedReason::Size,
                since: first
            }
        );
        let other = store
            .record_not_provisioned(
                &repository(),
                &destination(),
                NotProvisionedReason::PathTaken,
                last,
            )
            .unwrap();
        assert_eq!(other.since, last, "another reason starts its own time");
        assert_eq!(
            store.not_provisioned_on(&destination()).unwrap(),
            [(repository(), other)]
        );
        let elsewhere = DestinationId {
            sync: "main".into(),
            destination: "elsewhere".into(),
        };
        assert!(store.not_provisioned_on(&elsewhere).unwrap().is_empty());

        assert_eq!(
            store
                .clear_not_provisioned(&repository(), &destination())
                .unwrap(),
            Some(other)
        );
        assert_eq!(
            store
                .clear_not_provisioned(&repository(), &destination())
                .unwrap(),
            None
        );
    }

    #[test]
    fn reasons_round_trip_and_only_a_path_needs_a_person() {
        for reason in [
            NotProvisionedReason::ObjectFormat,
            NotProvisionedReason::Size,
            NotProvisionedReason::PathTaken,
            NotProvisionedReason::PathColliding,
            NotProvisionedReason::NamespaceFull,
            NotProvisionedReason::NoLfsServer,
        ] {
            assert_eq!(NotProvisionedReason::parse(reason.as_str()), Some(reason));
        }
        assert!(NotProvisionedReason::NamespaceFull.action_needed());
        assert!(!NotProvisionedReason::Size.action_needed());
        assert!(!NotProvisionedReason::ObjectFormat.action_needed());
        assert!(!NotProvisionedReason::NoLfsServer.action_needed());
        assert!(NotProvisionedReason::PathTaken.action_needed());
        assert_eq!(NotProvisionedReason::parse("full"), None);
    }
}
