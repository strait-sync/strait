// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The rows of `capabilities` that name a neutralisation technique (NEU-20), and
//! `scratch_proofs` (NEU-19, ST-16).

use jiff::Timestamp;
use rusqlite::types::Type;
use rusqlite::{OptionalExtension, params};
use strait_sdk::protocol::{DeclaredTechnique, ScratchProof};

use super::{Sqlite, parse_time, time};
use crate::store::Result;
use crate::store::techniques::{RecordedProof, RecordedTechnique, TechniqueStore, capability_of};

/// The condition on `capabilities` of the rows that name a technique, which no result of the
/// instance's probe covers.
pub(super) const TECHNIQUES: &str = "capability GLOB 'neutralisation.*.*'";

/// The technique a row holds; none for one this release doesn't know, which its syntax's
/// fallback replaces.
fn declared(capability: &str, value: &str, reason: &str) -> Option<DeclaredTechnique> {
    let mut parts = capability.splitn(3, '.').skip(1);
    Some(DeclaredTechnique {
        place: parts.next()?.parse().ok()?,
        syntax: parts.next()?.parse().ok()?,
        technique: value.parse().ok()?,
        reason: reason.parse().ok()?,
    })
}

fn unreadable(column: usize, error: serde_json::Error) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(column, Type::Text, error.into())
}

impl TechniqueStore for Sqlite {
    fn techniques(&self, instance: &str) -> Result<Vec<RecordedTechnique>> {
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT capability, value, reason, version FROM capabilities
              WHERE scope = ?1 AND {TECHNIQUES} ORDER BY capability"
        ))?;
        let rows = statement.query_map(params![instance], |row| {
            let text = |column| row.get::<_, String>(column);
            let declared = declared(&text(0)?, &text(1)?, &text(2)?);
            let version = row.get(3)?;
            Ok(declared.map(|declared| RecordedTechnique { declared, version }))
        })?;
        rows.filter_map(rusqlite::Result::transpose).collect()
    }

    fn record_techniques(
        &mut self,
        instance: &str,
        techniques: &[RecordedTechnique],
        at: Timestamp,
    ) -> Result<()> {
        let transaction = self.connection.transaction()?;
        let kept: Vec<String> = techniques
            .iter()
            .map(|technique| capability_of(&technique.declared))
            .collect();
        // A list of strings: it always serializes.
        let kept = serde_json::to_string(&kept).unwrap_or_default();
        transaction.execute(
            &format!(
                "DELETE FROM capabilities
                  WHERE scope = ?1 AND {TECHNIQUES}
                    AND capability NOT IN (SELECT value FROM json_each(?2))"
            ),
            params![instance, kept],
        )?;
        for technique in techniques {
            let declared = &technique.declared;
            transaction.execute(
                "INSERT INTO capabilities (scope, capability, value, source, since, reason,
                                           version)
                 VALUES (?1, ?2, ?3, 'probe', ?4, ?5, ?6)
                 ON CONFLICT (scope, capability) DO UPDATE
                    SET since = iif(value = excluded.value AND reason = excluded.reason,
                                    since, excluded.since),
                        value = excluded.value, reason = excluded.reason,
                        version = excluded.version",
                params![
                    instance,
                    capability_of(declared),
                    declared.technique.to_string(),
                    time(at),
                    declared.reason.to_string(),
                    technique.version
                ],
            )?;
        }
        transaction.commit()
    }

    fn scratch_proof(&self, instance: &str) -> Result<Option<RecordedProof>> {
        self.connection
            .query_row(
                "SELECT namespace, connector, version, failure, proven, at
                   FROM scratch_proofs WHERE instance = ?1",
                params![instance],
                |row| {
                    let failure = row.get::<_, Option<String>>(3)?;
                    let failure = failure.map(serde_json::Value::String);
                    Ok(RecordedProof {
                        namespace: row.get(0)?,
                        connector: row.get(1)?,
                        proof: ScratchProof {
                            version: row.get(2)?,
                            failure: serde_json::from_value(failure.into())
                                .map_err(|error| unreadable(3, error))?,
                            proven: serde_json::from_str(&row.get::<_, String>(4)?)
                                .map_err(|error| unreadable(4, error))?,
                        },
                        at: parse_time(row.get(5)?)?,
                    })
                },
            )
            .optional()
    }

    fn record_scratch_proof(
        &mut self,
        instance: &str,
        proof: Option<&RecordedProof>,
    ) -> Result<()> {
        let Some(recorded) = proof else {
            self.connection.execute(
                "DELETE FROM scratch_proofs WHERE instance = ?1",
                params![instance],
            )?;
            return Ok(());
        };
        let proof = &recorded.proof;
        self.connection.execute(
            "INSERT OR REPLACE INTO scratch_proofs
                 (instance, namespace, connector, version, failure, proven, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                instance,
                recorded.namespace,
                recorded.connector,
                proof.version,
                proof.failure.map(|failure| failure.to_string()),
                // Plain structs of the protocol: they always serialize.
                serde_json::to_string(&proof.proven).unwrap_or_default(),
                time(recorded.at)
            ],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use strait_sdk::protocol::{
        ScratchFailure, Syntax, SyntaxPlace, Technique, TechniqueReason, TextKind,
    };

    use super::*;
    use crate::store::CapabilityStore;
    use crate::store::capabilities::Lowered;
    use crate::store::sqlite::fixtures::open;

    fn technique(
        syntax: Syntax,
        technique: Technique,
        reason: TechniqueReason,
    ) -> RecordedTechnique {
        RecordedTechnique {
            declared: DeclaredTechnique {
                syntax,
                place: TextKind::Body,
                technique,
                reason,
            },
            version: Some("17.0.3".into()),
        }
    }

    fn at(second: i64) -> Timestamp {
        Timestamp::from_second(second).unwrap()
    }

    /// ST-16: a row since when its technique and reason hold; and a syntax the connector no
    /// longer has a technique for has none.
    #[test]
    fn techniques_replace_those_recorded_and_keep_their_since() {
        use {Syntax::*, Technique::*, TechniqueReason::*};
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        assert_eq!(store.techniques("home").unwrap(), []);
        let first = [
            technique(Mention, InlineCode, UnprovenVersion),
            technique(Number, InlineCode, UnprovenVersion),
            technique(WikiLink, InlineCode, UnprovenVersion),
        ];
        store.record_techniques("home", &first, at(1)).unwrap();
        store.record_techniques("other", &first, at(1)).unwrap();
        assert_eq!(store.techniques("home").unwrap(), first);

        let second = [
            technique(Mention, InlineCode, UnprovenVersion),
            technique(Number, EmptyComment, VersionTable),
        ];
        store.record_techniques("home", &second, at(2)).unwrap();
        assert_eq!(store.techniques("home").unwrap(), second);
        assert_eq!(store.techniques("other").unwrap(), first);
        let since = |syntax: &str| {
            let capability = format!("neutralisation.body.{syntax}");
            let row = store.capability("home", &capability).unwrap().unwrap();
            row.since
        };
        assert_eq!((since("number"), since("mention")), (at(2), at(1)));
    }

    /// The probe's own result says nothing of the techniques: it upgrades and lifts none.
    #[test]
    fn a_probes_result_leaves_the_techniques_as_they_are() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        let techniques = [technique(
            Syntax::Mention,
            Technique::EmptyComment,
            TechniqueReason::Scratch,
        )];
        store.record_techniques("home", &techniques, at(1)).unwrap();
        let lowered = Lowered {
            capability: "release.name".into(),
            value: "degraded".into(),
            reason: "forge".into(),
            lacking: None,
        };
        let probed = store
            .probed("home", ("a", "{}"), &[lowered], at(2))
            .unwrap();
        assert_eq!((probed.lowered.len(), probed.upgraded.len()), (1, 0));
        let probed = store.probed("home", ("b", "{}"), &[], at(3)).unwrap();
        assert_eq!(
            probed.upgraded,
            [("release.name".into(), "degraded".into())]
        );
        assert_eq!(store.techniques("home").unwrap(), techniques);
    }

    #[test]
    fn a_scratch_proof_is_recorded_whole_replaced_and_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir);
        assert_eq!(store.scratch_proof("home").unwrap(), None);
        let mut recorded = RecordedProof {
            namespace: "scratch".into(),
            connector: "0.1.0".into(),
            proof: ScratchProof {
                version: "17.0.3".into(),
                failure: Some(ScratchFailure::Unproven),
                proven: vec![SyntaxPlace {
                    syntax: Syntax::Mention,
                    place: TextKind::Title,
                }],
            },
            at: at(1),
        };
        for failure in [Some(ScratchFailure::Unproven), None] {
            recorded.proof.failure = failure;
            store.record_scratch_proof("home", Some(&recorded)).unwrap();
            let read = store.scratch_proof("home").unwrap();
            assert_eq!(read.as_ref(), Some(&recorded));
        }
        assert_eq!(store.scratch_proof("other").unwrap(), None);
        store.record_scratch_proof("home", None).unwrap();
        assert_eq!(store.scratch_proof("home").unwrap(), None);
    }
}
