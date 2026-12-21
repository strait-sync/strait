// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Whether a destination can host a repository (ENG-65, GIT-24 to GIT-26): its object
//! format, which is never converted; its size against the destination's repository limit,
//! checked before fetching against the size its source reports and before any push
//! against the Git objects and the LFS objects its refs reach; and its LFS objects, which
//! an instance without an LFS server can't take. A repository it can't host is not
//! provisioned, its reason recorded with the time it was first seen (ST-13), and checked
//! again every cycle.

use std::path::Path;

use strait_sdk::model::{ObjectFormat, Origin};
use strait_sdk::protocol::Swept;

use super::tracked;
use crate::Error;
use crate::replicate::{Destination, Run};
use crate::store::{NotProvisionedReason, NotProvisionedStore, RefStore};

impl Destination {
    /// Whether it creates repositories in `format`: SHA-1 when its probe names none.
    pub(crate) fn hosts(&self, format: ObjectFormat) -> bool {
        if self.object_formats.is_empty() {
            format == ObjectFormat::Sha1
        } else {
            self.object_formats.contains(&format)
        }
    }
}

/// Why `destination` can't host `swept` before anything of it is fetched: its object
/// format, or the size its source reports over the repository limit. None when the source
/// reports no size: it is measured once fetched.
pub(super) fn before_fetch(
    destination: &Destination,
    swept: &Swept,
) -> Option<(NotProvisionedReason, String)> {
    let format = swept.repository.object_format;
    if !destination.hosts(format) {
        return Some((
            NotProvisionedReason::ObjectFormat,
            format!("the destination can't create a {format} repository"),
        ));
    }
    match (swept.size, destination.size_limit) {
        (Some(size), Some(limit)) if size > limit => Some((
            NotProvisionedReason::Size,
            format!("its source reports {size} bytes, over the destination's limit of {limit}"),
        )),
        _ => None,
    }
}

impl Run<'_> {
    /// Records that `origin` isn't provisioned on `destination`, logs it with its reason
    /// and the time it was first seen, and counts it.
    pub(crate) fn report_not_provisioned(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        reason: NotProvisionedReason,
        why: &str,
    ) -> Result<(), Error> {
        let now = self.clock.now();
        let recorded = self
            .store
            .record_not_provisioned(origin, &destination.id, reason, now)?;
        tracing::warn!(
            repository = %origin.key,
            destination = %destination.id.destination,
            reason = %reason,
            since = %recorded.since,
            action_needed = reason.action_needed(),
            "not provisioned: {why}"
        );
        self.report.not_provisioned += 1;
        Ok(())
    }

    /// Forgets why `origin` wasn't provisioned on `destination`: it is provisioned, or no
    /// longer a repository the destination is to host.
    pub(crate) fn forget_not_provisioned(
        &mut self,
        destination: &Destination,
        origin: &Origin,
    ) -> Result<(), Error> {
        if let Some(recorded) = self.store.clear_not_provisioned(origin, &destination.id)? {
            tracing::info!(
                repository = %origin.key,
                destination = %destination.id.destination,
                reason = %recorded.reason,
                since = %recorded.since,
                "no longer not provisioned"
            );
        }
        Ok(())
    }

    /// Forgets why `origin` wasn't provisioned on `destination` when it was for one of
    /// `reasons`: a check that just passed clears what it alone finds.
    pub(crate) fn forget_not_provisioned_for(
        &mut self,
        destination: &Destination,
        origin: &Origin,
        reasons: &[NotProvisionedReason],
    ) -> Result<(), Error> {
        let recorded = self.store.not_provisioned(origin, &destination.id)?;
        if recorded.is_some_and(|recorded| reasons.contains(&recorded.reason)) {
            self.forget_not_provisioned(destination, origin)?;
        }
        Ok(())
    }

    /// Why `origin`, fetched, is too big for `destination` before its first push: the Git
    /// objects its branches and tags reach and the LFS objects they name, over the
    /// repository limit (GIT-26).
    pub(super) async fn too_big(
        &self,
        destination: &Destination,
        origin: &Origin,
    ) -> Result<Option<String>, Error> {
        let Some(limit) = destination.size_limit else {
            return Ok(None);
        };
        let source = self
            .store
            .source_refs(origin)?
            .map(|recorded| recorded.refs)
            .unwrap_or_default();
        let tips: Vec<&str> = source
            .iter()
            .filter(|(name, _)| tracked(name))
            .map(|(_, tip)| tip.as_str())
            .collect();
        let size = self
            .replica_size(&self.cache(origin), &tips, destination.lfs)
            .await?;
        Ok((size > limit).then(|| {
            format!(
                "its Git and LFS objects take {size} bytes, over the destination's limit of \
                 {limit}"
            )
        }))
    }

    /// Why the destination can't take the repository's LFS objects, if it can't: it takes
    /// LFS objects, its instance runs no LFS server, and the repository's refs reach some
    /// (GIT-24). With `lfs = false` it holds their pointers.
    pub(super) async fn lacks_lfs_server(
        &self,
        destination: &Destination,
        origin: &Origin,
    ) -> Result<Option<String>, Error> {
        if !destination.lfs || destination.lfs_server != Some(false) {
            return Ok(None);
        }
        let source = self
            .store
            .source_refs(origin)?
            .map(|recorded| recorded.refs)
            .unwrap_or_default();
        let tips: Vec<&str> = source
            .iter()
            .filter(|(name, _)| tracked(name))
            .map(|(_, tip)| tip.as_str())
            .collect();
        let objects = self
            .git
            .lfs_objects(&self.cache(origin), &tips, &[])
            .await?;
        Ok((!objects.is_empty()).then(|| {
            format!(
                "its refs reach {} LFS objects, and the destination's instance runs no LFS \
                 server: with `lfs = false` on the destination, its replica holds their \
                 pointers",
                objects.len()
            )
        }))
    }

    /// What a replica holding `tips` takes on its destination: the cache's Git objects
    /// they reach, on disk, and the LFS objects they name if it takes them (GIT-18,
    /// GIT-26).
    pub(crate) async fn replica_size(
        &self,
        cache: &Path,
        tips: &[&str],
        lfs: bool,
    ) -> Result<u64, Error> {
        let git = self.git.disk_usage(cache, tips, &[]).await?;
        if !lfs {
            return Ok(git);
        }
        // Pointer files state their own sizes: a sum past `u64` is over any limit.
        let lfs = self
            .git
            .lfs_objects(cache, tips, &[])
            .await?
            .values()
            .fold(0u64, |sum, size| sum.saturating_add(*size));
        Ok(git.saturating_add(lfs))
    }
}
