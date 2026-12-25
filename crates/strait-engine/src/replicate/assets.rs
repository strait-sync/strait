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
use strait_sdk::protocol::{
    BlobSource, CopyKey, ObjectPath, Outcome, ReadCopy, ReplicaAsset, ReplicaObject, RepositoryPath,
};

use super::copies::{CopyWrite, Fetched, Wrote};
use super::rejections::{Sorted, Subject};
use super::releases::{ReleaseDrain, release_origin, tags};
use super::removals::{Removal, Removed};
use super::{Connected, Destination, Run, mask, outcome_error, second};
use crate::pacing::blobs::HeldBlob;
use crate::pacing::transport::Downloaded;
use crate::store::{ObjectRecord, ObjectStore, Queued, ReleaseStore, Uses};
use crate::{ConnectorOperation, Error};

/// The fields of a replica asset, each with the source field it is written from. Its `url` is
/// one only where its copy is a link.
const ASSET_FIELDS: [(&str, &str); 2] = [("name", "name"), ("label", "label")];
const URL: &str = "url";

/// Whether a destination holds an asset's bytes: a GitLab that doesn't gets a link to the
/// source's file (SCOPE-11).
const BYTES: &str = "asset.bytes";

/// Where the bytes of an asset a write creates come from.
#[derive(Clone, Copy)]
pub(super) struct Bytes<'a> {
    source: &'a Connected,
    /// Where its repository is on the source.
    path: &'a RepositoryPath,
    asset: &'a Asset,
}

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
                // Off the queue with its release, until deletions are confirmed (#39).
                self.store.forget(&queued.origin)?;
                return Ok(Some(true));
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
            _ => self.asset_link(into, &release, asset)?,
        };
        if let (Some(true), None, Some(stale)) = (linked, &link, copy) {
            // The destination takes bytes since: the asset replaces its link.
            let removal = Removal {
                origin: &asset.origin,
                repository,
                replica,
                copy: &stale.key,
                parent: Some(&release_copy.key),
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
        let bytes = Bytes {
            source,
            path,
            asset,
        };
        let bytes = link.is_none().then_some(&bytes);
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
            bytes,
        };
        let too_big = |limit| asset.size.is_some_and(|size| size > limit);
        if bytes.is_some() && copy.is_none() && destination.asset_limit.is_some_and(too_big) {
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
        let read = connected
            .connector
            .read_copy(ReadCopy {
                kind: ObjectKind::Release,
                replica: into.replica.key.clone(),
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
    fn asset_link(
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
            .map_err(|outcome| outcome_error(ConnectorOperation::UrlOf, outcome))?;
        Ok(Some(url.into()))
    }

    /// Downloads an asset's bytes into a file with no name, and holds them for one upload to
    /// `destination` (GH-38, PROTO-24). Bytes that aren't those the source said are never
    /// uploaded. A download that fails is tried again next cycle; the third in a row, from a
    /// source that answers, sets the asset aside for a day (ENG-14, ENG-39).
    pub(super) async fn download(
        &mut self,
        destination: &Destination,
        subject: &Subject<'_>,
        bytes: &Bytes<'_>,
    ) -> Result<Result<HeldBlob, Sorted>, Error> {
        let Bytes {
            source,
            path,
            asset,
        } = *bytes;
        let answered = self.answers(source);
        let request = source
            .connector
            .blob_source(BlobSource {
                origin: asset.origin.clone(),
                path: path.clone(),
                embedded_in: None,
            })
            .await;
        let failed = match self.settle(source, request)? {
            Err(outcome) => outcome,
            Ok(request) => {
                std::fs::create_dir_all(&self.cache_root)
                    .map_err(Error::io(format!("creating {}", self.cache_root.display())))?;
                let what = "keeping an asset's bytes for its upload";
                let file = tempfile::tempfile_in(&self.cache_root).map_err(Error::io(what))?;
                let kept = file.try_clone().map_err(Error::io(what))?;
                let mut kept = tokio::fs::File::from_std(kept);
                let size = asset.size.or(destination.asset_limit);
                let downloaded = source.transport.download(&request, &mut kept, size).await;
                match downloaded {
                    Ok(Ok(Downloaded::Whole { size, sha256 }))
                        if asset.size.is_none_or(|said| said == size)
                            && asset.digest.as_ref().is_none_or(|said| *said == sha256) =>
                    {
                        return Ok(Ok(destination.connected.transport.hold(file, size)));
                    }
                    Ok(Ok(Downloaded::Throttled)) => Outcome::RateLimited { retry_after: None },
                    Ok(Ok(refused)) => {
                        tracing::warn!(
                            asset = %asset.origin.key,
                            "an asset's download isn't what the source says it holds: {refused}"
                        );
                        Outcome::Unavailable
                    }
                    Ok(Err(error)) => return Err(Error::io(what)(error)),
                    Err(error) => Outcome::from(error),
                }
            }
        };
        tracing::warn!(
            asset = %asset.origin.key,
            destination = %destination.id.destination,
            "the asset's bytes weren't downloaded: {failed}"
        );
        // A request that wasn't sent, a source that is down, or one that asks to wait, says
        // nothing of the asset.
        let its_own = answered && !matches!(failed, Outcome::RateLimited { .. });
        if its_own && self.poisonous(destination, subject)? {
            self.reject(destination, subject, &Outcome::Unavailable)?;
            return Ok(Err(Sorted::Rejected));
        }
        self.failure();
        Ok(Err(Sorted::Waits))
    }
}

/// An asset's source fingerprint: its part of its release's snapshot, times truncated to
/// seconds (ENG-17, ST-6).
fn source_fingerprint(asset: &Asset) -> String {
    let mut asset = asset.clone();
    asset.created_at = second(asset.created_at);
    fingerprint::of(&asset)
}
