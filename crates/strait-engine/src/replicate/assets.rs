// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The assets of a release: read with it, and written into its copy one by one (FJ-29, GL-30).
//!
//! The engine moves an asset's bytes itself, from the source's storage through a file with no
//! name to the destination's upload, and checks them against the size and the digest the
//! source gave (GH-38, PROTO-24). An asset whose bytes the destination can't take, too big or
//! of a type it refuses, or that can't be downloaded, isn't copied: a loss of its own, logged
//! once as degraded, and the release syncs without it (ENG-39).

use strait_sdk::fingerprint;
use strait_sdk::model::{Asset, AssetKind, ObjectKind, Origin, Release};
use strait_sdk::protocol::{CopyKey, ObjectPath, Outcome, ReadCopy, ReplicaAsset, ReplicaObject};

use super::copies::{CopyWrite, Fetched, Wrote};
use super::downloads::SourceFile;
use super::releases::{ReleaseDrain, release_origin, tags};
use super::removals::{Removal, Removed};
use super::{Run, mask, outcome_error, second};
use crate::store::{ObjectRecord, ObjectStore, Queued, ReleaseStore, Uses};
use crate::{ConnectorOperation, Error};

/// The fields of a replica asset, each with the source field it is written from. Its `url` is
/// one only where its copy is a link.
const ASSET_FIELDS: [(&str, &str); 2] = [("name", "name"), ("label", "label")];
const URL: &str = "url";

/// Whether a destination holds an asset's bytes: a GitLab that doesn't gets a link to the
/// source's file (SCOPE-11).
const BYTES: &str = "asset.bytes";

impl Run<'_> {
    /// Records the assets of a release as read, and has the copies of those it no longer has
    /// removed.
    pub(super) fn record_assets(&mut self, release: &Release) -> Result<(), Error> {
        for asset in &release.assets {
            let record = ObjectRecord {
                origin: &asset.origin,
                repository: &release.repository,
                number: None,
                parent: Some(&release.origin),
                tag: Some(&release.tag),
                created_at: None,
                fingerprint: &source_fingerprint(asset),
                actors: Vec::new(),
            };
            self.store.record_object(&record, self.clock.now())?;
        }
        let listed: Vec<_> = release.assets.iter().map(|asset| &asset.origin).collect();
        Ok(self.store.withdraw_assets(&release.origin, &listed)?)
    }

    /// Writes one asset into its release's copy: its bytes uploaded with its name, or a link
    /// to its file where the destination takes no bytes; then only what changed of its name
    /// and its label. Whether it is up to date, or set aside; none once nothing more is written
    /// to the replica.
    pub(super) async fn write_asset(
        &mut self,
        into: ReleaseDrain<'_>,
        queued: &Queued,
    ) -> Result<Option<bool>, Error> {
        let ReleaseDrain {
            source,
            destination,
            repository,
            path,
            replica,
            read,
            ..
        } = into;
        let Some(release) = &queued.parent else {
            return Ok(Some(true));
        };
        let release_copy = {
            let release = release_origin(&queued.origin, release);
            self.store.copy(&release, &destination.id)?
        };
        // Its release was refused, or waits: so does it.
        let Some(release_copy) = release_copy else {
            return Ok(Some(true));
        };
        let release = match read.releases.find(&repository.key, release) {
            Fetched::Found(release) if release.draft => return Ok(Some(false)),
            Fetched::Found(release) => release,
            Fetched::Gone => {
                // With its release, whose copies the next cycle removes; or its release was
                // recorded since.
                return Ok(Some(false));
            }
            Fetched::Unread => return Ok(Some(false)),
        };
        let mut assets = release.assets.iter();
        let Some(asset) = assets.find(|asset| asset.origin == queued.origin) else {
            // Another queue's listing found it gone: its copy is removed next cycle.
            return Ok(Some(false));
        };

        let mut copy = queued.copy.as_ref();
        let linked = copy.map(|copy| copy.field_mask.iter().any(|field| field == URL));
        // A copy that holds its bytes keeps them, whatever the destination takes now.
        let link = match linked {
            Some(false) => None,
            _ => self.asset_link(into, &release, asset).await?,
        };
        if let (Some(true), None, Some(stale)) = (linked, &link, copy) {
            // The destination takes bytes since: the asset replaces its link.
            let removal = Removal {
                origin: &asset.origin,
                repository,
                replica,
                copy: &stale.key,
                parent: Some(&release_copy.key),
                holder: None,
            };
            match self.remove(destination, removal).await? {
                Removed::Gone => copy = None,
                Removed::ReplicaLost => return Ok(None),
                Removed::Waits => return Ok(Some(false)),
                Removed::Refused(outcome) => {
                    tracing::warn!(
                        object = %asset.origin.key,
                        destination = %destination.id.destination,
                        "the asset stays a link to its source, which the destination refused to \
                         remove: {outcome}"
                    );
                    self.failure();
                    return Ok(Some(false));
                }
            }
        }

        let mut mask = mask(&ASSET_FIELDS, &read.asset_readable);
        mask.retain(|field| destination.holds(ObjectKind::Asset, field));
        let file = SourceFile {
            source,
            path,
            origin: &asset.origin,
            embedded_in: None,
            size: asset.size,
            digest: asset.digest.as_deref(),
            limit: destination.asset_limit,
        };
        let file = link.is_none().then_some(&file);
        if link.is_some() {
            mask.push(URL.to_string());
        }
        let label = asset.label.clone().filter(|label| !label.is_empty());
        let object = ReplicaAsset {
            name: asset.name.clone(),
            label: label.filter(|_| mask.iter().any(|field| field == "label")),
            url: link,
        };
        let write = CopyWrite {
            origin: &asset.origin,
            repository,
            replica,
            number: None,
            copy,
            parent: Some(&release_copy.key),
            rendered: &object,
            object: ReplicaObject::Asset,
            mask: &mask,
            source_fingerprint: &source_fingerprint(asset),
            degraded: Vec::new(),
            render_restore: None,
            uses: Uses::default(),
            stands_in: false,
            file,
            read: None,
            header_alone: false,
            to_close: false,
        };
        let too_big = |limit| asset.size.is_some_and(|size| size > limit);
        if file.is_some() && copy.is_none() && destination.asset_limit.is_some_and(too_big) {
            // Never downloaded for nothing.
            let outcome = Outcome::Validation {
                field: Some("size".into()),
            };
            self.reject(destination, &write.subject(), &outcome)?;
            return Ok(Some(true));
        }
        let wrote = self.write_copy(destination, write).await?;
        if wrote == Wrote::Failed {
            self.look_for_release(into, &release.origin, release_copy.key)
                .await?;
        }
        if wrote.landed() {
            let kind = ObjectKind::Asset;
            let fields = ["content_type", "created_at"];
            self.degraded_in_scope(destination, kind, &read.asset_readable, fields)?;
        }
        Ok(self.count_copy(ObjectKind::Asset, wrote))
    }

    /// Looks whether the release of an asset that wasn't written is still there. One deleted on
    /// the destination is queued again: nothing of it may have changed, and its assets would
    /// find it gone each cycle (ENG-29).
    async fn look_for_release(
        &mut self,
        into: ReleaseDrain<'_>,
        release: &Origin,
        copy: CopyKey,
    ) -> Result<(), Error> {
        let connected = &into.destination.connected;
        // Where the asset was just asked for, which may have found the replica elsewhere.
        let replica = self.last_found(into.destination, into.repository, into.replica)?;
        let read = connected
            .connector
            .read_copy(ReadCopy {
                kind: ObjectKind::Release,
                replica: replica.key,
                copy: Some(copy),
                parent: None,
            })
            .await;
        if let Err(Outcome::NotFound) = self.settle(connected, read)? {
            self.store.requeue_release(release, &into.destination.id)?;
        }
        Ok(())
    }

    /// What an asset's copy links in place of holding its bytes: what a link at the source
    /// points at, or the file at the source, where the destination takes no bytes.
    async fn asset_link(
        &self,
        into: ReleaseDrain<'_>,
        release: &Release,
        asset: &Asset,
    ) -> Result<Option<String>, Error> {
        if asset.kind == AssetKind::Link {
            return Ok(asset.url.clone());
        }
        let replica = Some(into.replica.key.key.as_str());
        if !self.lowered(into.destination, replica, BYTES)? {
            return Ok(None);
        }
        let url = into
            .source
            .connector
            .url_of(&ObjectPath::Asset {
                repository: into.path.clone(),
                tag: tags::name_of(&release.tag).to_string(),
                name: asset.name.clone(),
            })
            .await
            .map_err(|outcome| outcome_error(ConnectorOperation::UrlOf, outcome))?;
        Ok(Some(url.into()))
    }
}

/// An asset's source fingerprint: its part of its release's snapshot, times truncated to
/// seconds (ENG-17, ST-6).
fn source_fingerprint(asset: &Asset) -> String {
    let mut asset = asset.clone();
    asset.created_at = second(asset.created_at);
    fingerprint::of(&asset)
}
