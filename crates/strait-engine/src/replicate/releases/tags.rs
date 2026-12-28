// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The tags of releases on a replica: a release and its assets are written only while the
//! replica holds its tag at the source's value, and no other release's copy is on it (GIT-14).

use std::collections::{BTreeMap, BTreeSet};

use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{Outcome, ReadCopy};

use super::{ReleaseDrain, Run};
use crate::Error;
use crate::replicate::drift::Access;
use crate::store::{Leaving, ObjectStore, Queued, RefStore, Refs, RefusedRef, ReleaseStore};

/// What a full ref name of a tag starts with.
const TAGS: &str = "refs/tags/";

/// A tag's name alone, as a forge's release names it.
pub(in crate::replicate) fn name_of(tag: &str) -> &str {
    tag.strip_prefix(TAGS).unwrap_or(tag)
}

/// The full ref name of the tag `name`.
pub(in crate::replicate) fn full_name(name: &str) -> String {
    format!("{TAGS}{name}")
}

/// Where a release's tag stands on a replica.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tag {
    /// The replica holds it, as the source does.
    Pushed,
    /// It is still to be read or pushed, or waits for its LFS objects.
    Waits,
    /// A hook of the destination refused it, or another release's copy is on it: whatever
    /// waits behind it is no pending work (ADR 0015).
    Blocked,
}

/// A repository's tags on its source and on one replica.
pub(super) struct Tags {
    /// Whether the source's are read as the sweep last saw them move.
    current: bool,
    source: Refs,
    pushed: Refs,
    refused: BTreeMap<String, RefusedRef>,
    /// The release whose copy is on each tag, by its key.
    holders: BTreeMap<String, String>,
}

impl Tags {
    /// Where the tag of the release `release` stands.
    pub(super) fn standing(&self, tag: Option<&str>, release: &str) -> Tag {
        let Some(tag) = tag.filter(|_| self.current) else {
            return Tag::Waits;
        };
        if self.refused.contains_key(tag) || self.holder(tag, release).is_some() {
            return Tag::Blocked;
        }
        match (self.source.get(tag), self.pushed.get(tag)) {
            (Some(source), Some(pushed)) if source == pushed => Tag::Pushed,
            _ => Tag::Waits,
        }
    }

    /// Leaves out the copies that are `leaving`: about to go, they keep none waiting, or two
    /// releases that trade their tags would wait for each other.
    pub(super) fn freed_by(mut self, leaving: &[Leaving]) -> Self {
        let releases = leaving
            .iter()
            .filter(|leaving| leaving.origin.kind == ObjectKind::Release);
        let releases: BTreeSet<&str> = releases
            .map(|leaving| leaving.origin.key.as_str())
            .collect();
        self.holders
            .retain(|_, holder| !releases.contains(holder.as_str()));
        self
    }

    /// The release other than `release` whose copy is on `tag`: a forge takes one a tag.
    fn holder(&self, tag: &str, release: &str) -> Option<&String> {
        self.holders.get(tag).filter(|holder| *holder != release)
    }
}

impl Run<'_> {
    pub(super) fn tags(&self, into: ReleaseDrain<'_>) -> Result<Tags, Error> {
        let (repository, destination) = (into.repository, into.destination);
        let source = self.store.source_refs(repository)?;
        Ok(Tags {
            current: into.refs_current,
            source: source.map(|source| source.refs).unwrap_or_default(),
            pushed: self.store.pushed_refs(repository, &destination.id)?,
            refused: self.store.refused_refs(repository, &destination.id)?,
            holders: self.store.tags_held(repository, &destination.id)?,
        })
    }

    /// Looks whether the copy a release waits for is still on its tag: one made at the source
    /// on the tag of a release deleted there, or moved to it, waits until that one's copy goes,
    /// which the destination may have refused, and a person done since. Whether the replica still
    /// takes what is written to it.
    pub(super) async fn look_for_holders(&mut self, into: ReleaseDrain<'_>) -> Result<bool, Error> {
        let (destination, repository) = (into.destination, into.repository);
        let leaving = self.leaving(into)?;
        let tags = self.tags(into)?.freed_by(&leaving);
        if tags.holders.is_empty() {
            return Ok(true);
        }
        let kind = ObjectKind::Release;
        let queued = self.store.queue(
            repository,
            kind,
            &destination.id,
            crate::render::RENDERING_VERSION,
        )?;
        let holders: BTreeSet<&String> = queued
            .iter()
            .filter_map(|queued| tags.holder(queued.tag.as_deref()?, &queued.origin.key))
            .collect();
        for holder in holders {
            let holder = Origin {
                instance: repository.instance.clone(),
                kind,
                key: holder.clone(),
            };
            let Some(copy) = self.store.copy(&holder, &destination.id)? else {
                continue;
            };
            let connected = &destination.connected;
            let read = connected
                .connector
                .read_copy(ReadCopy {
                    kind,
                    replica: into.replica.key.clone(),
                    copy: Some(copy.key),
                    parent: None,
                })
                .await;
            if self.settle(connected, read)? != Err(Outcome::NotFound) {
                tracing::info!(
                    release = %holder.key,
                    destination = %destination.id.destination,
                    "a release waits for the copy of this one, which is on its tag"
                );
                continue;
            }
            // Gone, or its replica with it: the access check tells which (ENG-32).
            let access = self
                .check_access(destination, repository, into.replica)
                .await?;
            if access != Access::Readable {
                if access == Access::Moved {
                    self.left_behind(destination, repository);
                }
                return Ok(false);
            }
            self.store.forget_copy(&holder, &destination.id)?;
        }
        Ok(true)
    }

    /// Takes out of `releases` those whose tag the replica holds no more, though it was pushed
    /// there: a forge asked for a release on it would make the tag, on a commit of its own
    /// choice. The tag is pushed again next cycle, and the release waits for it. Whether there
    /// was none.
    pub(super) async fn set_lost_tags_apart(
        &mut self,
        into: ReleaseDrain<'_>,
        releases: &mut Vec<Queued>,
    ) -> Result<bool, Error> {
        if releases.is_empty() {
            return Ok(true);
        }
        let (destination, repository) = (into.destination, into.repository);
        let held = self.list_replica(destination, into.replica).await?;
        let mut lost = BTreeSet::new();
        releases.retain(|queued| match &queued.tag {
            Some(tag) if !held.contains_key(tag) => {
                lost.insert(tag.clone());
                false
            }
            _ => true,
        });
        for tag in &lost {
            tracing::warn!(
                repository = %repository.key,
                destination = %destination.id.destination,
                tag,
                "a release's tag is gone from the replica: it is pushed again before the release"
            );
            self.store
                .record_push(repository, &destination.id, tag, None)?;
        }
        Ok(lost.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_waits_for_its_tag_at_the_value_the_source_has() {
        let refs = |refs: &[(&str, &str)]| -> Refs {
            let refs = refs.iter();
            refs.map(|(name, value)| (full_name(name), value.to_string()))
                .collect()
        };
        let refused = RefusedRef {
            source: Some("c".into()),
            config: None,
            first: jiff::Timestamp::UNIX_EPOCH,
            last: jiff::Timestamp::UNIX_EPOCH,
        };
        let mut tags = Tags {
            current: true,
            source: refs(&[("v1", "a"), ("v2", "b"), ("v3", "c"), ("v4", "d")]),
            pushed: refs(&[("v1", "a"), ("v2", "old"), ("v5", "e")]),
            refused: BTreeMap::from([(full_name("v3"), refused)]),
            holders: BTreeMap::from([(full_name("v1"), "51".to_string())]),
        };
        for (tag, expected) in [
            ("v1", Tag::Pushed),
            ("v2", Tag::Waits),
            ("v3", Tag::Blocked),
            ("v4", Tag::Waits),
            // The source has it no more, as far as its refs were read.
            ("v5", Tag::Waits),
        ] {
            let name = full_name(tag);
            assert_eq!(tags.standing(Some(&name), "51"), expected, "{tag}");
        }
        // Another release's copy is on it.
        assert_eq!(tags.standing(Some(&full_name("v1")), "52"), Tag::Blocked);

        // The source's refs moved, and which ones isn't known yet.
        tags.current = false;
        for tag in ["v1", "v3"] {
            let name = full_name(tag);
            assert_eq!(tags.standing(Some(&name), "51"), Tag::Waits, "{tag}");
        }
    }
}
