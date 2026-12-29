// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The neutralisation technique in use for each syntax on a destination's instance (NEU-15 to
//! NEU-20): what its connector's probe proved, as capability rows, which every text is composed
//! with. A technique that changes renders the copies there again (ENG-38).
//!
//! The probe runs in a replica of the destination: one with none has no text to write, and its
//! first replica's creation runs it. Afterwards it runs as the other probes do: at start, when
//! the instance's version or the account changes, and daily (ENG-36). It writes nowhere but in
//! the instance's scratch namespace, if the configuration names one (NEU-19).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use jiff::Timestamp;
use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{
    ComposeText, Composed, Outcome, ProbeTechniques, ScratchFailure, ScratchNamespace,
    TechniqueReason, TextKind,
};
use strait_sdk::techniques::is_proof;
use tokio::sync::Mutex;

use super::capabilities::DAILY;
use super::{Destination, Run};
use crate::Error;
use crate::store::{
    CapabilityStore, RecordedProof, RecordedTechnique, Scope, TechniqueStore, capability_of,
};

/// The probes of the techniques that ran in this process, by instance and credential. Those of
/// one instance run one at a time: side by side, they would write the same proof twice.
#[derive(Clone, Default)]
pub(crate) struct Probes(Rc<RefCell<BTreeMap<String, Rc<Mutex<Rounds>>>>>);

type Rounds = BTreeMap<String, Round>;

/// What a probe of the techniques last ran on, and when.
struct Round {
    version: Option<String>,
    account: u64,
    at: Timestamp,
}

impl Round {
    /// Whether it stands for a probe that would run now.
    fn stands_for(&self, now: &Round) -> bool {
        (&self.version, self.account) == (&now.version, now.account)
            && now.at.duration_since(self.at) < DAILY
    }
}

impl Probes {
    fn of(&self, instance: &str) -> Rc<Mutex<Rounds>> {
        let mut instances = self.0.borrow_mut();
        instances.entry(instance.to_string()).or_default().clone()
    }
}

impl RecordedProof {
    /// Whether it stands at `now` for a proof with the same connector in the same namespace. One
    /// that was stored and failed is written again a day later; one that stored nothing, for want
    /// of access say, costs a request, and runs with every probe.
    fn stands(&self, namespace: &str, connector: &str, now: Timestamp) -> bool {
        let same = self.namespace == namespace && self.connector == connector;
        same && match self.proof.failure {
            None => true,
            Some(ScratchFailure::Unproven | ScratchFailure::Unreadable) => {
                now.duration_since(self.at) < DAILY
            }
            Some(ScratchFailure::NotFound | ScratchFailure::NoAccess | ScratchFailure::Refused) => {
                false
            }
        }
    }
}

impl Run<'_> {
    /// The texts of one object as `destination`'s connector writes them (ENG-42), with the
    /// techniques in use on its instance: any other syntax takes its fallback. `command_ran`
    /// composes their restore, once the destination ran a command in them (ENG-57).
    pub(super) async fn compose<const TEXTS: usize>(
        &self,
        destination: &Destination,
        texts: [ComposeText; TEXTS],
        command_ran: bool,
    ) -> Result<[Composed; TEXTS], Error> {
        let techniques = self.store.techniques(&destination.connected.instance)?;
        let techniques = techniques.into_iter().map(|recorded| recorded.declared);
        destination
            .compose(texts, techniques.collect(), command_ran)
            .await
    }

    /// Probes the techniques of `destination` when that is due, and records what it found. An
    /// instance that fails to answer leaves those of its version in use: the next cycle asks
    /// again.
    pub(super) async fn prove(&mut self, destination: &Destination) -> Result<(), Error> {
        let connected = &destination.connected;
        let Some(account) = &destination.account else {
            return Ok(());
        };
        let Some(replica) = self.store.held(&destination.id)?.into_iter().next() else {
            return Ok(());
        };
        let probes = self.technique_probes.of(&connected.instance);
        let mut rounds = probes.lock().await;
        let round = Round {
            version: destination.version.clone(),
            account: account.id,
            at: self.clock.now(),
        };
        let last = rounds.get(&connected.credential_key);
        if last.is_some_and(|last| last.stands_for(&round)) {
            return Ok(());
        }
        let before = self.store.techniques(&connected.instance)?;
        // A version the probe couldn't read isn't a new one.
        if round.version.is_none() && !before.is_empty() {
            return Ok(());
        }
        let connector = connected.connector.manifest().version;
        let configured = &self.config.instances[&connected.instance];
        let scratch = match &configured.scratch_namespace {
            Some(namespace) => {
                let recorded = self.store.scratch_proof(&connected.instance)?;
                let last = recorded.filter(|last| last.stands(namespace, &connector, round.at));
                Some(ScratchNamespace {
                    namespace: namespace.clone(),
                    last: last.map(|last| last.proof),
                })
            }
            None => None,
        };
        let probed = connected
            .connector
            .probe_techniques(ProbeTechniques {
                account: account.clone(),
                version: round.version.clone(),
                replica: Some(replica.path),
                scratch: scratch.clone(),
            })
            .await;
        let probed = match self.settle(connected, probed)? {
            Ok(probed) => probed,
            Err(outcome) => return self.unprobed(destination, &outcome),
        };
        let last = scratch.as_ref().and_then(|scratch| scratch.last.as_ref());
        if probed.scratch.is_none() || probed.scratch.as_ref() != last {
            let proof = probed.scratch.zip(scratch);
            let recorded = proof.map(|(proof, scratch)| RecordedProof {
                namespace: scratch.namespace,
                connector,
                proof,
                at: round.at,
            });
            self.record_proof(&connected.instance, recorded.as_ref())?;
        }
        let found = probed.techniques.into_iter().map(|declared| {
            let found = RecordedTechnique {
                declared,
                version: round.version.clone(),
            };
            kept(&before, &found).cloned().unwrap_or(found)
        });
        self.record_techniques(&connected.instance, &before, &found.collect::<Vec<_>>())?;
        rounds.insert(connected.credential_key.clone(), round);
        Ok(())
    }

    /// What becomes of the techniques in use when their probe fails: those proven on another
    /// version prove nothing of this one, whose syntaxes take their fallbacks until a probe
    /// answers (NEU-18).
    pub(super) fn unprobed(
        &mut self,
        destination: &Destination,
        outcome: &Outcome,
    ) -> Result<(), Error> {
        let instance = &destination.connected.instance;
        tracing::warn!(
            instance,
            "the probe of the neutralisation techniques failed, and runs again at the next \
             cycle: {outcome}"
        );
        // One the probe couldn't read isn't a new one.
        if destination.version.is_none() {
            return Ok(());
        }
        let before = self.store.techniques(instance)?;
        let mut found = before.clone();
        found.retain(|technique| technique.version == destination.version);
        self.record_techniques(instance, &before, &found)
    }

    /// Records the last proof of an instance's scratch namespace: none once nothing takes one.
    fn record_proof(&mut self, instance: &str, proof: Option<&RecordedProof>) -> Result<(), Error> {
        if let Some(failure) = proof.and_then(|recorded| recorded.proof.failure) {
            tracing::warn!(
                instance,
                "the scratch namespace didn't prove every neutralisation technique: {failure}"
            );
        }
        Ok(self.store.record_scratch_proof(instance, proof)?)
    }

    /// Records the techniques in use on an instance: each change logged first, the copies whose
    /// texts it changes queued again, then the rows.
    fn record_techniques(
        &mut self,
        instance: &str,
        before: &[RecordedTechnique],
        found: &[RecordedTechnique],
    ) -> Result<(), Error> {
        let scope = Scope::Instance {
            instance: instance.to_string(),
        };
        let mut rewritten = Vec::new();
        let mut changed = false;
        for technique in found {
            let declared = &technique.declared;
            let was = recorded_for(before, technique).map(|was| &was.declared);
            if was == Some(declared) {
                continue;
            }
            changed = true;
            let value = declared.technique.to_string();
            let from = was.map(|was| was.technique.to_string());
            self.log_capability(
                &scope,
                &capability_of(declared),
                from.as_deref(),
                Some(&value),
            )?;
            // What was written before any probe took the fallbacks.
            let rewrites = was.map_or(is_proof(declared.reason), |was| {
                was.technique != declared.technique
            });
            if rewrites {
                rewritten.push(declared.place);
            }
        }
        let gone = before
            .iter()
            .filter(|was| recorded_for(found, was).is_none());
        for was in gone {
            changed = true;
            let from = was.declared.technique.to_string();
            self.log_capability(&scope, &capability_of(&was.declared), Some(&from), None)?;
            if is_proof(was.declared.reason) {
                rewritten.push(was.declared.place);
            }
        }
        if changed {
            let proven = found
                .iter()
                .filter(|technique| is_proof(technique.declared.reason));
            tracing::info!(
                instance,
                proven = proven.count(),
                of = found.len(),
                "the neutralisation techniques in use changed"
            );
        }
        // A title is an issue's: a release's is written as it is.
        if !rewritten.is_empty() {
            self.store.requeue(&scope, ObjectKind::Issue)?;
        }
        if rewritten.contains(&TextKind::Body) {
            self.store.requeue(&scope, ObjectKind::Comment)?;
            self.store.requeue(&scope, ObjectKind::Release)?;
        }
        let now = self.clock.now();
        Ok(self.store.record_techniques(instance, found, now)?)
    }
}

/// The technique `recorded` holds for the syntax and the place of `of`.
fn recorded_for<'a>(
    recorded: &'a [RecordedTechnique],
    of: &RecordedTechnique,
) -> Option<&'a RecordedTechnique> {
    let place =
        |technique: &RecordedTechnique| (technique.declared.syntax, technique.declared.place);
    recorded
        .iter()
        .find(|technique| place(technique) == place(of))
}

/// The recorded technique that stays in place of `found`: one the render endpoint proved on the
/// same version, where it wasn't there to ask this time (NEU-16).
fn kept<'a>(
    before: &'a [RecordedTechnique],
    found: &RecordedTechnique,
) -> Option<&'a RecordedTechnique> {
    recorded_for(before, found).filter(|was| {
        found.declared.reason == TechniqueReason::NoRenderEndpoint
            && was.declared.reason == TechniqueReason::RenderEndpoint
            && was.version == found.version
    })
}
