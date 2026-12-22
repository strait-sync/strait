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
mod visibility;

use std::sync::atomic::Ordering;

use jiff::Timestamp;
use strait_sdk::model::Visibility;
use strait_sdk::protocol::{
    Action, ObjectPath, Outcome, ReplicaObject, ReplicaRepository, ReplicaSettings, Side, Swept,
    WriteItem, Written,
};

use super::capabilities::SETTINGS;
use super::rejections::{Sorted, Subject};
use super::{Connected, Destination, Run, outcome_error, path_of, write_one};
use crate::config::Protections;
use crate::store::{
    Authority, NotProvisionedReason, RefStore, RejectionStore, Replica, RepositoryStore,
};
use crate::sync_log::CopyOf;
use crate::{ConnectorOperation, Error};

pub(crate) use lfs::LfsWait;
pub(crate) use refs::tracked;

/// Why a repository isn't provisioned on a full namespace: a person makes room, or has the
/// limit raised, such as by asking Codeberg (FJ-42).
const NAMESPACE_FULL: &str = "the destination namespace holds as many repositories as it may";
pub(crate) use selection::{Selected, Standing};

/// How far a drain brought a replica's repository.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Drained {
    /// Its refs, settings and fields are all written.
    pub(super) done: bool,
    /// Some of its refs wait on LFS objects: everything else goes on, and a provisioning
    /// replica stays so, at its creation visibility (GIT-29).
    pub(super) lfs: LfsWait,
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
    pub(super) async fn refresh_source(
        &mut self,
        (sync, source): (&str, &Connected),
        swept: &Swept,
        now: Timestamp,
    ) -> Result<(), Error> {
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
            return Ok(());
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
        Ok(())
    }

    /// Brings one repository's replica on one destination up to date: provisions it if it
    /// has none, at the path an override names or its destination derives, never the
    /// name of another repository of `sweep`; follows a source rename (ENG-62,
    /// ENG-66); resumes provisioning (GIT-28 step 1), then pushes the refs that differ,
    /// unless `refs_current` says the sweep saw the source's refs move since they were
    /// read: what the cache holds may then be what the source rewrote or deleted; and
    /// writes its description, topics and default branch, refs pushed or not. Whether the
    /// replica's repository is up to date, and whether refs wait on LFS objects.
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
                let now = self.own_fingerprint(source, destination, swept, &replica)?;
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
            strait_sdk::fingerprint::of(&settings_of(source, destination, swept, &replica)?);
        let protected = signposted && replica.settings.as_deref() == Some(settings.as_str());
        // A rejection may be theirs: retried, they go again before it is cleared.
        let unsettled = rejection.is_some() && !protected;
        if replica.authority == Authority::Provisioning || !signposted || unsettled {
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
        let mut lfs = LfsWait::default();
        if refs_current {
            lfs = self
                .push_refs((source, swept), destination, &replica, &interrupted)
                .await?;
            self.expire_tips(destination, origin, &replica).await?;
        }
        // Within the cycle whether or not the refs were: a default branch is set only once
        // the replica holds it.
        if own != Err(Sorted::Rejected) {
            let settled = own.is_ok();
            let now = self.own_fingerprint(source, destination, swept, &replica)?;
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
            done: refs_current && own && !lfs.any(),
            lfs,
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
    /// once, as it is created.
    async fn create(
        &mut self,
        destination: &Destination,
        (swept, sweep): (&Swept, &[Swept]),
    ) -> Result<Option<Replica>, Error> {
        let repository = &swept.repository;
        let origin = &repository.origin;
        let path = match self.choose_path(destination, (swept, sweep))? {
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
                namespace: Some(destination.namespace.clone()),
                name: path.name.clone(),
                visibility,
                archived: None,
                object_format: Some(repository.object_format),
                default_branch: repository.default_branch.clone(),
                features_off: None,
                description: None,
                topics: Vec::new(),
            }),
        };
        let written = write_one(&destination.connected, item).await;
        let written = match self.settle(&destination.connected, written)? {
            Ok(written) => written,
            Err(Outcome::PathTaken) => {
                let why = "its path is taken on the destination";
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
        let created = match (dropped, visibility) {
            (false, visibility) => visibility,
            (true, Visibility::Public) => Visibility::Private,
            (true, _) => Visibility::Public,
        };
        let dropped = dropped && visibility == Visibility::Public;
        self.store.record_replica(
            &repository.origin,
            &destination.id,
            &destination.connected.instance,
            &written.key,
            &repository.name,
            created,
            destination.lfs,
            self.clock.now(),
        )?;
        self.forget_not_provisioned(destination, origin)?;
        // Its creator holds every role on it: nothing to probe before the next container
        // probes (FJ-6, ENG-36).
        self.created_container(destination, &written.key)?;
        let fields = fields::created(repository.default_branch.as_ref());
        self.store
            .set_fields(&repository.origin, &destination.id, &fields)?;
        if dropped {
            self.downgrade_widening(destination)?;
            self.report.capped += 1;
        }
        self.report.provisioned += 1;
        tracing::info!(
            repository = %repository.origin.key,
            replica = %written.key.key,
            destination = %destination.id.destination,
            "replica created"
        );
        let replica = Replica {
            key: written.key,
            authority: Authority::Provisioning,
            visibility: created,
            widening: None,
            rearchive: false,
            archived: false,
            named_for: Some(repository.name.clone()),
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
        if path.derived {
            degraded.push("path".to_string());
        }
        if !destination.lfs {
            degraded.push("lfs".to_string());
        }
        let copy = copy_of(destination, &replica);
        self.log_degraded(&repository.origin, destination, copy, &degraded)?;
        Ok(Some(replica))
    }

    /// The source fingerprint of a repository's own copy, which its settings and its fields
    /// make up: they are set aside together, and a change to either retries them (ENG-78).
    fn own_fingerprint(
        &self,
        source: &Connected,
        destination: &Destination,
        swept: &Swept,
        replica: &Replica,
    ) -> Result<String, Error> {
        let settings = settings_of(source, destination, swept, replica)?;
        let fields = self.fields_of(destination, swept)?;
        Ok(strait_sdk::fingerprint::of(&(settings, fields)))
    }

    /// Replica settings, computed from policy (ENG-67): every feature off, the source's URL
    /// as signposting, and LFS off on a replica that takes no LFS objects (GIT-24). Written,
    /// or none to write; or what becomes of them, which wait where an archived replica
    /// couldn't be unarchived for them. Settings the destination refuses are rejected as the
    /// repository's own copy, until something changes (ENG-77, ENG-78).
    async fn write_settings(
        &mut self,
        source: &Connected,
        destination: &Destination,
        swept: &Swept,
        replica: &Replica,
    ) -> Result<Result<(), Sorted>, Error> {
        let origin = &swept.repository.origin;
        let Some(settings) = settings_of(source, destination, swept, replica)? else {
            return Ok(Ok(()));
        };
        // Without Admin on the replica, its settings are not held: they are written once a
        // probe or `strait retry` lifts that (FJ-6, ENG-38).
        if self.lowered(destination, Some(&replica.key.key), SETTINGS)? {
            return Ok(Err(Sorted::Waits));
        }
        let fingerprint = self.own_fingerprint(source, destination, swept, replica)?;
        let item = WriteItem {
            action: Action::Update,
            replica: Some(replica.key.clone()),
            copy: None,
            parent: None,
            mask: Vec::new(),
            object: ReplicaObject::ReplicaSettings(settings),
        };
        if !self.ready(destination).await? {
            return Ok(Err(Sorted::Waits));
        }
        let mask = ["features_off", "signpost", "lfs_off"].map(str::to_string);
        let subject = Subject {
            origin,
            repository: origin,
            replica,
            copy: Some(&replica.key.key),
            mask: &mask,
            source_fingerprint: &fingerprint,
            capability: SETTINGS,
            stands_in: false,
        };
        let answered = self.answers(destination);
        let written = write_one(&destination.connected, item).await;
        let written = match self.settle(&destination.connected, written)? {
            Ok(written) => written,
            Err(outcome) => {
                let sorted = self.sort(destination, &subject, &outcome, answered).await?;
                return Ok(Err(sorted));
            }
        };
        let copy = copy_of(destination, replica);
        self.log_degraded(origin, destination, copy, &written.degraded)?;
        Ok(Ok(()))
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

/// The settings a replica of a swept repository takes, signposted to its source's URL.
fn settings_of(
    source: &Connected,
    destination: &Destination,
    swept: &Swept,
    replica: &Replica,
) -> Result<Option<ReplicaSettings>, Error> {
    replica_settings(&destination.protections, replica.lfs, || {
        source
            .connector
            .url_of(&repository_path(&swept.repository))
            .map_err(|outcome| outcome_error(ConnectorOperation::UrlOf, outcome))
    })
}

/// The replica settings a destination's protections call for, with LFS off on a replica
/// that takes no LFS objects, or none when there is nothing to set (ENG-67, GIT-24).
fn replica_settings(
    protections: &Protections,
    lfs: bool,
    signpost: impl FnOnce() -> Result<url::Url, Error>,
) -> Result<Option<ReplicaSettings>, Error> {
    if !protections.features_off && !protections.signposting && lfs {
        return Ok(None);
    }
    Ok(Some(ReplicaSettings {
        features_off: protections.features_off,
        signpost: if protections.signposting {
            Some(signpost()?.to_string())
        } else {
            None
        },
        forking_off: None,
        protected_branch: None,
        issue_tracker: None,
        lfs_off: (!lfs).then_some(true),
    }))
}

/// A repository's path as `url_of` takes it.
fn repository_path(repository: &strait_sdk::model::Repository) -> ObjectPath {
    ObjectPath::Repository {
        owner: repository.owner.clone(),
        name: repository.name.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replica_settings_follow_the_destinations_protections() {
        let source = || Ok(url::Url::parse("https://github.com/acme/widgets").unwrap());
        let on = Protections::default();
        assert_eq!(
            replica_settings(&on, true, source).unwrap(),
            Some(ReplicaSettings {
                features_off: true,
                signpost: Some(source().unwrap().to_string()),
                forking_off: None,
                protected_branch: None,
                issue_tracker: None,
                lfs_off: None,
            })
        );
        let no_signpost = Protections {
            signposting: false,
            ..Protections::default()
        };
        assert_eq!(
            replica_settings(&no_signpost, true, || panic!("no signpost asked for")).unwrap(),
            Some(ReplicaSettings {
                features_off: true,
                signpost: None,
                forking_off: None,
                protected_branch: None,
                issue_tracker: None,
                lfs_off: None,
            })
        );
        let off = Protections {
            signposting: false,
            features_off: false,
            ..Protections::default()
        };
        assert_eq!(replica_settings(&off, true, source).unwrap(), None);
        assert_eq!(
            replica_settings(&off, false, source).unwrap(),
            Some(ReplicaSettings {
                features_off: false,
                signpost: None,
                forking_off: None,
                protected_branch: None,
                issue_tracker: None,
                lfs_off: Some(true),
            }),
            "LFS off is written with every protection off"
        );
        assert_eq!(
            replica_settings(&on, false, source)
                .unwrap()
                .unwrap()
                .lfs_off,
            Some(true)
        );
    }
}
