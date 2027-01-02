// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a run counted, which a cycle logs as it ends.

use std::collections::{BTreeMap, BTreeSet};

use strait_sdk::model::ObjectKind;

use crate::schedule::{DeletionBound, PassCost};

/// What one run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub repositories: usize,
    pub provisioned: usize,
    /// Repositories a destination can't host, each logged: an action-needed condition for
    /// a person to resolve, such as a path a native repository holds (ADR 0016).
    pub not_provisioned: usize,
    pub refs_pushed: usize,
    pub refs_deleted: usize,
    pub refs_refused: usize,
    /// Refs and copies whose drift on a replica was corrected, a deleted copy created again
    /// included, each logged in the sync log (GIT-13, ENG-31, ENG-32).
    pub corrections: usize,
    /// Issue numbers found taken on a destination by an object Strait didn't write, each
    /// logged: the copy took the next free number (ENG-33).
    pub native_found: usize,
    /// Replicas that went `disconnected`, Strait unable to read them, or `missing`, deleted
    /// on their destination (ENG-32).
    pub disconnected: usize,
    pub missing: usize,
    /// Kept tips pruned so that a replica stays within its destination's size limit
    /// (GIT-18).
    pub tips_pruned: usize,
    /// Replicas whose refs fall behind their source's, each logged: pushing them would take
    /// the replica past its destination's size limit even with every kept tip pruned. The
    /// replica stays `replicating`, or `provisioning` if it still was (GIT-26, GIT-28).
    pub refs_behind: usize,
    /// Replicas whose refs wait for a coming month's LFS allowance, each logged (GIT-23).
    pub lfs_waiting: usize,
    /// Replicas whose refs wait on LFS objects their source didn't serve, or their
    /// destination didn't take, each logged: a ref is never pushed as pointers alone
    /// (GIT-23).
    pub lfs_missing: usize,
    /// The bytes of LFS objects downloaded into the cache, by their pointers (GIT-22).
    pub lfs_downloaded: u64,
    /// Issues read from a source whose source fingerprint changed, new ones included
    /// (ENG-17).
    pub issues_read: usize,
    /// Actors found renamed, and those whose account was found deleted, their objects gone to
    /// `ghost` (GH-25).
    pub actors_renamed: usize,
    pub actors_ghosted: usize,
    /// The source instances whose Actors are asked for one by one, daily, because the node ids
    /// Strait derives aren't the forge's: a rename shows within a day there (GH-26).
    pub actors_one_by_one: BTreeSet<String>,
    /// Issue copies created and updated on destinations, a copy that became a stub included.
    pub issues_created: usize,
    pub issues_updated: usize,
    /// Of the copies updated, those whose header block alone was written again, with no read of
    /// the source (ENG-55).
    pub headers_rewritten: usize,
    /// Stubs created in place of issues with no copy, so that numbers keep the source's:
    /// issues the source no longer has, and issues the destination refused (ENG-92,
    /// ENG-81).
    pub stubs_created: usize,
    /// Copies a destination refused, set aside until something changes, each logged in the
    /// sync log once. They fail nothing (ENG-78).
    pub rejected: usize,
    /// Comments read from a source whose source fingerprint changed, new ones included
    /// (ENG-17).
    pub comments_read: usize,
    /// Comment copies created, updated and removed on destinations: removed once the source no
    /// longer has the comment, or the issue it is on (ENG-69, ENG-71, ENG-73).
    pub comments_created: usize,
    pub comments_updated: usize,
    pub comments_removed: usize,
    /// Labels and milestones read from a source whose source fingerprint changed, new ones
    /// included (ENG-17).
    pub labels_read: usize,
    pub milestones_read: usize,
    /// Label and milestone copies created and updated on destinations.
    pub labels_created: usize,
    pub labels_updated: usize,
    pub milestones_created: usize,
    pub milestones_updated: usize,
    /// Label and milestone copies removed, the source no longer having them, and those kept
    /// instead, each logged, because an object Strait didn't write uses them (ENG-74).
    pub labels_removed: usize,
    pub labels_kept: usize,
    pub milestones_removed: usize,
    pub milestones_kept: usize,
    /// Releases read from a source whose source fingerprint changed, new ones and those turned
    /// back into a draft included (ENG-17, ENG-76).
    pub releases_read: usize,
    /// Release and asset copies created, updated and removed on destinations: an asset's that
    /// goes with its release's counts as removed too.
    pub releases_created: usize,
    pub releases_updated: usize,
    pub releases_removed: usize,
    pub assets_created: usize,
    pub assets_updated: usize,
    pub assets_removed: usize,
    /// Assets a destination can't take, or that couldn't be downloaded, each logged once as
    /// degraded: their releases sync without them (ENG-39).
    pub assets_degraded: usize,
    /// Attachments copied to a destination, each once for each copy that holds it; and those a
    /// destination can't take, or that couldn't be downloaded, each logged once as degraded: the
    /// bodies that embed them sync with the source's link (ENG-39).
    pub attachments_copied: usize,
    pub attachments_degraded: usize,
    /// Copies of attachments removed, no text on the replica embedding them any more (ENG-73).
    pub attachments_removed: usize,
    /// Repositories a destination's rules leave out, with no replica there, and new ones
    /// waiting under `auto_join = false`, counted per destination (ENG-58).
    pub not_selected: usize,
    pub waiting: usize,
    /// Replicas their destination's ceiling or forge holds below their source's visibility
    /// this cycle (ENG-60).
    pub capped: usize,
    /// Replicas narrowed because their source narrowed, and widened to their final
    /// visibility (ENG-61, GIT-28).
    pub narrowed: usize,
    pub widened: usize,
    /// Replicas whose repository left the selection, `stopped`, and that resumed when it
    /// matched again (ENG-59).
    pub stopped: usize,
    pub resumed: usize,
    /// Replicas renamed after their source repository, or onto the path an override
    /// names, and replicas archived and unarchived after their source (ENG-62).
    pub renamed: usize,
    pub archived: usize,
    pub unarchived: usize,
    /// Repositories halted because a narrowing failed, or because the destination ran a
    /// command in a copy's text, each logged: an action-needed condition for a person to
    /// resolve (ENG-61, ENG-57, ADR 0016).
    pub halted: usize,
    /// Replicas whose source repository was deleted or transferred out, `orphaned`, and
    /// those that recovered when the same id came back within 90 days (ENG-63, ENG-64).
    pub orphaned: usize,
    pub recovered: usize,
    /// Repositories or syncs that failed, each logged.
    pub failures: usize,
    /// Each pass, with what it was estimated to cost and what it cost (ENG-6).
    pub passes: Vec<PassCost>,
    /// Scheduled work that fell due and ran, by its cadence: `relation_probe`,
    /// `collection_listing`, `actor_check`, `reconciliation.issue` and `ls_remote`
    /// (ENG-10).
    pub slots: BTreeMap<String, usize>,
    /// How soon the deletions of each sync's source are found, by the sync's key: "not
    /// detected" where the reconciliation pass can't run (ENG-11).
    pub deletion_bounds: BTreeMap<String, DeletionBound>,
    /// Source work still waiting once the run's time was up, every sync's together: the
    /// backlog (ENG-9).
    pub backlog: usize,
}

impl Report {
    /// Counts a copy of an object of `kind` written to a destination.
    pub(super) fn count_written(&mut self, kind: ObjectKind, created: bool) {
        let (created_count, updated_count) = match kind {
            ObjectKind::Issue => (&mut self.issues_created, &mut self.issues_updated),
            ObjectKind::Comment => (&mut self.comments_created, &mut self.comments_updated),
            ObjectKind::Label => (&mut self.labels_created, &mut self.labels_updated),
            ObjectKind::Milestone => (&mut self.milestones_created, &mut self.milestones_updated),
            ObjectKind::Release => (&mut self.releases_created, &mut self.releases_updated),
            ObjectKind::Asset => (&mut self.assets_created, &mut self.assets_updated),
            _ => return,
        };
        *if created {
            created_count
        } else {
            updated_count
        } += 1;
    }

    /// Counts a copy of an object of `kind` removed from a destination.
    pub(super) fn count_removed(&mut self, kind: ObjectKind) {
        *match kind {
            ObjectKind::Comment => &mut self.comments_removed,
            ObjectKind::Label => &mut self.labels_removed,
            ObjectKind::Milestone => &mut self.milestones_removed,
            ObjectKind::Attachment => &mut self.attachments_removed,
            ObjectKind::Release => &mut self.releases_removed,
            ObjectKind::Asset => &mut self.assets_removed,
            _ => return,
        } += 1;
    }

    /// Counts a copy of a label or of a milestone kept for native objects (ENG-74).
    pub(super) fn count_kept(&mut self, kind: ObjectKind) {
        *match kind {
            ObjectKind::Label => &mut self.labels_kept,
            ObjectKind::Milestone => &mut self.milestones_kept,
            _ => return,
        } += 1;
    }

    /// Adds what another run did beside this one, a destination's queue (ENG-23).
    pub(super) fn add(&mut self, other: Report) {
        let Report {
            repositories,
            provisioned,
            not_provisioned,
            refs_pushed,
            refs_deleted,
            refs_refused,
            corrections,
            native_found,
            disconnected,
            missing,
            tips_pruned,
            refs_behind,
            lfs_waiting,
            lfs_missing,
            lfs_downloaded,
            issues_read,
            actors_renamed,
            actors_ghosted,
            actors_one_by_one,
            issues_created,
            issues_updated,
            headers_rewritten,
            stubs_created,
            rejected,
            comments_read,
            comments_created,
            comments_updated,
            comments_removed,
            labels_read,
            milestones_read,
            labels_created,
            labels_updated,
            milestones_created,
            milestones_updated,
            labels_removed,
            labels_kept,
            milestones_removed,
            milestones_kept,
            releases_read,
            releases_created,
            releases_updated,
            releases_removed,
            assets_created,
            assets_updated,
            assets_removed,
            assets_degraded,
            attachments_copied,
            attachments_degraded,
            attachments_removed,
            not_selected,
            waiting,
            capped,
            narrowed,
            widened,
            stopped,
            resumed,
            renamed,
            archived,
            unarchived,
            halted,
            orphaned,
            recovered,
            failures,
            passes,
            slots,
            deletion_bounds,
            backlog,
        } = other;
        self.repositories += repositories;
        self.provisioned += provisioned;
        self.not_provisioned += not_provisioned;
        self.refs_pushed += refs_pushed;
        self.refs_deleted += refs_deleted;
        self.refs_refused += refs_refused;
        self.corrections += corrections;
        self.native_found += native_found;
        self.disconnected += disconnected;
        self.missing += missing;
        self.tips_pruned += tips_pruned;
        self.refs_behind += refs_behind;
        self.lfs_waiting += lfs_waiting;
        self.lfs_missing += lfs_missing;
        self.lfs_downloaded += lfs_downloaded;
        self.issues_read += issues_read;
        self.actors_renamed += actors_renamed;
        self.actors_ghosted += actors_ghosted;
        self.actors_one_by_one.extend(actors_one_by_one);
        self.issues_created += issues_created;
        self.issues_updated += issues_updated;
        self.headers_rewritten += headers_rewritten;
        self.stubs_created += stubs_created;
        self.rejected += rejected;
        self.comments_read += comments_read;
        self.comments_created += comments_created;
        self.comments_updated += comments_updated;
        self.comments_removed += comments_removed;
        self.labels_read += labels_read;
        self.milestones_read += milestones_read;
        self.labels_created += labels_created;
        self.labels_updated += labels_updated;
        self.milestones_created += milestones_created;
        self.milestones_updated += milestones_updated;
        self.labels_removed += labels_removed;
        self.labels_kept += labels_kept;
        self.milestones_removed += milestones_removed;
        self.milestones_kept += milestones_kept;
        self.releases_read += releases_read;
        self.releases_created += releases_created;
        self.releases_updated += releases_updated;
        self.releases_removed += releases_removed;
        self.assets_created += assets_created;
        self.assets_updated += assets_updated;
        self.assets_removed += assets_removed;
        self.assets_degraded += assets_degraded;
        self.attachments_copied += attachments_copied;
        self.attachments_degraded += attachments_degraded;
        self.attachments_removed += attachments_removed;
        self.not_selected += not_selected;
        self.waiting += waiting;
        self.capped += capped;
        self.narrowed += narrowed;
        self.widened += widened;
        self.stopped += stopped;
        self.resumed += resumed;
        self.renamed += renamed;
        self.archived += archived;
        self.unarchived += unarchived;
        self.halted += halted;
        self.orphaned += orphaned;
        self.recovered += recovered;
        self.failures += failures;
        self.backlog += backlog;
        self.passes.extend(passes);
        self.deletion_bounds.extend(deletion_bounds);
        for (slot, count) in slots {
            *self.slots.entry(slot).or_default() += count;
        }
    }
}
