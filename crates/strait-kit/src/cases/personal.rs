// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What a user's own namespace takes and shows: KIT-C24 and KIT-C25.

use strait_sdk::model::Visibility;
use strait_sdk::pins::Provocation;
use strait_sdk::protocol::{
    Action, Known, Namespace, Outcome, ReplicaKey, ReplicaObject, ReplicaRepository, RepositoryPath,
};

use super::{World, item, repository, whole};
use crate::report::{Checked, Fact, Flaw, Parts, ensure};
use crate::stage::Made;
use crate::subject::{Party, Personal};

impl World<'_> {
    /// KIT-C24.
    pub(super) async fn personal_destination(&self, parts: &mut Parts) {
        let personal = match (&self.subject.personal, self.destination()) {
            (_, Err(flaw)) => return parts.add("a personal destination", Err(flaw)),
            (None, _) => {
                let none = Flaw::skipped("the instance has no user of the kit's");
                return parts.add("a personal destination", Err(none));
            }
            (Some(personal), Ok(())) => personal,
        };
        let lived = self.personal_replica(personal).await;
        parts.add("a replica of the user's", lived);
        let refused = self.not_theirs(&personal.namespace).await;
        parts.add("the organization's credential on the user", refused);
        let full = self.full_namespace(personal).await;
        parts.add("a create past the user's limit", full);
    }

    /// A replica from its creation to its deletion, by its owner's credential.
    async fn personal_replica(&self, personal: &Personal) -> Checked {
        let Personal {
            party, namespace, ..
        } = personal;
        let (name, renamed) = (self.name("mine"), self.name("mine-renamed"));
        let created = self.create(party, namespace, &name, Visibility::Public);
        let mut key = whole(created.await?)?.key;
        let to = |archived: Option<bool>, visibility| ReplicaRepository {
            archived,
            ..repository(&renamed, visibility)
        };
        let changes = [
            ("name", to(None, Visibility::Public)),
            ("visibility", to(None, Visibility::Private)),
            ("archived", to(Some(true), Visibility::Private)),
        ];
        for (field, repository) in changes {
            key = self.change(party, &key, repository, &[field]).await?;
        }
        let stored = self.replica_of(personal, &key).await?;
        ensure(
            stored.name == renamed
                && stored.visibility == Visibility::Private
                && stored.archived == Some(true),
            "a change of a replica of the user's isn't kept",
        )?;
        let delete = ReplicaObject::Repository(stored);
        whole(
            self.write(party, item(Action::Delete, &key, delete, &[]))
                .await?,
        )?;
        let gone = self.replica_of(personal, &key).await.is_err();
        ensure(gone, "a deleted replica is still read")
    }

    async fn replica_of(
        &self,
        personal: &Personal,
        key: &ReplicaKey,
    ) -> Result<ReplicaRepository, Flaw> {
        let read = strait_sdk::protocol::ReadCopy {
            replica: key.clone(),
            parent: None,
            kind: strait_sdk::model::ObjectKind::Repository,
            copy: None,
        };
        match personal.party.connector.read_copy(read).await? {
            ReplicaObject::Repository(stored) => Ok(stored),
            _ => Err(Flaw::failed("a replica reads back as another kind")),
        }
    }

    async fn full_namespace(&self, personal: &Personal) -> Checked {
        let pinned = self.pinned(Provocation::FullNamespace)?;
        let limit = personal.limit;
        let limit = limit.ok_or_else(|| Flaw::skipped("the instance sets the user no limit"))?;
        let Personal {
            party, namespace, ..
        } = personal;
        let held = self.subject.stage.repositories(&namespace.login).await?;
        for index in held.len()..limit {
            let name = self.name(&format!("filler{index}"));
            let filler = self.create(party, namespace, &name, Visibility::Private);
            whole(filler.await?)?;
        }
        let mark = party.traffic.mark();
        let name = self.name("one-too-many");
        let past = self.create(party, namespace, &name, Visibility::Private);
        self.answered(party, mark, &past.await, pinned)
    }

    /// KIT-C25.
    pub(super) async fn personal_source(&self, parts: &mut Parts) {
        let personal = match (&self.subject.personal, self.source()) {
            (_, Err(flaw)) => return parts.add("a personal source", Err(flaw)),
            (None, _) => {
                let none = Flaw::skipped("the instance has no user of the kit's");
                return parts.add("a personal source", Err(none));
            }
            (Some(personal), Ok(())) => personal,
        };
        let owned = self.owned(&personal.namespace).await;
        if let Some((owned, shared)) = parts.needs("what the user owns", owned) {
            for party in std::iter::once(&personal.party).chain(&personal.others) {
                let swept = self.owned_alone(party, &personal.namespace, (&owned, &shared));
                parts.add("what the user owns", swept.await);
            }
        }
        let refused = self.not_theirs(&personal.namespace).await;
        parts.add("the organization's credential on the user", refused);
        let resolved = self.namespaces_resolve(&personal.party, &personal.namespace);
        parts.add("the recorded ids", resolved.await);
    }

    /// A repository the user owns, and one they only collaborate on.
    async fn owned(&self, namespace: &Namespace) -> Result<(Made, Made), Flaw> {
        let stage = &self.subject.stage;
        let path = RepositoryPath {
            owner: namespace.login.clone(),
            name: self.name("owned"),
        };
        let owned = stage.create_repository(&path).await?;
        Ok((owned, stage.collaboration().await?))
    }

    async fn owned_alone(
        &self,
        party: &Party,
        namespace: &Namespace,
        (owned, shared): (&Made, &Made),
    ) -> Checked {
        let known = Known::default();
        let swept = party.connector.detect(namespace, None, &known).await?;
        let holds = |key: &str| {
            let mut swept = swept.repositories.iter();
            swept.any(|swept| swept.repository.origin.key == key)
        };
        ensure(
            holds(&owned.key),
            "the sweep doesn't return a repository the user owns",
        )?;
        ensure(
            !holds(&shared.key),
            "the sweep returns a repository the user only collaborates on",
        )
    }

    /// The organization's credential isn't the user's, and its probe says so of their namespace.
    async fn not_theirs(&self, namespace: &Namespace) -> Checked {
        match self.main().probe(namespace).await {
            Ok(probe) => {
                let owns = probe.namespace_owner.unwrap_or(false);
                let same = probe
                    .namespace
                    .is_some_and(|found| found.id == probe.account.id);
                ensure(
                    !owns && !same,
                    "the probe takes another account's credential for the user's",
                )
            }
            Err(Outcome::NotFound | Outcome::NoAccess | Outcome::Refused { .. }) => Ok(()),
            Err(outcome) => Err(outcome.into()),
        }
    }

    async fn namespaces_resolve(&self, party: &Party, namespace: &Namespace) -> Checked {
        let mut recorded = Vec::new();
        for (party, namespace) in [(party, namespace), (self.main(), &self.subject.namespace)] {
            let probe = party.probe(namespace).await?;
            let found = probe.namespace;
            let found = found.ok_or_else(|| Flaw::failed("the probe finds no namespace"))?;
            recorded.push((found.id, found.login));
        }
        let ids = recorded.iter().map(|(id, _)| *id).collect();
        let resolved = self.resolve(party, ids).await?;
        let unknown = recorded
            .iter()
            .filter(|one| !resolved.contains(one))
            .count();
        match unknown {
            0 => Ok(()),
            unknown => Err(Flaw::failed("a recorded id resolves to no such account")
                .with(Fact::Number(unknown as u64))),
        }
    }
}
