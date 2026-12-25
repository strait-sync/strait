// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Releases: listed whole with their assets when detection flags them, or a tag of their
//! repository comes or goes (GH-15, GH-21), recorded by their source fingerprint, and written
//! to each replica once it holds their tag (SCOPE-18, GIT-14, ENG-41). Their assets are
//! copies of their own, in `assets`.
//!
//! No draft reaches a replica (ADR 0004): one never published is no object of the state, and
//! one turned back into a draft has its copies removed, then written anew under the same
//! origin once it is published again (ENG-76). A release whose tag a destination refused, or
//! that waits for its LFS objects, waits with it. Deletions are #39's: a release the source no
//! longer lists leaves the queue and keeps its copy.

use std::collections::{BTreeMap, BTreeSet};

use strait_sdk::fingerprint;
use strait_sdk::model::{ObjectKind, Origin, Release, Snapshot};
use strait_sdk::protocol::{
    Compose, List, ObjectPath, Outcome, ReadCopy, ReplicaObject, ReplicaRelease, RepositoryPath,
    Swept,
};

use super::copies::{CopyWrite, Fetched, Rendered, Wrote};
use super::drain::Work;
use super::removals::{Removal, Removed};
use super::rereads::Listings;
use super::{Connected, Destination, Run, mask, outcome_error, path_of, second};
use crate::render::{self, ReleaseFields, Resolved};
use crate::store::{
    DestinationId, ObjectRecord, ObjectStore, Queued, RefStore, Refs, RefusedRef, ReleaseStore,
    Replica, RepositoryStore,
};
use crate::{ConnectorOperation, Error};

/// The fields of a replica release, each with the source field it is written from. Its tag is
/// set at its create, and no write changes it.
const RELEASE_FIELDS: [(&str, &str); 4] = [
    ("name", "name"),
    ("body", "body"),
    ("prerelease", "prerelease"),
    ("published_at", "published_at"),
];

/// What a full ref name of a tag starts with.
const TAGS: &str = "refs/tags/";

/// The releases a pass read from its source, by key, and the repositories whose releases it
/// listed; with the release and the asset fields the source's probe declared readable.
pub(super) struct ReleasesRead {
    pub(super) releases: Listings<Release>,
    readable: BTreeSet<String>,
    pub(super) asset_readable: BTreeSet<String>,
}

impl ReleasesRead {
    pub(super) fn new(readable: BTreeSet<String>, asset_readable: BTreeSet<String>) -> Self {
        ReleasesRead {
            releases: Listings::new(),
            readable,
            asset_readable,
        }
    }
}

/// Where a release's tag is on a replica (GIT-14).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tag {
    /// The replica holds it, as the source does.
    Pushed,
    /// It is still to be read or pushed, or waits for its LFS objects.
    Waits,
    /// A hook of the destination refused it: whatever waits behind it is no pending work
    /// (ADR 0015).
    Refused,
}

/// A repository's tags on its source and on one replica.
struct Tags {
    source: Refs,
    pushed: Refs,
    refused: BTreeMap<String, RefusedRef>,
}

impl Tags {
    fn standing(&self, tag: Option<&str>) -> Tag {
        let Some(tag) = tag else { return Tag::Waits };
        if self.refused.contains_key(tag) {
            return Tag::Refused;
        }
        match (self.source.get(tag), self.pushed.get(tag)) {
            (Some(source), Some(pushed)) if source == pushed => Tag::Pushed,
            _ => Tag::Waits,
        }
    }
}

/// The replica a drain of releases writes to, with where its repository is on the source.
#[derive(Clone, Copy)]
pub(super) struct Into<'a> {
    pub(super) source: &'a Connected,
    pub(super) destination: &'a Destination,
    pub(super) repository: &'a Origin,
    pub(super) path: &'a RepositoryPath,
    pub(super) replica: &'a Replica,
    pub(super) read: &'a ReleasesRead,
}

impl Run<'_> {
    /// Lists one repository's releases into `read`, with their assets, recording each whose
    /// source fingerprint changed. Returns whether every one was recorded: the detection
    /// cursor advances only then (ENG-19).
    pub(super) async fn read_releases(
        &mut self,
        source: &Connected,
        swept: &Swept,
        read: &ReleasesRead,
    ) -> bool {
        match self.list_releases(source, swept, read).await {
            Ok(complete) => complete,
            Err(error) => {
                tracing::warn!(
                    repository = %swept.repository.origin.key,
                    "the repository's releases weren't read: {error}"
                );
                self.failure();
                false
            }
        }
    }

    async fn list_releases(
        &mut self,
        source: &Connected,
        swept: &Swept,
        read: &ReleasesRead,
    ) -> Result<bool, Error> {
        let repository = &swept.repository.origin;
        let listed = source
            .connector
            .list(List {
                kind: ObjectKind::Release,
                repository: repository.clone(),
                path: path_of(&swept.repository),
                cursor: None,
                issues: Vec::new(),
            })
            .await;
        let listed = self
            .settle(source, listed)?
            .map_err(|outcome| outcome_error(ConnectorOperation::List, outcome))?;
        read.releases.set_listed(&repository.key);
        for snapshot in listed.snapshots {
            match snapshot {
                Snapshot::Release(release) if release.repository == *repository => {
                    self.record_release(&release, read)?;
                    read.releases.insert(release.origin.key.clone(), release);
                }
                _ => {
                    return Err(outcome_error(
                        ConnectorOperation::List,
                        Outcome::ProtocolError {
                            detail: "a release listing answered another object".into(),
                        },
                    ));
                }
            }
        }
        for incomplete in &listed.incomplete {
            tracing::warn!(
                release = %incomplete.origin.key,
                fields = %incomplete.fields.join(", "),
                "a release the source couldn't read whole isn't synced: {}",
                incomplete.reason
            );
        }
        Ok(listed.incomplete.is_empty())
    }

    /// Records a release as read with its assets, if its source fingerprint changed (ENG-17,
    /// ST-6). A draft is recorded only as withdrawn, where it had been published (ENG-76).
    fn record_release(&mut self, release: &Release, read: &ReleasesRead) -> Result<String, Error> {
        let fingerprint = source_fingerprint(release);
        if release.draft {
            if self.store.withdraw_release(&release.origin)? {
                self.report.releases_read += 1;
                tracing::info!(
                    release = %release.origin.key,
                    "a release was turned back into a draft: its copies are removed"
                );
            }
            return Ok(fingerprint);
        }
        if self.store.fingerprint(&release.origin)?.as_deref() == Some(fingerprint.as_str()) {
            return Ok(fingerprint);
        }
        // Its assets first: they are part of its fingerprint, and a run cut short in between
        // reads them again.
        if !read.asset_readable.is_empty() {
            self.record_assets(release)?;
        }
        let record = ObjectRecord {
            origin: &release.origin,
            repository: &release.repository,
            number: None,
            parent: None,
            tag: Some(&release.tag),
            created_at: release.published_at,
            fingerprint: &fingerprint,
            actors: vec![(&release.author, "author")],
        };
        self.store.record_object(&record, self.clock.now())?;
        self.report.releases_read += 1;
        Ok(fingerprint)
    }

    /// Brings a replica's releases on one destination up to date: removes the copies that go
    /// (ENG-76), then writes each release whose copy is missing or behind, in the order they
    /// were published, once the replica holds its tag (GIT-14), created published (FJ-26),
    /// then each asset in its release's copy (FJ-29, GL-30). Only once the replica exists.
    ///
    /// Returns whether every release's copy and every asset's is up to date, or set aside,
    /// itself or its tag: provisioning completes only then (GIT-28).
    pub(super) async fn drain_releases(
        &mut self,
        source: &Connected,
        destination: &Destination,
        swept: &Swept,
        read: &ReleasesRead,
        work: Work,
    ) -> Result<bool, Error> {
        let repository = &swept.repository.origin;
        let Some(replica) = self
            .store
            .replica(repository, &destination.id)?
            .filter(|replica| replica.authority.writes())
        else {
            return Ok(false);
        };
        let path = path_of(&swept.repository);
        let into = Into {
            source,
            destination,
            repository,
            path: &path,
            replica: &replica,
            read,
        };
        let mut listed = true;
        if !read.releases.listed(&repository.key) {
            let none = BTreeSet::new();
            let due = !self.releases_due(into, &none, work)?.0.is_empty()
                || !self.assets_due(into, &none, work)?.is_empty();
            if due {
                // Not read this pass: its repository's releases are listed, once for every
                // destination (ENG-24), and what they hold now says what goes.
                let turn = read.releases.turn(&repository.key);
                let _turn = turn.lock().await;
                if !read.releases.listed(&repository.key) {
                    listed = self.read_releases(source, swept, read).await;
                }
            }
        }
        let staying = match work {
            Work::Changes => match self.remove_leaving(into).await? {
                Some(staying) => staying,
                None => return Ok(false),
            },
            Work::Gradual => BTreeSet::new(),
        };
        let (releases, tagged) = self.releases_due(into, &staying, work)?;
        let mut complete = listed && tagged && staying.is_empty();
        let wrote = !releases.is_empty();
        for queued in releases {
            // Stopping: what is left stays queued in the state.
            if self.stopping() {
                return Ok(false);
            }
            match self.write_release(into, &queued).await? {
                Some(up_to_date) => complete &= up_to_date,
                None => return Ok(false),
            }
        }
        // Once the releases are written: one created again has all its assets due.
        for queued in self.assets_due(into, &staying, work)? {
            if self.stopping() {
                return Ok(false);
            }
            match self.write_asset(into, &queued).await? {
                Some(up_to_date) => complete &= up_to_date,
                None => return Ok(false),
            }
        }
        if wrote && work == Work::Changes {
            self.compare_latest(into).await?;
        }
        Ok(complete)
    }

    /// The releases whose copies are to be written now, their tags on the replica, and whether
    /// none waits for its tag. None in `staying`, those a copy of which is still to be removed.
    fn releases_due(
        &mut self,
        into: Into<'_>,
        staying: &BTreeSet<String>,
        work: Work,
    ) -> Result<(Vec<Queued>, bool), Error> {
        let (destination, repository) = (into.destination, into.repository);
        let of = (ObjectKind::Release, work);
        let queued = self.due(destination, repository, into.replica, of)?.queued;
        let mut complete = true;
        if queued.is_empty() {
            return Ok((queued, complete));
        }
        let tags = self.tags(repository, &destination.id)?;
        let due = queued
            .into_iter()
            .filter(|queued| !staying.contains(&queued.origin.key))
            .filter(|queued| match tags.standing(queued.tag.as_deref()) {
                Tag::Pushed => true,
                Tag::Waits => {
                    complete = false;
                    false
                }
                Tag::Refused => false,
            })
            .collect();
        Ok((due, complete))
    }

    /// The assets whose copies are to be written now, in the copies of their releases. One
    /// whose release has none waits behind it, and is no pending work of its own.
    fn assets_due(
        &mut self,
        into: Into<'_>,
        staying: &BTreeSet<String>,
        work: Work,
    ) -> Result<Vec<Queued>, Error> {
        let destination = into.destination;
        let of = (ObjectKind::Asset, work);
        let queued = self
            .due(destination, into.repository, into.replica, of)?
            .queued;
        // Whether each release has a copy, looked up once.
        let mut copied: BTreeMap<String, bool> = BTreeMap::new();
        let mut due = Vec::new();
        for queued in queued {
            let Some(release) = &queued.parent else {
                continue;
            };
            if staying.contains(release) {
                continue;
            }
            if !copied.contains_key(release) {
                let origin = release_origin(&queued.origin, release);
                let copy = self.store.copy(&origin, &destination.id)?;
                copied.insert(release.clone(), copy.is_some());
            }
            if copied[release] {
                due.push(queued);
            }
        }
        Ok(due)
    }

    fn tags(&self, repository: &Origin, destination: &DestinationId) -> Result<Tags, Error> {
        let source = self.store.source_refs(repository)?;
        Ok(Tags {
            source: source.map(|source| source.refs).unwrap_or_default(),
            pushed: self.store.pushed_refs(repository, destination)?,
            refused: self.store.refused_refs(repository, destination)?,
        })
    }

    /// Removes the copies that go from a replica: a release's, then those of its assets, with
    /// whatever of them the forge keeps apart (ADR 0013). Its tag stays. A removal waits for
    /// no tag. Returns the releases any of whose copies couldn't be removed yet, or none once
    /// nothing more is written to the replica: one that would leave a draft to be seen halts
    /// its repository (ENG-82).
    async fn remove_leaving(&mut self, into: Into<'_>) -> Result<Option<BTreeSet<String>>, Error> {
        let destination = into.destination;
        let (mut gone, mut staying) = (BTreeSet::new(), BTreeSet::new());
        for leaving in self.store.leaving(into.repository, &destination.id)? {
            let origin = &leaving.origin;
            let (release, parent) = match &leaving.release {
                Some((release, copy)) => (release, copy.as_ref()),
                None => (&origin.key, None),
            };
            // Its assets stay as long as its own copy does.
            if staying.contains(release) {
                continue;
            }
            if self.stopping() {
                staying.insert(release.clone());
                continue;
            }
            let removal = Removal {
                origin,
                repository: into.repository,
                replica: into.replica,
                copy: &leaving.copy,
                parent: parent.filter(|_| !gone.contains(release)),
            };
            match self.remove(destination, removal).await? {
                Removed::Gone => {
                    self.report.count_removed(origin.kind);
                    if origin.kind == ObjectKind::Release {
                        gone.insert(release.clone());
                    }
                }
                Removed::Waits => {
                    staying.insert(release.clone());
                }
                Removed::ReplicaLost => return Ok(None),
                Removed::Refused(outcome) if leaving.hidden => {
                    let field = Some("release.draft");
                    let logged = self.halt(destination, into.repository, into.replica, field)?;
                    tracing::error!(
                        object = %origin.key,
                        kind = %origin.kind,
                        repository = %into.repository.key,
                        destination = %destination.id.destination,
                        "halted: a release turned back into a draft couldn't be removed, and a \
                         person resolves it: {outcome}"
                    );
                    self.failure();
                    logged?;
                    return Ok(None);
                }
                Removed::Refused(outcome) => {
                    tracing::warn!(
                        object = %origin.key,
                        kind = %origin.kind,
                        destination = %destination.id.destination,
                        "the destination refused to remove the copy, which is tried again next \
                         cycle: {outcome}"
                    );
                    self.failure();
                    staying.insert(release.clone());
                }
            }
        }
        Ok(Some(staying))
    }

    /// Writes one release's copy, rendered for the destination. Whether it is up to date, or
    /// set aside; none once nothing more is written to the replica.
    async fn write_release(
        &mut self,
        into: Into<'_>,
        queued: &Queued,
    ) -> Result<Option<bool>, Error> {
        let Into {
            source,
            destination,
            repository,
            path,
            replica,
            read,
        } = into;
        let release = match read.releases.find(&repository.key, &queued.origin.key) {
            // Another queue's listing found it changed since this one looked: next cycle.
            Fetched::Found(release)
                if release.draft || queued.tag.as_ref() != Some(&release.tag) =>
            {
                return Ok(Some(false));
            }
            Fetched::Found(release) => release,
            Fetched::Gone => {
                // Off the queue; a copy stays until deletions are confirmed (#39).
                self.store.forget(&queued.origin)?;
                return Ok(Some(true));
            }
            Fetched::Unread => return Ok(Some(false)),
        };
        let source_fingerprint = self.record_release(&release, read)?;
        let mut resolver = self.resolver(source, destination, (repository, path));
        let resolved = resolver
            .texts(render::release_parse_texts(&release))
            .await?;
        let uses = resolver.uses;
        let render =
            |run: &Run<'_>, command_ran| run.render_release(into, &release, &resolved, command_ran);
        let rendered = render(self, false)?;
        let mut mask = mask(&RELEASE_FIELDS, &read.readable);
        mask.retain(|field| destination.holds(ObjectKind::Release, field));
        let wrote = self
            .write_copy(
                destination,
                CopyWrite {
                    origin: &release.origin,
                    repository,
                    replica,
                    number: None,
                    copy: queued.copy.as_ref(),
                    parent: None,
                    rendered: &rendered.object,
                    object: ReplicaObject::Release,
                    mask: &mask,
                    source_fingerprint: &source_fingerprint,
                    degraded: rendered.degraded,
                    render_restore: Some(&|run| render(run, true)),
                    uses,
                    stands_in: false,
                    bytes: None,
                },
            )
            .await?;
        if wrote.landed() {
            // Once for the scope, and never per release (FJ-28).
            let kind = ObjectKind::Release;
            self.degraded_in_scope(destination, kind, &read.readable, ["published_at"])?;
        }
        Ok(self.count_copy(ObjectKind::Release, wrote))
    }

    /// Counts what a release's or an asset's write came to: whether its copy is up to date, or
    /// set aside; none once nothing more is written to the replica.
    pub(super) fn count_copy(&mut self, kind: ObjectKind, wrote: Wrote) -> Option<bool> {
        match wrote {
            Wrote::Unchanged | Wrote::Rejected { .. } => Some(true),
            Wrote::Written { created } => {
                self.report.count_written(kind, created);
                Some(true)
            }
            Wrote::Unfinished { created, rejected } => {
                self.report.count_written(kind, created);
                Some(rejected)
            }
            Wrote::Failed => Some(false),
            Wrote::Halted { created } => {
                self.report.count_written(kind, created);
                None
            }
            Wrote::ReplicaLost => None,
        }
    }

    /// A release's copy as the destination gets it: published, named after its tag where the
    /// source gives it no name, with its body behind the header block (ENG-45). What the
    /// destination has no field for goes on the fields line (ENG-48).
    fn render_release(
        &self,
        into: Into<'_>,
        release: &Release,
        resolved: &[Resolved],
        command_ran: bool,
    ) -> Result<Rendered<ReplicaRelease>, Error> {
        let (source, destination) = (into.source, into.destination);
        let tag = release.tag.strip_prefix(TAGS).unwrap_or(&release.tag);
        let url = source
            .connector
            .url_of(&ObjectPath::Release {
                repository: into.path.clone(),
                tag: tag.to_string(),
            })
            .map_err(|outcome| outcome_error(ConnectorOperation::UrlOf, outcome))?;
        let manifest = source.connector.manifest();
        let forge = manifest.name.as_deref().unwrap_or(&manifest.id);
        let shown = ReleaseFields {
            prerelease: destination.renders(ObjectKind::Release, "prerelease"),
            labels: destination.renders(ObjectKind::Asset, "label"),
        };
        let body = render::release(
            release,
            &render::Source { forge, url: &url },
            resolved,
            shown,
        );
        let composed = destination
            .connected
            .connector
            .compose(Compose {
                texts: vec![body],
                external_tracker: destination.tracks_issues().then_some(true),
                command_ran: command_ran.then_some(true),
            })
            .map_err(|outcome| outcome_error(ConnectorOperation::Compose, outcome))?;
        let Ok([body]) = <[_; 1]>::try_from(composed) else {
            return Err(outcome_error(
                ConnectorOperation::Compose,
                Outcome::ProtocolError {
                    detail: "compose answered another number of texts".into(),
                },
            ));
        };
        let name = release.name.as_deref().filter(|name| !name.is_empty());
        let mut degraded = Vec::new();
        if !body.degraded.is_empty() {
            degraded.push("body".to_string());
        }
        Ok(Rendered {
            object: ReplicaRelease {
                tag: tag.to_string(),
                name: name.unwrap_or(tag).to_string(),
                body: body.text,
                prerelease: release.prerelease,
                published_at: release.published_at.map(second),
                latest: None,
            },
            degraded,
        })
    }

    /// Compares the release a destination shows as the latest with the source's, which no
    /// write sets there: one read, of the copy of the release the source shows as such, or
    /// else of the newest one. A difference is a loss of that release's, logged once for its
    /// copy (FJ-27, ADR 0014).
    async fn compare_latest(&mut self, into: Into<'_>) -> Result<(), Error> {
        let destination = into.destination;
        if !into.read.readable.contains("latest") {
            return Ok(());
        }
        let published = into
            .read
            .releases
            .all(|release| release.repository == *into.repository && !release.draft);
        let newest = || published.iter().max_by_key(|release| release.published_at);
        let latest = published.iter().find(|release| release.latest);
        let Some(release) = latest.or_else(newest) else {
            return Ok(());
        };
        let Some(copy) = self.store.copy(&release.origin, &destination.id)? else {
            return Ok(());
        };
        let named = destination.copy_of(&copy.key.key);
        let field = "latest";
        if self
            .log
            .has_degraded(ObjectKind::Release, &named, field)
            .map_err(Error::Log)?
        {
            return Ok(());
        }
        let stored = destination
            .connected
            .connector
            .read_copy(ReadCopy {
                kind: ObjectKind::Release,
                replica: into.replica.key.clone(),
                copy: Some(copy.key),
                parent: None,
            })
            .await;
        match self.settle(&destination.connected, stored)? {
            Ok(ReplicaObject::Release(stored)) => {
                if stored.latest.is_some_and(|shown| shown != release.latest) {
                    self.log_degraded(&release.origin, destination, named, &[field.into()])?;
                }
            }
            // Compared again with the next change of a release.
            answered => tracing::debug!(
                release = %release.origin.key,
                destination = %destination.id.destination,
                failed = answered.is_err(),
                "the destination's latest release wasn't read"
            ),
        }
        Ok(())
    }
}

/// The origin of the release `key`, on the instance of its asset.
pub(super) fn release_origin(asset: &Origin, key: &str) -> Origin {
    Origin {
        instance: asset.instance.clone(),
        kind: ObjectKind::Release,
        key: key.to_string(),
    }
}

/// A release's source fingerprint: its canonical snapshot with its assets, times truncated to
/// seconds (ENG-17, ST-6).
fn source_fingerprint(release: &Release) -> String {
    let mut release = release.clone();
    release.published_at = release.published_at.map(second);
    for asset in &mut release.assets {
        asset.created_at = second(asset.created_at);
    }
    fingerprint::of(&Snapshot::Release(release))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_waits_for_its_tag_at_the_value_the_source_has() {
        let refs = |refs: &[(&str, &str)]| -> Refs {
            let refs = refs.iter();
            refs.map(|(name, value)| (format!("{TAGS}{name}"), value.to_string()))
                .collect()
        };
        let refused = RefusedRef {
            source: Some("c".into()),
            config: None,
            first: jiff::Timestamp::UNIX_EPOCH,
            last: jiff::Timestamp::UNIX_EPOCH,
        };
        let tags = Tags {
            source: refs(&[("v1", "a"), ("v2", "b"), ("v3", "c"), ("v4", "d")]),
            pushed: refs(&[("v1", "a"), ("v2", "old"), ("v5", "e")]),
            refused: BTreeMap::from([(format!("{TAGS}v3"), refused)]),
        };
        for (tag, expected) in [
            ("v1", Tag::Pushed),
            ("v2", Tag::Waits),
            ("v3", Tag::Refused),
            ("v4", Tag::Waits),
            // The source has it no more, as far as its refs were read.
            ("v5", Tag::Waits),
        ] {
            let name = format!("{TAGS}{tag}");
            assert_eq!(tags.standing(Some(&name)), expected, "{tag}");
        }
    }
}
