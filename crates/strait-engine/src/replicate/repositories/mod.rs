// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Repositories and their refs: provisioning a replica, following its source's name and
//! fields, and replicating its branches and tags.

mod chunks;
mod fields;
mod hosting;
pub(crate) mod kept_tips;
mod lfs;
mod orphans;
mod paths;
mod refs;
mod refused;
mod selection;
mod settings;
mod unanswered;
mod visibility;
mod whereabouts;

use std::sync::atomic::Ordering;

use jiff::Timestamp;
use strait_sdk::model::Visibility;
use strait_sdk::protocol::{
    Action, Outcome, ReplicaKey, ReplicaObject, ReplicaRepository, RepositoryPath, Side, Swept,
    WriteItem, Written,
};

use super::capabilities::SETTINGS;
use super::pending::changed_nothing;
use super::rejections::Sorted;
use super::{Connected, Destination, Run, outcome_error, path_of, write_one};
use crate::store::{
    Authority, Creating, NotProvisionedReason, PendingStore, RefStore, Refs, RejectionStore,
    Replica, RepositoryStore,
};
use crate::sync_log::CopyOf;
use crate::{ConnectorOperation, Error};

use settings::settings_of;
use unanswered::{Unanswered, may_be_untold};

pub(crate) use refs::tracked;
pub(crate) use settings::Takes;
pub(crate) use whereabouts::moved;

/// Why a repository isn't provisioned on a full namespace: a person makes room, or has the
/// limit raised, such as by asking Codeberg. A forge that says no more than that it failed on
/// the create leaves it a guess (FJ-42).
const NAMESPACE_FULL: &str = "the destination namespace is probably full: it holds as many \
                              repositories as it may, or its forge fails on this create alone";
pub(crate) use selection::{Selected, Standing};

/// A replica created for a repository.
struct Created {
    key: ReplicaKey,
    /// The source name its path was chosen for.
    named_for: String,
    /// The one it has, which may not be the one asked for.
    visibility: Visibility,
    /// Whether its path was derived from a name the destination refuses.
    derived: bool,
}

/// How far a drain brought a replica's repository.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Drained {
    /// Its source's refs are read, none waits on LFS objects, and its settings and fields are
    /// written. Any other ref it is owed is in `left` alone: a replica falls behind for those.
    pub(super) done: bool,
    /// The refs that haven't landed: everything else goes on, and a provisioning replica stays
    /// so, at its creation visibility (GIT-28, GIT-29).
    pub(super) left: RefsLeft,
}

/// Whether pushing a replica's refs left some for the next cycle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct RefsLeft {
    /// Some wait on LFS objects (GIT-23).
    pub(super) lfs: bool,
    /// Some are owed for another reason: held back for the destination's size limit, refused by
    /// anything but a hook, or moved again by someone while they were restored.
    pub(super) owed: bool,
}

impl RefsLeft {
    pub(super) fn any(self) -> bool {
        self.lfs || self.owed
    }
}

impl Run<'_> {
    /// Records each repository the sweep reported.
    pub(super) fn record_repositories(&mut self, repositories: &[Swept]) -> Result<(), Error> {
        let now = self.clock.now();
        for swept in repositories {
            let repository = &swept.repository;
            let name = format!("{}/{}", repository.owner, repository.name);
            self.store
                .record_repository(&repository.origin, &name, repository.visibility, now)?;
        }
        Ok(())
    }

    /// Lists a repository's source refs, and fetches only when they differ from what the
    /// state holds or the cache is gone (GIT-6). The backlog runs it when the sweep moved
    /// `pushedAt`, when the refs were never read, when the cache is gone, and once a day.
    /// A cache that was lost, refetched, downloads again the LFS objects of the refs it
    /// fetched, for the replicas of `sync` that take them, against the allowance (GIT-5).
    /// Whether a tag was created or deleted since they were last read.
    pub(super) async fn refresh_source(
        &mut self,
        (sync, source): (&str, &Connected),
        swept: &Swept,
        now: Timestamp,
    ) -> Result<bool, Error> {
        let repository = &swept.repository;
        let cache = self.cache(&repository.origin);
        let recorded = self.store.source_refs(&repository.origin)?;
        let cache_exists = cache.join("HEAD").exists();
        let remote = source
            .git_remote(&path_of(repository), Side::Source)
            .await?;
        let listed = self
            .git
            .ls_remote(&remote.url, remote.auth.as_ref())
            .await?;
        drop(remote);
        if cache_exists
            && recorded
                .as_ref()
                .is_some_and(|recorded| recorded.refs == listed)
        {
            self.store.mark_source_checked(&repository.origin, now)?;
            return Ok(false);
        }
        if !cache_exists {
            // A first fetch can take minutes on a large repository; later ones are quiet.
            tracing::info!(
                repository = %repository.origin.key,
                "fetching the source repository into the cache"
            );
            if let Some(parent) = cache.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(Error::io(format!("creating {}", parent.display())))?;
            }
            self.git.init_bare(&cache, repository.object_format).await?;
        }
        let remote = source
            .git_remote(&path_of(repository), Side::Source)
            .await?;
        self.git
            .fetch(&cache, &remote.url, remote.auth.as_ref())
            .await?;
        drop(remote);
        let fetched = self.git.local_refs(&cache).await?;
        self.store
            .set_source_refs(&repository.origin, &fetched, now)?;
        if !cache_exists && recorded.is_some() {
            self.refetch_lfs((sync, source), swept, &fetched).await?;
        }
        Ok(recorded.is_some_and(|recorded| !tags(&recorded.refs).eq(tags(&fetched))))
    }

    /// Brings one repository's replica on one destination up to date: provisions it if it
    /// has none, at the path an override names or its destination derives, never the
    /// name of another repository of `sweep`; follows a source rename (ENG-62,
    /// ENG-66); resumes provisioning (GIT-28 step 1), then pushes the refs that differ,
    /// unless `refs_current` says the sweep saw the source's refs move since they were
    /// read: what the cache holds may then be what the source rewrote or deleted; and
    /// writes its description, topics and default branch, refs pushed or not. Whether the
    /// replica's repository is up to date, and the refs it is still owed.
    /// Provisioning completes once the issues are written too.
    pub(super) async fn drain_repository(
        &mut self,
        source: &Connected,
        destination: &Destination,
        (swept, sweep): (&Swept, &[Swept]),
        refs_current: bool,
    ) -> Result<Drained, Error> {
        let origin = &swept.repository.origin;
        if self.store.source_refs(origin)?.is_none() {
            // Nothing to replicate until the source's refs are read.
            return Ok(Drained::default());
        }
        let replica = match self.store.replica(origin, &destination.id)? {
            Some(replica) => {
                // A stop between creating the replica and forgetting the record left one.
                self.forget_not_provisioned(destination, origin)?;
                replica
            }
            None => match self.create(destination, (swept, sweep)).await? {
                // A replica created looser than asked gets nothing before the next
                // narrowing phase makes it private (ENG-61).
                Some(_) if self.narrowing_waits(destination, swept)? => {
                    return Ok(Drained::default());
                }
                Some(replica) => replica,
                None => return Ok(Drained::default()),
            },
        };
        let replica = self
            .follow_path(destination, (swept, sweep), replica)
            .await?;
        self.report_lfs_pointers(destination, origin, &replica)?;
        let interrupted = self.settle_intents(destination, origin, &replica).await?;
        if replica.authority == Authority::Provisioning {
            self.push_marker(destination, swept, &replica).await?;
        }
        // Signposting names the source's path, which a rename moved.
        let signposted = replica.signposted_for.as_deref() == Some(&swept.repository.name);
        let rejection = self.store.rejection(origin, &destination.id)?;
        let set_aside = match &rejection {
            Some(rejection) => {
                let now = self
                    .own_fingerprint(source, destination, swept, &replica)
                    .await?;
                !self.retried(destination, origin, &replica, rejection, &now)?
            }
            None => false,
        };
        let mut own = if set_aside {
            Err(Sorted::Rejected)
        } else {
            Ok(())
        };
        // Whether the settings it is to have now are those it last took.
        let settings =
            strait_sdk::fingerprint::of(&settings_of(source, destination, swept, &replica).await?);
        let protected = signposted && replica.settings.as_deref() == Some(settings.as_str());
        // A rejection may be theirs: retried, they go again before it is cleared. And they go
        // again when they changed since: a new default branch is protected before it is
        // pushed (GL-15).
        let unsettled = rejection.is_some() && !protected;
        let changed = replica.settings.is_some() && !protected;
        if replica.authority == Authority::Provisioning || !signposted || unsettled || changed {
            if !set_aside {
                own = self
                    .write_settings(source, destination, swept, &replica)
                    .await?;
            }
            match own {
                Ok(()) if !protected => {
                    let name = &swept.repository.name;
                    self.store
                        .set_signposted(origin, &destination.id, name, Some(&settings))?;
                }
                Ok(()) => {}
                Err(Sorted::ReplicaLost) => return Ok(Drained::default()),
                // A replica's protections come before any of its source's content: one still
                // provisioning whose settings didn't land gets nothing more (GIT-28, FJ-15).
                // Its own copy may be set aside for its fields, these settings having landed.
                Err(Sorted::Rejected) if protected => {}
                Err(_) if replica.authority == Authority::Provisioning => {
                    return Ok(Drained::default());
                }
                Err(_) => {}
            }
        }
        let mut left = RefsLeft::default();
        if refs_current {
            left = self
                .push_refs((source, swept), destination, &replica, &interrupted)
                .await?;
            if left.any() {
                self.left_owed();
            }
            self.expire_tips(destination, origin, &replica).await?;
        }
        // Within the cycle whether or not the refs were: a default branch is set only once
        // the replica holds it.
        if own != Err(Sorted::Rejected) {
            let settled = own.is_ok();
            let now = self
                .own_fingerprint(source, destination, swept, &replica)
                .await?;
            own = self
                .write_fields(destination, swept, &replica, &now)
                .await?;
            // A success of both, neither left out for a role the account lacks: only that
            // ends a run of `unavailable`s, whichever of the two they were for.
            if settled
                && own.is_ok()
                && !self.lowered(destination, Some(&replica.key.key), SETTINGS)?
            {
                self.store.forget_unavailable(origin, &destination.id)?;
                let copy = Some(replica.key.key.clone());
                self.clear_rejection(&destination.id, origin, copy)?;
            }
        }
        let own = matches!(own, Ok(()) | Err(Sorted::Rejected));
        Ok(Drained {
            done: refs_current && own && !left.lfs,
            left,
        })
    }

    /// Completes a replica's provisioning once every step did (GIT-28): it is then
    /// `replicating`.
    pub(super) fn provisioned(
        &mut self,
        destination: &Destination,
        swept: &Swept,
    ) -> Result<(), Error> {
        let origin = &swept.repository.origin;
        if let Some(replica) = self.store.replica(origin, &destination.id)?
            && replica.authority == Authority::Provisioning
        {
            self.store.set_authority(
                origin,
                &destination.id,
                Authority::Replicating,
                self.clock.now(),
            )?;
        }
        Ok(())
    }

    /// Creates the replica, empty, in the source's object format (FJ-14): private, to be
    /// widened last (GIT-28), or with `create_private` off, at its final visibility
    /// (GIT-30). A visibility the destination drops is recorded as it kept it, and
    /// downgrades the instance's widening capability (FJ-18). An included fork is created
    /// a plain repository, its `fork_of` degraded (ENG-58). Its path is an override's or a
    /// derived one, degraded; with none, or a path taken, it is not provisioned (ENG-66).
    /// Nor is it when its Git and LFS objects, fetched, are over the destination's
    /// repository limit (GIT-26), or when its refs reach LFS objects that the destination
    /// takes and its instance has no LFS server for (GIT-24). Each reason is recorded with
    /// the time it was first seen, and forgotten once the replica is created (ENG-65). A
    /// replica with `lfs = false` holds its pointers as plain files, a degradation logged
    /// once, as it is created. One an earlier create made, whose answer never came, is
    /// recorded as if it had (ENG-83).
    async fn create(
        &mut self,
        destination: &Destination,
        (swept, sweep): (&Swept, &[Swept]),
    ) -> Result<Option<Replica>, Error> {
        let repository = &swept.repository;
        let origin = &repository.origin;
        let path = match self.choose_path(destination, (swept, sweep)).await? {
            Ok(path) => path,
            Err(outcome) => {
                let why = format!("the destination has no path for it: {outcome}");
                let reason = NotProvisionedReason::PathColliding;
                self.report_not_provisioned(destination, origin, reason, &why)?;
                return Ok(None);
            }
        };
        let colliding = [NotProvisionedReason::PathColliding];
        self.forget_not_provisioned_for(destination, origin, &colliding)?;
        match self
            .unanswered_create(destination, swept, &path.name)
            .await?
        {
            Unanswered::Nothing => {}
            Unanswered::Waits => return Ok(None),
            Unanswered::Created(key, visibility) => {
                // Its source may have been renamed since: it is then to be renamed too.
                let named_for = match key.path.name.eq_ignore_ascii_case(&path.name) {
                    true => repository.name.clone(),
                    false => key.path.name.clone(),
                };
                let created = Created {
                    key,
                    named_for,
                    visibility,
                    derived: path.derived,
                };
                return Ok(Some(self.created(destination, swept, created).await?));
            }
        }
        if let Some(why) = self.too_big(destination, origin).await? {
            self.report_not_provisioned(destination, origin, NotProvisionedReason::Size, &why)?;
            return Ok(None);
        }
        self.forget_not_provisioned_for(destination, origin, &[NotProvisionedReason::Size])?;
        if let Some(why) = self.lacks_lfs_server(destination, origin).await? {
            let reason = NotProvisionedReason::NoLfsServer;
            self.report_not_provisioned(destination, origin, reason, &why)?;
            return Ok(None);
        }
        let no_lfs_server = [NotProvisionedReason::NoLfsServer];
        self.forget_not_provisioned_for(destination, origin, &no_lfs_server)?;
        // A namespace found full this sweep takes no other create before the next one.
        if destination.full.load(Ordering::Relaxed) {
            let reason = NotProvisionedReason::NamespaceFull;
            self.report_not_provisioned(destination, origin, reason, NAMESPACE_FULL)?;
            return Ok(None);
        }
        let visibility = if destination.create_private {
            Visibility::Private
        } else {
            self.visibility_now(destination, repository)?.visibility
        };
        let item = WriteItem {
            action: Action::Create,
            replica: None,
            copy: None,
            parent: None,
            mask: Vec::new(),
            object: ReplicaObject::Repository(ReplicaRepository {
                path: None,
                namespace: Some(destination.namespace.clone()),
                name: path.name.clone(),
                visibility,
                archived: None,
                object_format: Some(repository.object_format),
                default_branch: repository.default_branch.clone(),
                // Where the create takes it, there is no moment a replica has one (GL-14).
                features_off: destination.protections.features_off.then_some(true),
                description: None,
                topics: Vec::new(),
            }),
        };
        let at = RepositoryPath {
            owner: destination.namespace.login.clone(),
            name: path.name.clone(),
        };
        let creating = Creating {
            origin,
            repository: origin,
            holder: None,
            account: destination.account.as_ref(),
            fingerprint: None,
            field_mask: &[],
            rejection_stub: false,
            path: Some(&at),
        };
        let now = self.clock.now();
        let earlier = self.store.pend(&creating, &destination.id, now)?;
        let paced = &destination.connected.paced;
        let failed = paced.failed_writes();
        let written = write_one(&destination.connected, item).await;
        let written = self.settle(&destination.connected, written)?;
        // What an earlier create made may not be told of yet, whatever this one is refused for:
        // it is asked about again next cycle.
        let untold = earlier.filter(|earlier| may_be_untold(earlier.sent, now));
        if written.as_ref().is_err_and(changed_nothing) && paced.failed_writes() == failed {
            match &untold {
                Some(earlier) => self.store.unsend(origin, &destination.id, earlier)?,
                None => self.store.forget_pending(origin, &destination.id)?,
            }
        }
        let written = match written {
            Ok(written) => written,
            Err(Outcome::PathTaken) => {
                let why = match untold.is_some() {
                    true => {
                        "its path is taken on the destination, maybe by an earlier create of the \
                         replica that got no answer: the destination is asked again next cycle"
                    }
                    false => "its path is taken on the destination",
                };
                self.report_not_provisioned(
                    destination,
                    origin,
                    NotProvisionedReason::PathTaken,
                    why,
                )?;
                return Ok(None);
            }
            Err(Outcome::NamespaceFull) => {
                destination.full.store(true, Ordering::Relaxed);
                // The namespace is why, not the instance, however many repositories wait for it.
                paced.excuse_writes_since(failed);
                let reason = NotProvisionedReason::NamespaceFull;
                self.report_not_provisioned(destination, origin, reason, NAMESPACE_FULL)?;
                return Ok(None);
            }
            Err(outcome) => return Err(outcome_error(ConnectorOperation::Write, outcome)),
        };
        // A public create the destination kept private downgrades its widening; a private
        // one it made public is recorded public, which the next narrowing phase narrows or
        // halts on, fail-closed.
        let dropped = visibility_dropped(&written);
        let kept = match (dropped, visibility) {
            (false, visibility) => visibility,
            (true, Visibility::Public) => Visibility::Private,
            (true, _) => Visibility::Public,
        };
        let created = Created {
            key: written.key,
            named_for: repository.name.clone(),
            visibility: kept,
            derived: path.derived,
        };
        let replica = self.created(destination, swept, created).await?;
        if dropped && visibility == Visibility::Public {
            self.downgrade_widening(destination)?;
            self.report.capped += 1;
        }
        Ok(Some(replica))
    }

    /// Records a replica just created, or found created, and what is set as it is.
    async fn created(
        &mut self,
        destination: &Destination,
        swept: &Swept,
        created: Created,
    ) -> Result<Replica, Error> {
        let repository = &swept.repository;
        let origin = &repository.origin;
        let Created {
            key,
            named_for,
            visibility,
            derived,
        } = created;
        self.store.record_replica(
            origin,
            &destination.id,
            &destination.connected.instance,
            &key,
            &named_for,
            visibility,
            destination.lfs,
            self.clock.now(),
        )?;
        self.forget_not_provisioned(destination, origin)?;
        // Its creator holds every role on it: nothing to probe before the next container
        // probes (FJ-6, ENG-36).
        self.created_container(destination, &key)?;
        // Before any text is written: the first replica is where its techniques are probed.
        self.prove(destination).await?;
        let fields = fields::created(repository.default_branch.as_ref());
        self.store
            .set_fields(&repository.origin, &destination.id, &fields)?;
        self.report.provisioned += 1;
        tracing::info!(
            repository = %repository.origin.key,
            replica = %key.key,
            destination = %destination.id.destination,
            "replica created"
        );
        let replica = Replica {
            key,
            authority: Authority::Provisioning,
            visibility,
            widening: None,
            narrowing_refused: false,
            rearchive: false,
            archived: false,
            named_for: Some(named_for),
            signposted_for: None,
            settings: None,
            fields: Some(fields),
            lfs: destination.lfs,
            lfs_unreported: false,
        };
        // Once, as it is created: no forge takes a fork relation through its API, and a
        // derived path is the one it keeps.
        let mut degraded = Vec::new();
        if repository.fork_of.is_some() {
            degraded.push("fork_of".to_string());
        }
        if derived {
            degraded.push("path".to_string());
        }
        if !destination.lfs {
            degraded.push("lfs".to_string());
        }
        let copy = copy_of(destination, &replica);
        self.log_degraded(&repository.origin, destination, copy, &degraded)?;
        Ok(replica)
    }

    /// The source fingerprint of a repository's own copy, which its settings and its fields
    /// make up: they are set aside together, and a change to either retries them (ENG-78).
    async fn own_fingerprint(
        &self,
        source: &Connected,
        destination: &Destination,
        swept: &Swept,
        replica: &Replica,
    ) -> Result<String, Error> {
        let settings = settings_of(source, destination, swept, replica).await?;
        let fields = self.fields_of(destination, swept)?;
        Ok(strait_sdk::fingerprint::of(&(settings, fields)))
    }
}

/// Whether the destination kept a replica at another visibility than the one written.
pub(crate) fn visibility_dropped(written: &Written) -> bool {
    written.dropped.iter().any(|field| field == "visibility")
}

/// A replica, as a sync-log entry names its copy.
pub(crate) fn copy_of(destination: &Destination, replica: &Replica) -> CopyOf {
    destination.copy_of(&replica.key.key)
}

/// The names of the tags among a repository's refs.
fn tags(refs: &Refs) -> impl Iterator<Item = &String> {
    refs.keys().filter(|name| name.starts_with("refs/tags/"))
}
