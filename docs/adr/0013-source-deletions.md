---
status: accepted
---

# Source deletions: issues become stubs, the rest is deleted unless a native object relies on it

When an issue, comment, release, label or milestone is deleted at the source, Strait removes its copy on each destination within ADR 0008's deletion bound. An issue's copy becomes a **stub**: closed, locked, emptied, and keeping its number. Deleting it would destroy the native comments on it and break every reference to it on the replica. Comments, releases, and attachments left with no referrer are deleted. A label or milestone is deleted only when no native issue or merge or pull request on the replica uses it. Otherwise it is kept, taken off Strait's copies, and marked as deleted at the source, because stripping it from native objects would edit them, whoever performs the edit (ADR 0002). Until the destination confirms a removal, the copy is `pending-delete`, so a refused removal is never mistaken for a native object later.

## Issues: a stub

- **The copy becomes a stub:**
  - **Title:** "Deleted at the source". The title is third parties' text too, as for a redaction (ADR 0005). A stub for an issue that still exists at the source, whose copy a fail-closed field no longer allows (below), is titled "Not available on this replica" instead.
  - **Body:** one line of stub text. No attribution header, because it carries a login and a date. No source link, because it would answer `404`. The origin marker stays (ADR 0006), so `reconcile --adopt` and the loop guard still recognise the copy as Strait's.
  - **Closed and locked.** Forgejo locks through `PUT /repos/{owner}/{repo}/issues/{index}/lock`, which needs write and adds a timeline entry (v17.0.2, code reading). GitLab's `discussion_locked` needs Planner, Reporter or higher, and GitLab drops it silently without that role (v19.6.3, code reading), so the connector reads it back.
  - **Labels and milestone cleared.** Otherwise the stub stays in label filters, and a closed issue counts toward a milestone's progress on both forges.
- **What goes with it:** Strait's comment copies and relation copies on that issue are deleted, as for a transferred issue (ADR 0009). Native comments stay (ADR 0002).
- **The stub is Strait's copy.** A person who reopens, unlocks or edits it on the replica is drift: ADR 0002's correction puts the stub back and logs what it overwrote.
- **The copy row stays** for as long as the tombstone (ADR 0006), which is indefinitely.
- **A stated limit: edit history.** A stub doesn't erase earlier text, and no API token can delete that history (ADR 0005). On GitLab, anyone who can read the issue can still read its original title and body through GraphQL description versions. On Forgejo, its content history keeps them. Both keep the old title in the timeline. The docs give the same advice as for a redaction: clear this history by hand where the forge allows it.

## Comments, releases and attachments: deleted

- **A comment's copy is deleted.** Strait wrote it, so its account can delete it at any role: GitLab's note policy lets an author delete their own note, and Forgejo lets the poster delete their own comment (v19.6.3 and v17.0.2, code reading).
- **A release's copy is deleted.** Its tag stays on both forges, and the tag follows the Git sync alone (ADR 0009).
- **The asset bytes Strait stored for the release are deleted** wherever Strait stored them. On Forgejo they go with the release. Where they live on a GitLab replica is still for [ADR 0014](0014-destination-rules.md). _Decided in [ADR 0014](0014-destination-rules.md): project uploads, deleted by id._
- **An attachment's copy is deleted once no referrer is left** (ADR 0004): a stub, or a deleted comment or release, may have been the last body that embedded it.
  - **Forgejo:** a comment's attachments are deleted before the comment, because deleting a comment leaves its attachments in storage (v17.0.2, code reading). The poster or a writer may delete them.
  - **GitLab:** deleting a body never deletes its uploads. An upload is deleted by id, which needs Maintainer and GitLab 17.2 or later. On an older GitLab the bytes stay, a stated limit.

## Labels and milestones: deleted unless a native object uses them

- **A destination listing** of the issues and merge or pull requests carrying the label or milestone, in every state: one call, or a paged listing when more than 100 of Strait's copies carry it. Merge and pull requests are off on replicas in the milestone (ADR 0009), and rollout step 2 turns them back on. Anything listed that isn't one of Strait's copies is a native use.
- **No native use:** the copy is deleted. The forge strips it from Strait's copies on its own, as GitHub did at the source.
- **Some native use:** the copy is kept.
  - It is unset from each of Strait's copies that carries it. The sync state knows which copies those are. That is one write per copy, within the deletion bound.
  - Its description says that it was deleted at the source. Its name stays, because renaming could collide, and a milestone isn't closed, because closing would falsely say it is done.
  - The sync log records the native objects that use it.
- **The daily reconciliation pass re-checks each kept label or milestone** (ADR 0008) with the same listing, and deletes it once no native issue or merge or pull request uses it. A kept object that native objects keep using may stay indefinitely.
- **A source object created later with the same name takes over the kept copy.** The copy is Strait's own, so this isn't adopting a native object (ADR 0002). Its description is written from the source, which clears the "deleted at the source" text, and it leaves the daily re-check, or the next pass would delete an object that has an origin again.
- **A race is accepted:** a person who adds the label to a native issue between Strait's check and its delete loses it. Replicas don't support direct changes.
- **No tombstone for a milestone.** Nothing resolves to one: GitHub doesn't autolink milestones, and GitLab's `%milestone` is neutralised (ADR 0007).

## `pending-delete` (amends ADR 0006)

- **A copy being deleted is `pending-delete`.** Its row is dropped only when the destination confirms the deletion: a success answer, or a `404` after the access check (ADR 0002).
- **Why:** a refused deletion whose row was already dropped would leave an object that reconciliation (ADR 0009) classifies as native and never touches again.
- **A stub is an update**, so it needs no new status. Until it is written, the copy is behind (ADR 0008).
- **A removal the destination refuses**, such as a comment that a credential's new account can't delete (ADR 0010): [ADR 0015](0015-rejected-objects.md). _Decided in [ADR 0015](0015-rejected-objects.md): the copy stays `pending-delete` with a rejection record, retried when something changes._

## Copies a fail-closed field no longer allows (ADR 0004)

- **Removed by the same rule per kind.** An issue's copy becomes a stub titled "Not available on this replica", since the issue isn't deleted. Other kinds are deleted. _Amended by [ADR 0015](0015-rejected-objects.md): if the destination refuses the removal, the repository goes to `halted` on that destination, as a failed visibility narrowing does (ADR 0009)._
- **When the field loosens again,** the issue's stub is rewritten from the source and keeps its number. Strait's comment copies come back as new copies, after any native comments posted in the meantime. Any other kind gets a new copy under the same origin (ADR 0004).
- **In H1 only a release's `draft` can tighten.** An issue's `confidential` arrives with GitLab as a source.

## References to a deleted issue (amends ADR 0007)

- **A stub on this destination:** a native reference to it (`#M`). It resolves on the replica and shows the stub's title. URLs to the issue are rewritten to the stub, as for any copied issue.
- **A "deleted" tombstone with no copy on this destination,** because the target's repository isn't replicated there: plain text `owner/repo#N`, with no link. A link to the source would answer `404`.
- **A moved issue:** unchanged. References resolve through the tombstone to its successor (ADR 0007).

## Amendments to earlier ADRs

- **ADR 0002, native objects.** A label or milestone deleted at the source is kept on a replica while a native issue or merge or pull request uses it. Strait takes it off its own copies only.
- **ADR 0004, fail-closed fields.** What removing a copy means is decided: a stub for an issue, a deletion for every other kind.
- **ADR 0004, back to draft.** The release's copy is deleted, with the asset bytes Strait stored for it.
- **ADR 0005, considered options.** Source deletions make the same choice as redaction: a stub, never a deletion of the issue.
- **ADR 0006, copy status.** `pending`, `written`, and now `pending-delete`.
- **ADR 0007, targets not copied.** "Deleted" leaves the list. A deleted issue renders as a reference to its stub, or as plain text when it has no copy on the destination.
- **ADR 0008, deletion bound.** Propagating a deletion means applying this ADR's rule within 24 hours: a stub, a deletion, or a kept label or milestone taken off Strait's copies.
- **ADR 0009, issue transfers.** A transferred issue's old copy and a deleted issue's copy are both stubs; they differ only in the body.
- **ADR 0009, resuming from `halted`.** A tombstone whose copy still exists is queued as a stub for an issue, as a deletion for any other kind.
- **ADR 0010, considered options.** Deleting a label on GitLab still strips it from every issue. A label deleted at the source is deleted on a replica only after the native check, which covers issues and merge or pull requests.

## Considered options

- **Deleting an issue's copy.** It destroys the native comments on it (ADR 0002), and references to it from other issues on the replica stop resolving. Neither forge reuses a deleted issue's number (GitLab's `InternalId` and Forgejo's `max_index` only increase), so the number stays a hole.
- **A stub for comments.** It leaves an empty shell that nothing refers to by number.
- **Deleting a label or milestone whatever uses it.** The destination strips it from native objects, and touches their history too: Forgejo deletes their past label timeline entries, and GitLab blanks the label in past events (code reading). That is editing native objects.
- **Keeping every label and milestone deleted at the source.** Strait would have to unset it from its copies anyway, and the replica would collect objects that nothing uses.
- **Dropping the copy row when the deletion is sent.** A refused deletion would turn into a native object.
- **A source link for a deleted issue with no copy.** It answers `404`.
- **A milestone tombstone.** Nothing resolves to a milestone.

## Horizon check

- **H2 (N-to-N, two-way):** kept open.
  - A stub carries its origin marker and resolves through its origin, so the loop guard never takes it for a new object. A change made to a stub is drift, never an edit that flows back, as for a redaction stub (ADR 0005).
  - `pending-delete` is per copy, so it holds for N destinations.
  - Which end may delete a two-way object is H2's own decision. Nothing here assumes the source is the only end that deletes: the rules apply to whichever end holds the copy.
- **H3 plugins:** kept open. The rules live in the engine. A connector only executes the update and delete items it is given (ADR 0011), and declares how it locks an issue.
- **H3 interconnection:** kept open. Nothing here assumes one source.
- **H3 point-in-time backups:** a stub keeps the number, not the content. A backup keeps what it captured before the deletion.

## Not covered

- **A removal the destination refuses:** [ADR 0015](0015-rejected-objects.md). _Decided in [ADR 0015](0015-rejected-objects.md)._
- **Where release asset bytes live on a GitLab replica:** [ADR 0014](0014-destination-rules.md). _Decided in [ADR 0014](0014-destination-rules.md): project uploads._
- **How the status output shows kept labels and milestones and pending deletions:** [ADR 0016](0016-observability.md). _Decided in [ADR 0016](0016-observability.md): informational conditions; a pending deletion past its bound is a missed bound._
- **A confidential issue tightening on a GitLab replica,** whose description versions keep the text readable (ADR 0005), and mapping confidential to confidential on a GitLab destination: after the milestone, with GitLab as a source.
