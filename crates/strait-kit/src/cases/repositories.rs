// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What a forge takes for a repository's name, and what one runs: KIT-C12 and KIT-C19.

use strait_sdk::model::Visibility;
use strait_sdk::pins::{Provocation, RefusedName};
use strait_sdk::protocol::{Action, DerivePath, Outcome, ReplicaObject, ReplicaSettings};

use super::{README, World, item, whole};
use crate::report::{Checked, Fact, Flaw, Parts, ensure};
use crate::stage::{Push, Runs, Tag};

/// The names KIT-C12 tries on every forge, those a connector pins as refused among them. Which
/// characters a run of special ones is made of is each forge's own, so its connector's to pin.
const NAMES: [RefusedName; 5] = [
    RefusedName::Whole(".github"),
    RefusedName::Ending(".wiki"),
    RefusedName::Ending(".rss"),
    RefusedName::Ending(".atom"),
    RefusedName::Ending(".git"),
];

impl World<'_> {
    /// KIT-C12.
    pub(super) async fn names(&self, parts: &mut Parts) {
        if let Err(flaw) = self.destination() {
            return parts.add("a repository's name", Err(flaw));
        }
        let pinned = self.subject.pins.refused_names;
        let others = NAMES.iter().filter(|name| !pinned.contains(name));
        let named = pinned.iter().map(|name| (name, true));
        let named = named.chain(others.map(|name| (name, false)));
        for (index, (name, refused)) in named.enumerate() {
            // One a prefix can be on is this run's own, and no other name of it.
            let (told, name) = match name {
                RefusedName::Ending(ending) => {
                    (*ending, self.name(&format!("name{index}{ending}")))
                }
                RefusedName::Whole(name) => (*name, name.to_string()),
            };
            let (what, checked) = match refused {
                true => (
                    "a name the forge refuses",
                    self.refused_then_derived(&name).await,
                ),
                false => ("a name the forge takes", self.taken_as_it_is(&name).await),
            };
            parts.add(what, checked.map_err(|flaw| flaw.with(Fact::Word(told))));
        }
    }

    async fn refused_then_derived(&self, name: &str) -> Checked {
        let pinned = self.pinned(Provocation::RefusedName)?;
        let mark = self.main().traffic.mark();
        let raw = self.created_at(name).await?;
        self.answered(self.main(), mark, &raw, pinned)?;
        let derived = self.derived(name).await?;
        ensure(derived != name, "the connector derives the refused name")?;
        self.taken(&derived).await
    }

    /// A name of the spec's list its connector doesn't pin as refused goes unchanged.
    async fn taken_as_it_is(&self, name: &str) -> Checked {
        let derived = self.derived(name).await?;
        ensure(
            derived == name,
            "the connector derives another path of a name it doesn't pin as refused",
        )?;
        self.taken(name).await
    }

    async fn derived(&self, name: &str) -> Result<String, Flaw> {
        let derive = DerivePath { name: name.into() };
        Ok(self.main().connector.derive_path(derive).await?.name)
    }

    async fn taken(&self, path: &str) -> Checked {
        match self.created_at(path).await? {
            Ok(named) => ensure(named == path, "the forge gives the path another name"),
            // Someone else's, or one an earlier run deleted whose path the forge keeps for
            // days: a name it refuses would be refused before that.
            Err(Outcome::PathTaken) => Ok(()),
            Err(outcome) => {
                Err(Flaw::failed("the forge refuses the path").with(Fact::Outcome(outcome.name())))
            }
        }
    }

    /// Creates a repository at `path`, and returns the name the forge gives it. One without the
    /// run's prefix goes at once: no later run could tell it from someone else's (KIT-16).
    async fn created_at(&self, path: &str) -> Result<Result<String, Outcome>, Flaw> {
        let (party, namespace) = (self.main(), &self.subject.namespace);
        let created = self.create(party, namespace, path, Visibility::Private);
        let created = match created.await {
            Ok(written) => whole(written)?.key.path,
            Err(outcome) => return Ok(Err(outcome)),
        };
        if !created.name.starts_with(&self.prefix) {
            self.subject.stage.delete_repository(&created).await?;
        }
        Ok(Ok(created.name))
    }

    /// KIT-C19.
    pub(super) async fn workflows(&self, parts: &mut Parts) {
        if !self.subject.pins.features_off_stop_workflows {
            let none = Flaw::skipped("the connector pins nothing of workflows");
            return parts.add("a workflow", Err(none));
        }
        let runs = self.workflow_runs_elsewhere().await;
        parts.add("a workflow of a repository with every feature", runs);
        let none = self.workflow_runs_nowhere().await;
        parts.add("a workflow of a replica with its features off", none);
    }

    async fn push_workflow(&self, at: &strait_sdk::protocol::RepositoryPath) -> Checked {
        let stage = &self.subject.stage;
        let workflow = stage.workflow()?;
        let push = Push {
            files: &[README[0], workflow],
            tag: Some(Tag {
                name: "v1",
                tagged_at: None,
            }),
            ..Push::default()
        };
        Ok(stage.push(at, push).await?)
    }

    /// Without this the other half would prove nothing: that nothing runs where nothing would.
    async fn workflow_runs_elsewhere(&self) -> Checked {
        self.destination()?;
        let stage = &self.subject.stage;
        let path = self.path("runs");
        stage.create_repository(&path).await?;
        self.push_workflow(&path).await?;
        for (trigger, runs) in by_trigger(stage.runs(&path).await?) {
            let ran = ensure(runs > 0, "it doesn't run there either");
            ran.map_err(|flaw| flaw.with(Fact::Word(trigger)))?;
        }
        Ok(())
    }

    async fn workflow_runs_nowhere(&self) -> Checked {
        let replica = self.replica("no-runs", Visibility::Public).await?;
        let settings = ReplicaObject::ReplicaSettings(ReplicaSettings {
            features_off: true,
            forking_off: None,
            issue_tracker: None,
            lfs_off: None,
            protected_branch: None,
            signpost: None,
        });
        let settings = item(Action::Update, &replica, settings, &[]);
        whole(self.write(self.main(), settings).await?)?;
        self.push_workflow(&replica.path).await?;
        for (trigger, runs) in by_trigger(self.subject.stage.runs(&replica.path).await?) {
            let ran = ensure(runs == 0, "it runs");
            ran.map_err(|flaw| flaw.with(Fact::Word(trigger)))?;
        }
        Ok(())
    }
}

/// The three of KIT-C19, each named.
fn by_trigger(runs: Runs) -> [(&'static str, u64); 3] {
    [
        ("on a push", runs.branches),
        ("on a tag push", runs.tags),
        ("on a schedule", runs.schedules),
    ]
}
