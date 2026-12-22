// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Orphaned replicas (ENG-63, ENG-64, GH-23).
//!
//! A replica Strait acts on whose repository the sweep no longer reports is confirmed gone
//! by a read of the repository, by its id and the path the state last knew: answered in
//! another namespace, it was transferred out; `not_found`, it was deleted. Either makes the
//! replica `orphaned` within the cycle that swept: it is kept as it is, and nothing more is
//! written to it but signposting, which names a transfer's new location. With
//! `archive_orphaned` it is archived as it enters, by the narrowing phase's archive
//! restore. A read that fails, or that answers the namespace can't be read either, leaves
//! the replica as it is until a sweep tells more.
//!
//! Within 90 days from detection, the same id swept again recovers the replica by itself:
//! it is provisioned again from what it holds, which writes its signposting back, and its
//! reads catch up from its own cursors. After them, it is narrowed to private in the
//! narrowing phase, a narrowing the destination refuses reported and tried again each
//! cycle, never halting it, and it waits for `replica keep` or `replica delete`.

use std::collections::{BTreeMap, BTreeSet};

use jiff::{SignedDuration, Timestamp};
use strait_sdk::model::{Origin, Snapshot, Visibility};
use strait_sdk::protocol::{
    Action, Namespace, ObjectPath, Outcome, Read, ReplicaObject, ReplicaRepository,
    ReplicaSettings, RepositoryPath, Swept, WriteItem,
};

use super::visibility_dropped;
use crate::replicate::connect::Reach;
use crate::replicate::{Connected, Destination, Run, outcome_error, write_one};
use crate::store::{
    Authority, Lookup, OrphanReason, OrphanStore, Replica, RepositoryStore, SelectionStore,
};
use crate::{ConnectorOperation, Error};

/// How long an orphaned replica waits for its source to come back by itself, from when the
/// sweep confirmed it gone: GitHub's restore window for a deleted repository (ENG-63).
pub(crate) const WINDOW: SignedDuration = SignedDuration::from_hours(24 * 90);

/// Why a repository the sweep no longer reports is gone, and where a transfer took it.
type Gone = Option<(OrphanReason, Option<String>)>;

impl Run<'_> {
    /// Confirms, for each destination of a sync, the replicas Strait acts on whose
    /// repository the sweep no longer reports, and makes each one confirmed gone
    /// `orphaned`. Each repository is read once, whatever the destinations holding it.
    pub(crate) async fn confirm_vanished(
        &mut self,
        sync: &str,
        source: &Connected,
        namespace: &Namespace,
        destinations: &[Destination],
        repositories: &[Swept],
    ) -> Result<(), Error> {
        let swept: BTreeSet<&str> = repositories
            .iter()
            .map(|swept| swept.repository.origin.key.as_str())
            .collect();
        let mut confirmed: BTreeMap<String, Gone> = BTreeMap::new();
        // A queue still at work on one is left to it: the next sweep tells the same.
        let settled = destinations
            .iter()
            .filter(|destination| destination.reach != Reach::Busy);
        for destination in settled {
            for origin in self.store.replicas_on(&destination.id)? {
                if origin.instance != source.instance || swept.contains(origin.key.as_str()) {
                    continue;
                }
                let Some(replica) = self.store.replica(&origin, &destination.id)? else {
                    continue;
                };
                if !matches!(
                    replica.authority,
                    Authority::Provisioning | Authority::Replicating | Authority::Disconnected
                ) {
                    continue;
                }
                let gone = match confirmed.get(&origin.key) {
                    Some(gone) => gone.clone(),
                    None => {
                        let gone = self.confirm_gone(source, namespace, &origin).await?;
                        confirmed.insert(origin.key.clone(), gone.clone());
                        gone
                    }
                };
                let Some((reason, location)) = gone else {
                    continue;
                };
                let now = self.clock.now();
                // A recovery reads it again from its own cursors (ENG-59): marked first, so
                // that a stop after it leaves nothing the orphan owes.
                self.store.set_unread(sync, &origin, now)?;
                let archive = destination.archive_orphaned && !replica.archived;
                self.store.orphan(
                    &origin,
                    &destination.id,
                    reason,
                    location.as_deref(),
                    now,
                    archive,
                )?;
                self.report.orphaned += 1;
                tracing::warn!(
                    repository = %origin.key,
                    destination = %destination.id.destination,
                    reason = reason.as_str(),
                    "orphaned: the source repository is gone from the namespace, and its \
                     replica is kept as it is"
                );
            }
        }
        Ok(())
    }

    /// Whether a repository the sweep no longer reports is gone, read by its id and the
    /// path the state last knew (GH-23): in another namespace, transferred out; `not_found`,
    /// deleted. One still in the namespace, a rename the sweep raced, and one that can't
    /// be told, are not.
    async fn confirm_gone(
        &mut self,
        source: &Connected,
        namespace: &Namespace,
        origin: &Origin,
    ) -> Result<Gone, Error> {
        let known = self
            .store
            .repositories(Lookup::Id(&origin.key))?
            .into_iter()
            .find(|repository| repository.origin == *origin);
        let Some(path) = known.as_ref().and_then(|known| known.name.split_once('/')) else {
            return Ok(None);
        };
        let read = Read {
            origin: origin.clone(),
            repository: None,
            path: RepositoryPath {
                owner: path.0.to_string(),
                name: path.1.to_string(),
            },
            number: None,
            parent: None,
        };
        let answered = source.connector.read(read).await;
        Ok(match self.settle(source, answered)? {
            Ok(Snapshot::Repository(found))
                if found.owner.eq_ignore_ascii_case(&namespace.login) =>
            {
                tracing::info!(
                    repository = %origin.key,
                    "the repository is still in the namespace, which the next sweep reports"
                );
                None
            }
            Ok(Snapshot::Repository(found)) => Some((
                OrphanReason::Transferred,
                Some(format!("{}/{}", found.owner, found.name)),
            )),
            Ok(_) => {
                let detail = "a repository read answered another kind".to_string();
                return Err(outcome_error(
                    ConnectorOperation::Read,
                    Outcome::ProtocolError { detail },
                ));
            }
            Err(Outcome::NotFound) => Some((OrphanReason::Deleted, None)),
            Err(Outcome::NoAccess) => {
                tracing::warn!(
                    repository = %origin.key,
                    "the repository the sweep no longer reports can't be read, nor its \
                     namespace: its replicas are kept as they stand"
                );
                None
            }
            Err(outcome) => {
                tracing::warn!(
                    repository = %origin.key,
                    "the repository the sweep no longer reports wasn't read, which the next \
                     cycle tries: {outcome}"
                );
                self.failure();
                None
            }
        })
    }

    /// Recovers an orphaned replica whose repository a sweep reports again, within its
    /// window: it is provisioned again from what it holds, and an archive owed from its
    /// entry is owed no more. Past its window it waits for a person. Whether it recovered.
    pub(super) fn recover(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        now: Timestamp,
    ) -> Result<bool, Error> {
        let Some(orphan) = self.store.orphan_of(origin, &destination.id)? else {
            return Ok(false);
        };
        if now >= orphan.since + WINDOW {
            tracing::warn!(
                repository = %origin.key,
                destination = %destination.id.destination,
                "the repository is back past its replica's 90-day window: the replica waits \
                 for strait replica keep or strait replica delete"
            );
            return Ok(false);
        }
        self.store.set_rearchive(origin, &destination.id, false)?;
        self.store
            .set_authority(origin, &destination.id, Authority::Provisioning, now)?;
        self.report.recovered += 1;
        tracing::info!(
            repository = %origin.key,
            destination = %destination.id.destination,
            "recovered: the repository came back within its window"
        );
        Ok(true)
    }

    /// Tends a destination's orphaned replicas in the narrowing phase, after its narrowings,
    /// which go first (ENG-61): a transfer's new location is signposted, once; past its window a
    /// replica is narrowed to private; and an archive it owes is restored.
    pub(crate) async fn tend_orphans(
        &mut self,
        source: &Connected,
        destination: &Destination,
    ) -> Result<(), Error> {
        for origin in self.store.replicas_on(&destination.id)? {
            if self.stopping() {
                return Ok(());
            }
            let Some(orphan) = self.store.orphan_of(&origin, &destination.id)? else {
                continue;
            };
            let Some(replica) = self.store.replica(&origin, &destination.id)? else {
                continue;
            };
            if let Some(location) = &orphan.location
                && replica.signposted_for.as_deref() != Some(location)
            {
                self.signpost(source, destination, &origin, &replica, location)
                    .await?;
            }
            let looser = replica.visibility != Visibility::Private
                || replica
                    .widening
                    .is_some_and(|widening| widening != Visibility::Private);
            if looser && self.clock.now() >= orphan.since + WINDOW {
                let replica = self.store.replica(&origin, &destination.id)?;
                if let Some(replica) = replica {
                    self.narrow_orphan(destination, &origin, &replica).await?;
                }
            }
            // An archive it still owes, which the narrowing phase restores only for a
            // repository the sweep left out: its source may be back past the window.
            if let Some(replica) = self.store.replica(&origin, &destination.id)?
                && self.rearchives(destination, None, &replica)?
            {
                self.restore_archive(destination, &origin, &replica).await?;
            }
        }
        Ok(())
    }

    /// Points an orphaned replica's signposting at its source's new location: the only
    /// write it takes. An archived replica is unarchived for it, and archived again after.
    async fn signpost(
        &mut self,
        source: &Connected,
        destination: &Destination,
        origin: &Origin,
        replica: &Replica,
        location: &str,
    ) -> Result<(), Error> {
        let Some((owner, name)) = location.split_once('/') else {
            return Ok(());
        };
        // With signposting off, an orphan takes no write at all.
        if !destination.protections.signposting {
            self.store
                .set_signposted(origin, &destination.id, location, None)?;
            return Ok(());
        }
        let url = source
            .connector
            .url_of(&ObjectPath::Repository {
                owner: owner.to_string(),
                name: name.to_string(),
            })
            .map_err(|outcome| outcome_error(ConnectorOperation::UrlOf, outcome))?;
        // The signpost alone: the replica's other settings stay as they are (ENG-63).
        let settings = ReplicaSettings {
            features_off: false,
            signpost: Some(url.to_string()),
            forking_off: None,
            protected_branch: None,
            issue_tracker: None,
            lfs_off: None,
        };
        if replica.archived
            && let Err(outcome) = self
                .unarchive_first(destination, origin, replica, replica.visibility)
                .await?
        {
            tracing::warn!(
                repository = %origin.key,
                destination = %destination.id.destination,
                "the orphaned replica wasn't unarchived for its signposting, which the next \
                 cycle tries: {outcome}"
            );
            self.failure();
            return Ok(());
        }
        let item = WriteItem {
            action: Action::Update,
            replica: Some(replica.key.clone()),
            copy: None,
            parent: None,
            mask: Vec::new(),
            object: ReplicaObject::ReplicaSettings(settings),
        };
        let written = write_one(&destination.connected, item).await;
        let written = self.settle(&destination.connected, written)?;
        if replica.archived {
            self.archive_again(destination, origin, replica, replica.visibility)
                .await?;
        }
        match written {
            Ok(_) => {
                self.store
                    .set_signposted(origin, &destination.id, location, None)?;
                tracing::info!(
                    repository = %origin.key,
                    destination = %destination.id.destination,
                    "signposted: the orphaned replica names where its source went"
                );
            }
            Err(outcome) => {
                tracing::warn!(
                    repository = %origin.key,
                    destination = %destination.id.destination,
                    "the orphaned replica's signposting wasn't written, which the next cycle \
                     tries: {outcome}"
                );
                self.failure();
            }
        }
        Ok(())
    }

    /// Narrows an orphaned replica past its window to private, from what a read of it
    /// finds; an archived one is unarchived for it, and archived again after (ENG-63).
    /// A narrowing that fails is reported, and tried again next cycle: the replica waits
    /// for a person already, so it isn't halted, and one Strait can't read keeps its state.
    async fn narrow_orphan(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        replica: &Replica,
    ) -> Result<(), Error> {
        let failed = |run: &mut Run<'_>, outcome: &Outcome| {
            tracing::warn!(
                repository = %origin.key,
                destination = %destination.id.destination,
                "the orphaned replica wasn't narrowed to private, which the next cycle tries: \
                 {outcome}"
            );
            run.failure();
        };
        let current = match self.read_replica(destination, replica).await? {
            Ok(current) => current,
            Err(outcome) => {
                failed(self, &outcome);
                return Ok(());
            }
        };
        if current.visibility == Visibility::Private {
            self.store
                .set_visibility(origin, &destination.id, Visibility::Private)?;
            self.store.set_widening(origin, &destination.id, None)?;
            return Ok(());
        }
        let archived = current.archived == Some(true);
        self.store.set_archived(origin, &destination.id, archived)?;
        if archived
            && let Err(outcome) = self
                .unarchive_first(destination, origin, replica, current.visibility)
                .await?
        {
            failed(self, &outcome);
            return Ok(());
        }
        let changed = self
            .update_replica(destination, replica, Visibility::Private, None)
            .await?;
        if archived || replica.rearchive {
            self.archive_again(destination, origin, replica, Visibility::Private)
                .await?;
        }
        match changed {
            Ok(written) if !visibility_dropped(&written) => {
                self.store
                    .set_visibility(origin, &destination.id, Visibility::Private)?;
                self.store.set_widening(origin, &destination.id, None)?;
                self.report.narrowed += 1;
                tracing::warn!(
                    repository = %origin.key,
                    destination = %destination.id.destination,
                    "narrowed: its source has been gone for 90 days; the replica waits for \
                     strait replica keep or strait replica delete"
                );
            }
            Ok(_) => failed(self, &Outcome::refused("a narrowing the destination kept")),
            Err(outcome) => failed(self, &outcome),
        }
        Ok(())
    }

    /// Refuses a deletion on another instance than the one the replica was created on: its
    /// key is a key there, and on another instance it may name another repository.
    pub(crate) fn same_instance(
        &self,
        destination: &Destination,
        origin: &Origin,
    ) -> Result<(), Error> {
        let configured = &destination.connected.instance;
        match self.store.replica_instance(origin, &destination.id)? {
            Some(instance) if instance == *configured => Ok(()),
            recorded => Err(Error::Usage(format!(
                "the replica on {} was created on the instance {}, and the configuration \
                 now points it at {configured}: nothing is deleted",
                destination.id.destination,
                recorded.as_deref().unwrap_or("none"),
            ))),
        }
    }

    /// The page of a replica on its destination.
    pub(crate) fn replica_url(
        &self,
        destination: &Destination,
        replica: &Replica,
    ) -> Result<String, Error> {
        let path = ObjectPath::Repository {
            owner: replica.key.path.owner.clone(),
            name: replica.key.path.name.clone(),
        };
        destination
            .connected
            .connector
            .url_of(&path)
            .map(|url| url.to_string())
            .map_err(|outcome| outcome_error(ConnectorOperation::UrlOf, outcome))
    }

    /// Deletes a replica on its destination, by its key, and forgets its state: one the
    /// destination says is gone already is forgotten all the same; one it refuses keeps
    /// both, and the refusal is the error (FJ-6). Once no destination holds a replica of
    /// the repository, its cache goes too: a delete forgets its state (ADR 0010).
    pub(crate) async fn delete_replica(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        replica: &Replica,
    ) -> Result<(), Error> {
        self.same_instance(destination, origin)?;
        let item = WriteItem {
            action: Action::Delete,
            replica: Some(replica.key.clone()),
            copy: None,
            parent: None,
            mask: Vec::new(),
            object: ReplicaObject::Repository(ReplicaRepository {
                namespace: None,
                name: replica.key.path.name.clone(),
                visibility: replica.visibility,
                archived: None,
                object_format: None,
                default_branch: None,
                features_off: None,
                description: None,
                topics: Vec::new(),
            }),
        };
        let written = write_one(&destination.connected, item).await;
        match self.settle(&destination.connected, written)? {
            Ok(_) | Err(Outcome::NotFound) => {}
            Err(outcome) => return Err(outcome_error(ConnectorOperation::Write, outcome)),
        }
        tracing::warn!(
            repository = %origin.key,
            replica = %replica.key.key,
            destination = %destination.id.destination,
            "deleted: the replica, as a person decided"
        );
        if self.store.forget_replica(origin, &destination.id)? {
            let cache = self.cache(origin);
            if cache.exists() {
                std::fs::remove_dir_all(&cache)
                    .map_err(Error::io(format!("removing {}", cache.display())))?;
            }
        }
        Ok(())
    }
}
