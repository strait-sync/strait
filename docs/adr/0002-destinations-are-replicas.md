---
status: accepted
---

# Destinations are replicas: authority, drift and origin

In one-way sync, every repository and forge object Strait copies to a destination is a **replica** owned by the source. Changes made directly on a replica are not supported. When Strait finds **drift**, it restores the source version, but never silently: it keeps what it overwrote and reports the correction. Authority is recorded as data: an authority state per repository and destination, plus an **origin** on every synced object. Two-way sync (H2) can then move ownership object by object, without reworking the model. GitLab Free and Forgejo can't make a public repository read-only to humans while Strait keeps writing to it, so Strait protects replicas where it can and corrects the rest.

## Authority

- **Authority state**, one per repository and destination:
  - `provisioning`: first full copy.
  - `replicating`: the source is authoritative.
  - `disconnected`: credentials or access keep failing; still a replica; returns to `replicating`.
  - `missing`: the replica repository was deleted on the destination; waits for explicit confirmation before it is provisioned again.
  - `stopped`: removed from sync; can be restarted, and resumes with drift correction. _Amended by [ADR 0009](0009-organization-lifecycle.md): also entered when a repository leaves a destination's selection, or when a person keeps an orphaned replica._
  - `cut over`: the destination becomes authoritative; Strait removes its locks and signposting and stops for good.
  - `halted`: Strait stopped writing because a write had an outcome it can't undo; still a replica; resumes only on explicit confirmation. _Added by [ADR 0006](0006-sync-state.md)._
  - `orphaned`: the source repository is gone from the organization, deleted or transferred out; the replica is kept as it is; after a 90-day window, it is narrowed to private and waits for a person to delete or keep it. _Added by [ADR 0009](0009-organization-lifecycle.md)._
- **The first milestone ships every state except `cut over`.** `cut over` is part of the model but is built with the gradual-migration work.
- **`stopped` leaves the replica as it is**, locks and signposting included. Archiving is an explicit option, never the default: on GitLab, archiving removes fork links, closes merge requests from forks and deletes Pages.
- **Origin.** Every synced object carries its home forge and its native id there, in the canonical model and in its mapping row, from day one. In H1 the origin is always on the source.

## Detecting drift

- **Git: always.** Every push uses `--force-with-lease` against the ref Strait last pushed, so a ref someone else moved fails the push. _Amended by [ADR 0015](0015-rejected-objects.md): a failed lease whose destination ref holds the value Strait recorded it intended to push (or is absent, for a deletion) is Strait's own unrecorded write, not drift._
- **Forge objects: read before write.** Before updating an object, Strait reads that one object from the destination. It compares the object with a fingerprint of what it last wrote, kept in the sync state. This is a targeted read of an object whose source changed, not a scan. _Amended by [ADR 0010](0010-running-strait.md): a copy found exactly as Strait would render it now from the source is never drift; the written fingerprint is refreshed._
- **Drift check: a capability each destination declares.** It re-reads a replica to find drift that no write has hit yet. _Amended by [ADR 0011](0011-connector-protocol.md): a drift check needs the connector's probe to report it possible and the instance's repeated-listing setting (ADR 0008) to allow it._
  - On by default for self-hosted instances (self-managed GitLab, Forgejo). _Amended by [ADR 0008](0008-change-detection.md): on by default where the instance's repeated-listing setting allows it, off by default for known hosted instances, Codeberg included._
  - Off on GitLab.com, whose Acceptable Use Policy and API Terms ban "repeated or systematic bulk exporting". There, `strait verify` runs a check on demand. Strait offers no built-in schedule for it on GitLab.com, and the docs say not to run it from cron.
  - The first milestone ships without drift checks and relies on read before write plus its own sync state.

## Correcting drift

- **Forge objects.** Strait writes the source version and records the overwritten destination version in the sync log, as a reported correction.
- **Git refs.** Strait pushes the overwritten tip to `refs/strait/overwritten/<branch>/<timestamp>` on the destination, then force-updates the ref to the source tip and reports it. If a forge refuses pushes to `refs/strait/*`, overwritten tips are kept in Strait's local clone instead. How long they are kept is part of the organization lifecycle rules. _Amended by [ADR 0009](0009-organization-lifecycle.md): 90 days by default on the destination, per destination, `0` to turn off. GitLab and Forgejo both accept pushes to `refs/strait/*`._ _Amended by [ADR 0015](0015-rejected-objects.md): no second backup is pushed when a `refs/strait/overwritten/<ref>/*` ref already points at that commit._ _Amended after [the milestone spec](../spec/README.md): when the destination refuses the source tip for its size and no chunk of it lands, a branch that only moved forward at the source is put back to the value Strait last pushed there. Any other ref, and a branch the destination keeps from being put back, stays on the tip it was found at, which the next push's lease then names: what a source rewrite took away is never pushed again, and nothing is deleted for want of a value to put back. Either way the correction is reported once, and the source tip is tried again every cycle._
- **Deleted objects.** An issue, comment, release, label or milestone deleted on the destination is recreated, and its mapping row gets the new destination id. On GitLab the original issue number is requested again. On Forgejo the number map is updated.
- **A 404 is not proof of deletion.** GitLab also answers 404 when the token has lost access. Before recreating anything, Strait checks access to the parent repository. If access is gone, the repository is `disconnected`, not deleted.
- **A deleted repository is never recreated automatically.** An admin may have removed it, or a DMCA takedown or forge moderation, and recreating it would look like evasion. It goes to `missing` and waits for explicit confirmation.

## Objects created on a replica

- **Native objects** are issues, comments, labels, branches and tags that someone other than Strait created on a replica. Strait never edits, deletes or adopts them into its mapping, and reports them when it finds them. _Amended by [ADR 0013](0013-source-deletions.md): a label or milestone deleted at the source is kept on a replica while a native issue or merge or pull request uses it, and Strait takes it off its own copies only._
- **Number collisions.** When a native issue holds the number of a source issue (GitLab answers 409), the synced issue takes the next free number, which is recorded in the number map.
- **Refs that exist only on the destination** are never touched. Strait pushes only refs it tracks.

## Protecting the replicas Strait creates

Each protection is on by default and can be switched off per destination:

- **Lock every synced issue:** at creation on GitLab, with a second call on Forgejo. Only members (GitLab) or writers (Forgejo) can still comment. Mirroring a reopen on GitLab takes three writes: unlock, reopen, lock. _Amended by [ADR 0014](0014-destination-rules.md): on Forgejo the lock carries a fixed signposting reason, "Replica: comment on the source"; the source's lock and its reason show on the header's fields line._
- **Turn off forking on GitLab**, so strangers can't open merge requests.
- **Signposting:** the website field points to the source repository. On GitLab, a custom issue tracker link points to the source's issues. The description stays as the source has it. _Amended after [the milestone spec](../spec/README.md): a GitLab project has no website field, so on GitLab the issue tracker link is the only signpost._

**Not enforced: roles.** Strait doesn't manage members in the first milestone. The docs recommend that humans get Reporter or below on GitLab, and read-only on Forgejo. With those roles, nobody but Strait can push. _Amended by [ADR 0017](0017-personal-namespaces.md): in a personal namespace the human is the owner, so protections bind everyone but them; the owner's edits are drift, corrected and recorded like anyone's._

## Sync log

- **What it is:** an append-only record of what Strait did, separate from the sync state (the current mapping).
- **What goes in it:** corrections, the content they overwrote, and native objects found. _Amended by [ADR 0016](0016-observability.md): also the onset, escalation and clearing of every degraded or action-needed condition, `gap` entries for stretches with no completed sweep, and capability entries._
- **Retention:** limited and configurable, 90 days by default. Overwritten content is kept for less time, 30 days by default, because it is other people's text.
- **Purge:** by object, not by person. A request names objects, and Strait drops the overwritten content of every correction on them. Forges don't say who edited a body or a comment, so a person's entries can't be found reliably. _Amended by [ADR 0005](0005-attribution-as-text.md)._
- **Reporting:** "reporting" means an entry in the sync log that the status output surfaces. _Amended by [ADR 0016](0016-observability.md): a condition the status output shows, a sync-log entry it counts, or both._
- **Storage and entries:** decided in [ADR 0006](0006-sync-state.md). _Amended by [ADR 0010](0010-running-strait.md): the sync log is its own file, `log.sqlite`._

## Considered options

- **Shared copy:** people work on the destination too, and Strait coexists with it. Rejected: it is two-way sync without the machinery for it (concurrent edits, number collisions on both forges). Gradual migration runs as a replica until cutover instead.
- **Locking the replica:** archiving blocks Strait's own writes too; on GitLab it is also rate-limited to 60 toggles a minute and destructive on every re-archive. Members-only issue visibility (GitLab) and an external tracker (Forgejo) hide the synced issues from the public. Neither works as a steady-state lock.
- **Silent overwrite:** cheaper by one read per update, but it loses human edits without a trace.
- **Periodic drift scans everywhere:** this is the bulk export GitLab.com's terms target. Kept only where it is allowed, as a capability.

## Horizon check

- **H2 (N-to-N, two-way):** kept open. Origin per object means two-way sync moves ownership instead of merging copies. The authority state already models a destination becoming authoritative (`cut over`). The push lease and read before write are the hooks for detecting concurrent changes.
- **H3 plugins:** kept open. Drift checking is a capability a connector declares, so a plugin connector declares it the same way.
- **H3 interconnection, ForgeFed, backups:** kept open. One home per object matches ForgeFed's model. Overwritten refs and the sync log serve the backup use case.

## Not covered

- Redirecting native issues to the source (comment and close): a possible later opt-in.
- What `cut over` writes in detail: the gradual-migration work.
- How long `refs/strait/overwritten/*` are kept: the organization lifecycle rules. _Decided in [ADR 0009](0009-organization-lifecycle.md)._
- Errors that don't change authority, such as a blocked path on recreation: observability. _Amended by [ADR 0009](0009-organization-lifecycle.md): GitLab.com frees a deleted project's path at once, so the example becomes a path taken by a native repository._ _Decided in [ADR 0016](0016-observability.md): an action-needed condition._ _Objects a destination rejects: [ADR 0015](0015-rejected-objects.md); how the status output shows them: observability._
