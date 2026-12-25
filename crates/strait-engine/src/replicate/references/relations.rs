// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The relations an issue's copy shows, resolved by the origin of the issue at the other end,
//! which the state names, and not by a number a text gives (ENG-49).

use std::collections::BTreeMap;

use strait_sdk::model::Origin;
use strait_sdk::protocol::Rendering;

use super::{Named, NamedIssue, Resolver};
use crate::Error;
use crate::render::{Shown, ShownRelation};
use crate::store::{Dependency, Place, RelationStore};

impl Resolver<'_> {
    /// The relations `issue` shows, in the order of the line: a target with a copy on the
    /// destination as a native reference, any other in the link form. An item's targets go by
    /// their number, those of the issue's own repository first.
    pub(in crate::replicate) fn relations(
        &mut self,
        issue: &Origin,
    ) -> Result<Vec<ShownRelation>, Error> {
        let relations = self.store.relations_shown(&self.id.sync, issue)?;
        let mut shown: BTreeMap<Shown, Vec<(Place, Origin)>> = BTreeMap::new();
        for relation in &relations {
            let from = relation.from == *issue;
            let target = if from { &relation.to } else { &relation.from };
            // Each read of a relation says where its other end is.
            if let Some(item) = Shown::at(relation.kind, from)
                && let Some(place) = self.store.place(target)?
            {
                shown.entry(item).or_default().push((place, target.clone()));
            }
        }
        self.uses.relations = relations;
        let mut items = Vec::with_capacity(shown.len());
        for (shown, mut targets) in shown {
            targets.sort_by_cached_key(|(place, _)| {
                let path = (place.path.owner.clone(), place.path.name.clone());
                (place.repository != *self.repository, path, place.number)
            });
            let targets = targets
                .into_iter()
                .map(|(place, target)| self.target(place, &target))
                .collect::<Result<_, _>>()?;
            items.push(ShownRelation { shown, targets });
        }
        Ok(items)
    }

    fn target(&mut self, place: Place, issue: &Origin) -> Result<Rendering, Error> {
        let path = place.path.clone();
        let named = Named {
            own: place.repository == *self.repository,
            origin: place.repository,
            path: place.path,
        };
        let named = self.issue_of(named, issue)?;
        if !matches!(named, NamedIssue::Copied { .. }) {
            self.used(Dependency::Place {
                issue: issue.clone(),
            })?;
        }
        self.reference(named, (&path, place.number))
    }
}
