// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! Keys: a source's, which the engine compares with the objects it knows, and a replica's,
//! native objects among them. Never with the content of any.

use strait_sdk::model::ObjectKind;
use strait_sdk::protocol::{
    IncompleteObject, Keys, KeysFound, KeysIn, ObjectKey, Outcome, RepositoryPath,
};

use crate::{FakeForge, api};

impl FakeForge {
    /// The keys of a repository's issues, in one request: alone, or, for the reconciliation
    /// pass, with their stamps and relations. An issue whose relations the forge can't serve
    /// is incomplete, and listed all the same.
    pub(crate) async fn issue_keys(&self, arguments: Keys) -> Result<KeysFound, Outcome> {
        if arguments.kind != ObjectKind::Issue {
            return Err(Outcome::refused(format!("the keys of {}", arguments.kind)));
        }
        let mut found = KeysFound {
            keys: Vec::new(),
            relations: Vec::new(),
            incomplete: Vec::new(),
        };
        if !arguments.reconciling.unwrap_or(false) {
            let RepositoryPath { owner, name } = &arguments.path;
            let url = self.api(["repositories", owner, name, "issue-ids"]);
            let ids: Vec<u64> = self.get(url).await?;
            found.keys.extend(ids.into_iter().map(|id| ObjectKey {
                key: id.to_string(),
                updated_at: None,
            }));
            return Ok(found);
        }
        for key in self.keys_at(&arguments.path, arguments.kind).await? {
            match key.relations {
                Some(relations) => {
                    let relations = self.issue_relations(key.id, relations);
                    found.relations.push(relations);
                }
                None => found.incomplete.push(IncompleteObject {
                    origin: self.origin(ObjectKind::Issue, key.id),
                    reason: "the forge couldn't serve its relations".into(),
                    fields: vec!["relations".into()],
                }),
            }
            found.keys.push(stamped(key.id, key.updated_at));
        }
        Ok(found)
    }

    /// The keys of a replica's objects of one kind, with their stamps, in one request.
    pub(crate) async fn replica_keys(&self, arguments: KeysIn) -> Result<KeysFound, Outcome> {
        let KeysIn { kind, replica } = arguments;
        if !matches!(
            kind,
            ObjectKind::Issue
                | ObjectKind::Comment
                | ObjectKind::Label
                | ObjectKind::Milestone
                | ObjectKind::Release
        ) {
            return Err(Outcome::refused(format!("the keys of {kind}")));
        }
        let keys = self.keys_at(&replica.path, kind).await?;
        Ok(KeysFound {
            keys: keys
                .into_iter()
                .map(|key| stamped(key.id, key.updated_at))
                .collect(),
            relations: Vec::new(),
            incomplete: Vec::new(),
        })
    }

    async fn keys_at(
        &self,
        path: &RepositoryPath,
        kind: ObjectKind,
    ) -> Result<Vec<api::Key>, Outcome> {
        let mut url = self.api(["repositories", &path.owner, &path.name, "keys"]);
        url.query_pairs_mut().append_pair("kind", kind.as_str());
        self.get(url).await
    }
}

fn stamped(id: u64, updated_at: jiff::Timestamp) -> ObjectKey {
    ObjectKey {
        key: id.to_string(),
        updated_at: Some(updated_at),
    }
}
