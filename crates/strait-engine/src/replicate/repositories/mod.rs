// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Repositories and their refs: provisioning a replica, and replicating its branches and
//! tags.

pub(crate) mod kept_tips;
mod refs;

use jiff::{SignedDuration, Timestamp};
use strait_sdk::protocol::{
    Action, ObjectPath, Outcome, ReplicaObject, ReplicaRepository, ReplicaSettings, Side, Swept,
    WriteItem,
};

use super::{Connected, Destination, Run, outcome_error, path_of, write_one};
use crate::config::Protections;
use crate::store::{Authority, Replica, RepositoryStore};
use crate::sync_log::CopyOf;
use crate::{ConnectorOperation, Error};

pub(crate) use refs::tracked;

/// Every repository's refs are listed at least this often, as a safety net for a ref change
/// the `pushedAt` trigger misses (GIT-6).
pub(crate) const LS_REMOTE_INTERVAL: SignedDuration = SignedDuration::from_hours(24);

impl Run<'_> {
    /// Records each repository the sweep reported, and reads its source's refs. Returns
    /// whether every one's refs were recorded (ENG-19).
    pub(super) async fn read_repositories(
        &mut self,
        source: &Connected,
        repositories: &[Swept],
    ) -> Result<bool, Error> {
        let now = self.clock.now();
        let mut all_recorded = true;
        for swept in repositories {
            let repository = &swept.repository;
            let name = format!("{}/{}", repository.owner, repository.name);
            self.store
                .record_repository(&repository.origin, &name, now)?;
            if let Err(error) = self.refresh_source(source, swept, now).await {
                tracing::warn!(
                    repository = %swept.repository.origin.key,
                    "the source's refs weren't read: {error}"
                );
                self.report.failures += 1;
                all_recorded = false;
            }
        }
        Ok(all_recorded)
    }

    /// Lists a repository's source refs when its `pushedAt` moved, when they were never
    /// read, when the cache is gone, or once a day, and fetches only when they differ from
    /// what the state holds (GIT-6).
    async fn refresh_source(
        &mut self,
        source: &Connected,
        swept: &Swept,
        now: Timestamp,
    ) -> Result<(), Error> {
        let repository = &swept.repository;
        let cache = self.cache(&repository.origin);
        let recorded = self.store.source_refs(&repository.origin)?;
        let cache_exists = cache.join("HEAD").exists();
        let due = match &recorded {
            None => true,
            Some(recorded) => {
                swept.refs_moved
                    || !cache_exists
                    || now.duration_since(recorded.checked_at) >= LS_REMOTE_INTERVAL
            }
        };
        if !due {
            return Ok(());
        }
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
        Ok(())
    }

    /// Brings one repository's replica on one destination up to date: provisions it if it
    /// has none, resumes provisioning (GIT-28 step 1), then pushes the refs that differ.
    /// Provisioning completes once the issues are written too.
    pub(super) async fn drain_repository(
        &mut self,
        source: &Connected,
        destination: &Destination,
        swept: &Swept,
    ) -> Result<(), Error> {
        let origin = &swept.repository.origin;
        if self.store.source_refs(origin)?.is_none() {
            // Nothing to replicate until the source's refs are read.
            return Ok(());
        }
        let replica = match self.store.replica(origin, &destination.id)? {
            Some(replica) => replica,
            None => match self.create(destination, swept).await? {
                Some(replica) => replica,
                None => return Ok(()),
            },
        };
        let interrupted = self.settle_intents(destination, origin, &replica).await?;
        if replica.authority == Authority::Provisioning {
            self.push_marker(destination, swept, &replica).await?;
            self.write_settings(source, destination, swept, &replica)
                .await?;
        }
        self.push_refs(destination, origin, &replica, &interrupted)
            .await?;
        self.expire_tips(destination, origin, &replica).await?;
        Ok(())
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

    /// Creates the replica, private and empty, in the source's object format (FJ-14). With
    /// the default `private` ceiling, private is also its final visibility (ENG-60).
    async fn create(
        &mut self,
        destination: &Destination,
        swept: &Swept,
    ) -> Result<Option<Replica>, Error> {
        let repository = &swept.repository;
        let item = WriteItem {
            action: Action::Create,
            replica: None,
            copy: None,
            parent: None,
            mask: Vec::new(),
            object: ReplicaObject::Repository(ReplicaRepository {
                namespace: destination.namespace.clone(),
                name: repository.name.clone(),
                private: true,
                object_format: repository.object_format,
                default_branch: repository.default_branch.clone(),
            }),
        };
        let written = write_one(&destination.connected, item).await;
        let written = match self.settle(&destination.connected, written)? {
            Ok(written) => written,
            Err(Outcome::PathTaken) => {
                tracing::warn!(
                    repository = %repository.origin.key,
                    destination = %destination.id.destination,
                    "not provisioned: its path is taken on the destination"
                );
                self.report.not_provisioned += 1;
                return Ok(None);
            }
            Err(outcome) => return Err(outcome_error(ConnectorOperation::Write, outcome)),
        };
        self.store.record_replica(
            &repository.origin,
            &destination.id,
            &destination.connected.instance,
            &written.key,
            self.clock.now(),
        )?;
        self.report.provisioned += 1;
        tracing::info!(
            repository = %repository.origin.key,
            replica = %written.key.key,
            destination = %destination.id.destination,
            "replica created"
        );
        Ok(Some(Replica {
            key: written.key,
            authority: Authority::Provisioning,
        }))
    }

    /// Replica settings, computed from policy (ENG-67): every feature off, and the source's
    /// URL as signposting.
    async fn write_settings(
        &mut self,
        source: &Connected,
        destination: &Destination,
        swept: &Swept,
        replica: &Replica,
    ) -> Result<(), Error> {
        let Some(settings) = replica_settings(&destination.protections, || {
            source
                .connector
                .url_of(&repository_path(&swept.repository))
                .map_err(|outcome| outcome_error(ConnectorOperation::UrlOf, outcome))
        })?
        else {
            return Ok(());
        };
        let item = WriteItem {
            action: Action::Update,
            replica: Some(replica.key.clone()),
            copy: None,
            parent: None,
            mask: Vec::new(),
            object: ReplicaObject::ReplicaSettings(settings),
        };
        let written = write_one(&destination.connected, item).await;
        let written = self
            .settle(&destination.connected, written)?
            .map_err(|outcome| outcome_error(ConnectorOperation::Write, outcome))?;
        let copy = copy_of(destination, replica);
        self.log_degraded(
            &swept.repository.origin,
            destination,
            copy,
            &written.degraded,
        )
    }
}

/// A replica, as a sync-log entry names its copy.
pub(crate) fn copy_of(destination: &Destination, replica: &Replica) -> CopyOf {
    destination.copy_of(&replica.key.key)
}

/// The replica settings a destination's protections call for, or none when every one is
/// switched off (ENG-67).
fn replica_settings(
    protections: &Protections,
    signpost: impl FnOnce() -> Result<url::Url, Error>,
) -> Result<Option<ReplicaSettings>, Error> {
    if !protections.features_off && !protections.signposting {
        return Ok(None);
    }
    Ok(Some(ReplicaSettings {
        features_off: protections.features_off,
        signpost: if protections.signposting {
            Some(signpost()?.to_string())
        } else {
            None
        },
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
            replica_settings(&on, source).unwrap(),
            Some(ReplicaSettings {
                features_off: true,
                signpost: Some(source().unwrap().to_string()),
            })
        );
        let no_signpost = Protections {
            signposting: false,
            ..Protections::default()
        };
        assert_eq!(
            replica_settings(&no_signpost, || panic!("no signpost asked for")).unwrap(),
            Some(ReplicaSettings {
                features_off: true,
                signpost: None,
            })
        );
        let off = Protections {
            signposting: false,
            features_off: false,
            ..Protections::default()
        };
        assert_eq!(replica_settings(&off, source).unwrap(), None);
    }
}
