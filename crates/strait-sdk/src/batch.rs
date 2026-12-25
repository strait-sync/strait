// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! A write batch's renames (PROTO-28): an item after a rename in the same batch names its
//! replica by the path the engine knew, which the rename moved. A connector writes each
//! item at the replica's path as it stands by then, so that a replayed batch converges.

use std::collections::BTreeMap;

use crate::protocol::{Outcome, RepositoryPath, WriteItem, Written};

/// Where a batch's writes left each replica, by the replica's key.
#[derive(Debug, Default)]
pub struct Moves(BTreeMap<String, RepositoryPath>);

impl Moves {
    /// `item`, its replica at the path an earlier write of the batch left it at.
    pub fn follow(&self, mut item: WriteItem) -> WriteItem {
        if let Some(replica) = &mut item.replica
            && let Some(path) = self.0.get(&replica.key)
        {
            replica.path = path.clone();
        }
        item
    }

    /// Records where a write left its replica: the path the key it answered carries.
    pub fn record(&mut self, result: &Result<Written, Outcome>) {
        if let Ok(written) = result {
            self.0
                .insert(written.key.key.clone(), written.key.path.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Action, ReplicaKey, ReplicaObject, ReplicaSettings};

    fn key(name: &str) -> ReplicaKey {
        ReplicaKey {
            key: "17".into(),
            path: RepositoryPath {
                owner: "replicas".into(),
                name: name.into(),
            },
        }
    }

    fn settings(replica: ReplicaKey) -> WriteItem {
        WriteItem {
            action: Action::Update,
            replica: Some(replica),
            copy: None,
            parent: None,
            mask: Vec::new(),
            object: ReplicaObject::ReplicaSettings(ReplicaSettings {
                features_off: true,
                signpost: None,
                forking_off: None,
                protected_branch: None,
                issue_tracker: None,
                lfs_off: None,
            }),
        }
    }

    #[test]
    fn an_item_after_a_rename_is_written_at_the_new_path() {
        let mut moves = Moves::default();
        assert_eq!(
            moves.follow(settings(key("widgets"))).replica,
            Some(key("widgets"))
        );
        moves.record(&Ok(Written {
            dropped: Vec::new(),
            unfinished: None,
            key: key("sprockets"),
            degraded: Vec::new(),
            copy: None,
            url: None,
            fingerprint: None,
            failed_escapes: Vec::new(),
        }));
        moves.record(&Err(Outcome::NotFound));
        assert_eq!(
            moves.follow(settings(key("widgets"))).replica,
            Some(key("sprockets"))
        );
        let other = ReplicaKey {
            key: "18".into(),
            ..key("widgets")
        };
        assert_eq!(moves.follow(settings(other.clone())).replica, Some(other));
    }
}
