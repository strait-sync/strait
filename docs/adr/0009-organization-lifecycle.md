---
status: accepted
---

# Organization lifecycle: selection, visibility, and what replicas follow

Each destination has its own **selection**, rules that choose which of the source's repositories it replicates. A repository that newly matches joins by itself. A replica takes its source's visibility, mapped onto the destination and capped by the destination's **visibility ceiling**, which defaults to private. Narrowing always wins: a replica is never looser than its source, not even on its way out of sync. Replicas follow the source's renames, archiving, force pushes and ref deletions. When a source repository is deleted or transferred out of the organization, the replica is kept and goes to a new authority state, `orphaned`, which waits out GitHub's 90-day restore window, then narrows the replica to private and asks a person to decide. Strait never deletes a replica on its own. A repository a destination can't host is **not provisioned**, which is the absence of an authority state, not a new one. Replicas Strait creates run no CI and publish nothing.

## Selection

- **Per destination.** Each destination has its own rules: Codeberg takes only public FLOSS repositories (legal research note, private), a self-hosted GitLab can take everything.
- **Include rules and exclude rules,** matched on repository attributes: name glob, visibility, fork, archived, template, topics. They are evaluated on every sweep (ADR 0008). _Amended by [ADR 0017](0017-personal-namespaces.md): a source's repositories are those its namespace owns, an organization's or a user's; never repositories it only collaborates on._
- **`auto_join`, on by default.** A new source repository that matches is provisioned without being asked. With `auto_join: false`, it is reported and waits to be added. The milestone promises a whole organization, so the default follows it.
- **Default rules:** private, archived, empty and template repositories are included. Forks are excluded: a fork can't stay a fork on another forge, and forks of large upstreams are large. A fork that is included anyway becomes a plain repository, with `fork_of` reported as degraded.
- **Leaving the selection** (a config change, or a repository losing a matching attribute) puts the replica in `stopped` (ADR 0002). Matching again resumes it with drift correction.
- **Leaving never skips narrowing.** If a repository leaves because its visibility narrowed, the replica is narrowed first (Visibility, below), then stopped.
- **Selection is not a user extension.** Rules are data in the config and choose repositories. User extensions (H3) transform objects; they stay unbuilt.

## Visibility

### Mapping

A replica's visibility is the source's, mapped onto the destination, then lowered to the destination's ceiling if it is looser:

| Source (GitHub) | GitLab | Forgejo |
| --- | --- | --- |
| `public` | `public` | public |
| `internal` (enterprise members) | `private` | private |
| `private` | `private` | private |

- **GitHub `internal` never maps to GitLab `internal`.** GitLab `internal` means any signed-in user of the instance, a much wider audience than an enterprise's members (ADR 0004's fail-closed rule).
- **Order on each destination:** `private` < `internal` < `public` on GitLab, private < public on Forgejo. Lowering to the ceiling uses that order. _Amended by [ADR 0011](0011-connector-protocol.md): each destination's order comes from its probe._

### The ceiling

- **Per destination, `private` by default.** A ceiling of `public` is the explicit act the legal research note (private) asks for before anything is published.
- **Codeberg must state it.** Config validation refuses a Codeberg destination without an explicit `ceiling: public`. A built-in `public` would be the automatic widening the legal research forbids. Codeberg's default selection is public repositories only: its Terms of Use § 2 (1) 2 allow private repositories only for small FLOSS needs, and its FAQ caps private content at 100 MB.
- **Strait never widens past the ceiling.** A source that goes from private to public widens its replica only up to the ceiling. Beyond it nothing changes, and it is reported.

### Narrowing

- **A narrowing goes first.** When the source narrows (public to private), the replica is narrowed within one sweep cycle of detection, ahead of every other write to that destination (amends ADR 0008's priorities).
- **GitLab needs the Owner role.** Only Owner can change a project's visibility; a Maintainer's request is refused. ADR 0004 already asks for Owner, to keep issue numbers. _Amended by [ADR 0010](0010-running-strait.md): a Maintainer is accepted only under a `private` ceiling, where nothing needs narrowing._
- **An archived replica is unarchived, narrowed and archived again.** GitLab refuses visibility changes on an archived project.
- **If narrowing fails** (a missing role, an instance that restricts `private`), the repository goes to `halted`. Its replica is now looser than its source, and only a person can resolve it.
- **A destination that can't hold the narrower visibility** (Codeberg, where a repository that goes private also leaves the selection): Strait narrows anyway, because fail-closed wins over the destination's terms. The replica then goes to `stopped`, with the reason recorded, and the status output asks a person to decide: delete the replica, or keep it with the operator taking responsibility. Deleting by itself would destroy history that may be the only other copy.

## Repository events

The sweep (ADR 0008) reports each of these within one cycle.

- **Created:** provisioned if it matches the selection and `auto_join` is on (Provisioning, below). Otherwise reported.
- **Renamed:**
  - The replica's path and name are renamed on every destination, by id. Replicas are keyed by numeric id, never by path (prototype, private).
  - Signposting (the website field, GitLab's external issue tracker link) is updated to the new source URL. _Amended after [the milestone spec](../spec/README.md): the website field on Forgejo, the issue tracker link alone on GitLab, whose projects have no website field ([ADR 0002](0002-destinations-are-replicas.md#protecting-the-replicas-strait-creates))._
  - GitLab and Forgejo keep a permanent redirect from the old path for web, API and Git over HTTP. Forgejo's SSH doesn't follow it, so Forgejo SSH remotes break; the docs say so.
  - If the new path is taken on a destination (a native repository), the replica keeps its old path, `path` is reported as degraded, and it stays `replicating`. A config override can name another path.
  - Every object of the repository is re-rendered: its attribution header carries the source URL (ADR 0005). Re-renders below.
- **Archived:** pending writes are finished, then the replica is archived. **Unarchived:** the replica is unarchived first, then syncing resumes. The authority state stays `replicating` throughout; while the source is archived, nothing changes. Any change that reaches an archived source (a rename, a visibility change) unarchives the replica, writes, and archives it again. GitLab and Forgejo both refuse pushes and issue writes on an archived repository; GitLab also refuses renames. ADR 0002's warning against archiving (deleted Pages, dropped fork links) is about `stopped` replicas of any kind. Replicas Strait creates have forking, Pages and CI off (below), so they lose nothing.
- **Default branch changed:** the branch is pushed first, then made the replica's default. On GitLab, the protection moves with it (below).
- **Description and topics:** copied. `homepage` stays degraded, since signposting owns the field (ADR 0004). _Amended by [ADR 0014](0014-destination-rules.md#repository): not held, on GitLab because a project has no such field._
- **Deleted, or transferred out of the organization:** `orphaned` (below).
- **Transferred into the organization:** a creation, unless its id is one Strait knows, in which case it is a recovery from `orphaned`. _Amended by [ADR 0017](0017-personal-namespaces.md): an id another sync of the deployment knows is a handover on each destination both syncs share (same instance, same namespace), when the receiving sync's selection includes it, narrowing first under a stricter ceiling._

### Re-rendering a renamed repository

- **Through the gradual queue** (ADR 0006, ADR 0008), below source changes, within each destination's budget.
- **Header-only when the body hasn't drifted,** as for a changed login (ADR 0008). The source URL lives in the header Strait owns. Source links in bodies, rendered for targets that have no copy (ADR 0007), are render dependencies on the repository and need a full re-render.
- **Cost:** 2 requests per object per destination. On GitLab.com Free, about 1,500 spare requests an hour re-render about 750 objects an hour. A repository with 20,000 issues and comments takes about 27 hours.
- **No deadline.** GitHub redirects the old URLs in the meantime, so a stale header still leads to the right place.
- **If a repository is created at the old name before the queue drains,** GitHub's redirect ends and stale headers point to that repository. Only the organization can create one there, so a stale header leads to the organization's own repository, never to a stranger's. The sweep sees it within one cycle and reports it. The re-renders keep their place in the gradual queue.
- **Why not ADR 0008's attribution deadline:** that deadline guards against a stranger claiming a login, which can't happen here. It couldn't hold either: 20,000 objects at the shared 500 an hour take 40 hours, and a late bounded task is promoted above source changes, where it would compete with real Actor renames.

## Orphaned

A new authority state, per repository and destination: **the source repository is gone from the organization**, deleted or transferred out.

- **Entered** when the sweep confirms that a repository vanished (ADR 0008): a `301`, which GitHub points at `/repositories/<id>`, is followed: a different owner is a transfer out, the same owner is a rename (ADR 0008). Otherwise an access check, then a deletion. A deleted repository answers `404`, never `410`, by name, by id and in GraphQL, so only the access check tells it from lost access. If the redirect's target isn't readable, as when an organization App installation loses a private repository transferred to another account, the old path or its target answers `404`, and the repository is recorded as deleted or inaccessible, with no new location. The reason is recorded with the state, and the new location for a transfer. _Amended by [ADR 0017](0017-personal-namespaces.md): also entered by every replica of a sync whose source namespace is deleted, once its id is confirmed gone._
- **The replica is kept as it is.** Strait writes nothing more, except signposting, which says the source was deleted or moved, with the new location. Archiving the replica on entry is an opt-in per destination.
- **A 90-day window from detection, for both causes.** It matches GitHub's restore window for deleted repositories (unless the repository was part of a non-empty fork network). During the window, deletions inside the repository aren't propagated, since nothing is read. A restore brings them all back.
- **Recovery by itself during the window,** if a repository with the same id comes back into the organization: it returns to `replicating` and resumes from its cursors, or resyncs if a cursor is unusable (ADR 0008). GitHub keeps the id (measured): a restored repository and one transferred out and back keep their `id` and `node_id`, and so do their issues and comments. The cursors still hold. A restore moves only the repository's `updatedAt`. After a transfer back, edits made while the repository was out moved their objects' `updatedAt` and are caught by the cursors, and deletions are caught by ADR 0008's issue-count fast path or, failing that, by the reconciliation pass within 24 hours. Recovery points signposting back at the source URL. A repository that comes back under another name is handled as a rename (above). A repository that comes back with an unknown id is a creation, and its old replica stays `orphaned` until a person decides.
- **After the window: narrowed, then a person decides.** At the end of the window, Strait narrows the replica to private, a default a person can undo, and keeps asking. The status output asks for one of two commands: forget the repository and delete the replica, or keep it, which moves it to `stopped` (a person took it out of sync). Keeping it doesn't widen it again. The visibility the source last had is recorded, so a person can restore it by hand.
- **The limit of that default:** narrowing reduces who can read the text, but it doesn't delete it. A replica that was already private doesn't change at all. Until a person decides, third parties' text stays at rest on the destination, and the status output keeps saying so. If narrowing fails (a missing role), that is reported in the same place.
- **Why a decision after 90 days:** GitHub's terms (section D.3) and the legal research note (private) require third parties' text to follow deletions. Strait propagates an issue deletion within 24 hours (ADR 0008), so keeping every issue and comment of a deleted repository forever would contradict that. Keeping the replica is allowed, but as the operator's stated choice, and the docs say the responsibility is theirs. Strait never deletes it unasked, so the default it applies alone is the reversible one: narrowing.
- **Why a new state:** `stopped` means a person removed the repository from sync (ADR 0006 refused to reuse it for the same reason), `disconnected` is about Strait's access, and `missing` is about the replica, not the source.

## Git refs

- **Force pushes and ref deletions at the source** propagate to replicas, with the lease (ADR 0002).
- **Tags are pushed before releases are created** on destinations.
- **Each ref succeeds or fails on its own,** with no `--atomic`. A ref a destination still rejects (a protection someone added, a push rule) is reported, and the rest of the sync goes on (research note, private). _Amended by [ADR 0015](0015-rejected-objects.md#refused-refs-amends-adr-0009): the refusal is remembered, and the ref is pushed again, on its own, only when something changes or a day has passed._

### Kept tips

Two kinds, kept apart because they carry different risks:

- **Overwritten tips** (`refs/strait/overwritten/<ref>/<timestamp>`): what a drift correction overwrote on a replica (ADR 0002). Kept on the destination for **90 days by default**, per destination, `0` to turn off.
- **Rewritten tips** (`refs/strait/rewritten/<ref>/<timestamp>`): what a source force push or ref deletion replaced. **Opt-in per destination, off by default**; 90 days when on. A force push at the source is often how someone removes a leaked secret or personal data, and keeping the old tip would republish it. When off, nothing is kept anywhere: Strait's cache fetches with `--prune`, and Git's garbage collection drops the objects.
- **Neither shows in a forge's UI, and a plain `git clone` fetches neither,** but `git ls-remote` and `clone --mirror` see them on GitLab, and both forges count them toward the repository's size.
- **Pruning:** expired tips are deleted in the daily `ls-remote` pass (ADR 0008). Before a push would take a replica past the destination's size limit, the oldest kept tips are pruned first, and this is reported.
- **Purge by ref.** A person names a repository and a ref or commit. Strait deletes every matching `refs/strait/*` ref on destinations and in its cache, and records the purge in the sync log. This matches ADR 0002's purge by object. _[ADR 0010](0010-running-strait.md): it never touches `refs/strait/replica`._
- **A stated limit:** a purge deletes Strait's refs, not the objects. A destination keeps unreachable objects until its own garbage collection runs, and Strait can't trigger that on GitLab.com or Codeberg. The docs point to each forge's procedure for removing sensitive data.

## Repositories a destination can't host

- **Not provisioned:** no authority state exists yet for that repository and destination. The status output lists it as "not provisioned", with the reason, and the sweep re-checks it every cycle: a repository can shrink, and a destination can gain SHA-256. _Amended by [ADR 0016](0016-observability.md): the reason is kept in the sync state with its first-seen time; a path taken by a native repository is action needed, object format and size are degraded._
- **Reasons:**
  - an object format the destination can't host (SHA-256 on GitLab without its feature flag);
  - a size over the destination's repository limit (GitLab.com Free: 10 GiB including LFS). It is checked twice. Before fetching, against GitHub's repository `size`, which excludes LFS objects and so can underestimate. After fetching into Strait's cache and before any push, against the Git size plus the LFS objects reachable from the pushed refs. Their sizes are in the LFS pointer files, which Strait has to list anyway to copy the objects;
  - a path that is taken, or that collides (Paths, below);
  - _added by [ADR 0010](0010-running-strait.md):_ LFS objects, on a Forgejo destination without an LFS server, unless the destination has `lfs = false`;
  - _added by [ADR 0017](0017-personal-namespaces.md):_ a destination namespace that is full (`namespace_full`), such as Codeberg's 100 repositories per account or organization, found from the create outcome.
- **A replica that grows past the limit** stays `replicating`. Its Git refs fall behind, and this is reported. Issues and other objects keep syncing; a release waits for its tag. _Amended after [the milestone spec](../spec/README.md): one still provisioning stays in `provisioning` ([Provisioning](#provisioning))._
- **A release asset over a destination's file limit** (512 MB on Codeberg) is not copied and is reported as degraded. The rest of the release syncs. _Amended by [ADR 0014](0014-destination-rules.md): on GitLab the limit is 100 MiB, for project uploads._
- **Bigger first pushes** are cut into chunks under the destination's push limit (GitLab.com: 5 GiB) (research note, private).

## Paths

- **The destination connector derives a valid path** when the source name is invalid there, by a deterministic rule pinned by the conformance kit. Examples on GitLab: `.github` becomes `github`, runs of special characters collapse, reserved words (`blob`, `tree`, `raw`, `refs`, `new`...) get a suffix. On Forgejo: names ending in `.wiki`, `.rss`, `.atom` or `.git`. A derived path is reported as degraded. _Amended by [ADR 0011](0011-connector-protocol.md): the operation `derive_path`._
- **A derived path never takes a name another source repository has,** selected or not. `.github` can't become `github` next to a real `github`. If the rule can't avoid one, the repository is not provisioned until an override names its path. _Amended by [ADR 0017](0017-personal-namespaces.md): nor the name of a repository another sync selects into the same destination namespace. A clash before either is provisioned provisions neither (`path_clash`); a clash that appears later never moves an existing replica, and the newcomer waits (`path_taken`), until an override names a path._
- **A config override,** per repository and destination, always wins.
- **The chosen path is stored in the mapping and never recomputed.** Derivation runs only at provisioning and on a source rename, so a connector update can't move existing replicas.
- **A path already taken on the destination** (a native repository, or another replica) means the repository is not provisioned, and is reported. Strait never adopts a repository at that path. A replica Strait created and then lost track of is recovered by `strait reconcile --adopt` (ADR 0006), not by this rule.

## What Strait sets on the repositories it creates

On by default, each switchable per destination, like ADR 0002's protections:

- **Visibility:** created private, widened to its mapped and capped value as the last provisioning step. A half-built replica is never public.
  - **The Codeberg exception:** there, a replica whose final visibility is public is created public. Created private, a large repository would break Codeberg's 100 MB private allowance for the whole of its provisioning. Signposting is set before any content is pushed, so a visitor to a half-built replica sees where the source is. The exception is a per-destination setting, on by default for Codeberg. It never makes a replica looser than its final visibility.
- **GitLab branch protection:** GitLab protects every new project's default branch with force push off. Strait keeps the protection, so no human can push, and turns on `allow_force_push` so its own force pushes go through. When the default branch changes, the protection moves.
- **Forgejo branch protection:** none. A protected branch refuses every force push, Strait's included (ADR 0006).
- **Off on replicas:**
  - **CI.** GitLab runs `.gitlab-ci.yml` on every push Strait makes, on the customer's minutes and with the replica's CI variables. Forgejo Actions reads `.github/workflows` when `.forgejo/workflows` is absent (Forgejo v17.0.2, `modules/actions/workflows.go`, and its docs), so the source's GitHub workflows would run on the replica.
  - **Pages, packages, the container registry, the wiki.**
  - **Merge requests and pull requests,** so no native content collects there. Rollout step 2 turns them back on.
- **ADR 0002's protections** still apply: locked issues, forking off on GitLab, signposting.

## Provisioning

- **Order:**
  1. Create the repository (private, except on Codeberg, above), then its settings and protections, then signposting. _Amended by [ADR 0010](0010-running-strait.md): `refs/strait/replica` is pushed right after the repository is created._
  2. LFS objects, then refs, chunked if needed. _Amended by [ADR 0010](0010-running-strait.md): when the LFS allowance is spent, steps 3 to 6 go on, while refs, releases and the final widening wait._
  3. Labels, then milestones. _Amended by [ADR 0014](0014-destination-rules.md#an-issue-in-a-closed-milestone-amendment): on a destination that takes no issue in a closed milestone, such as GitLab before 19.8, one closed at the source is created open, and closed after step 4's issues._
  4. Issues in source-number order, so GitLab can take the same numbers and Forgejo comes as close as gaps allow. Each issue's comments follow it, then relations.
  5. Releases, once their tags exist.
  6. Attachments, as the objects embedding them are written.
  7. Visibility widened to its final value.
- **Within each destination's budget** (ADR 0008), resumable from pending rows (ADR 0006), so a copy cut off by the budget, a `429` or a restart continues without creating anything twice.
- **Cursors are taken before the first read,** so changes made at the source during provisioning are caught afterwards.
- **`replicating` once every step completes.** _Amended after [the milestone spec](../spec/README.md): step 2 completes once every ref landed. A ref held back for the destination's size limit, stopped at a commit too big to push, or refused by anything but a hook holds back the releases on it, the final widening and the end of provisioning, as one waiting on LFS objects does, while steps 3 to 6 go on. A ref a hook refused holds back neither the widening nor the end of provisioning ([ADR 0015](0015-rejected-objects.md#refused-refs-amends-adr-0009))._
- **REST only, on both destinations.** Forgejo's migration (`POST /repos/migrate`) is not used in the milestone (Considered options).

## Issue transfers inside the source organization

ADR 0004 records a moved issue as a tombstone that names its successor. On each destination:

- **The successor is created as a new object**, with its comments, through the normal path. On GitLab it asks for its source number.
- **The old copy becomes a stub:** closed, locked, its body replaced by a rendered pointer to the successor's copy. If the successor's repository isn't replicated on that destination, the pointer is the successor's source URL, fully qualified (ADR 0004). The pointer is a render dependency, so it is re-rendered when the successor's copy appears. _[ADR 0013](0013-source-deletions.md) stubs a deleted issue's copy the same way, with a different title and body._
- **Strait's copies of the old comments are deleted:** their origins are gone at the source. Native comments on the old copy stay (ADR 0002).
- **The same on both forges.** GitLab's native move was set aside (Considered options).

## Leaving `halted`, `missing` and `orphaned`

- **While `halted`, writes for that destination are dropped, not queued.** A queue would grow without bound. The source cursor keeps advancing, since it doesn't wait for destination writes (ADR 0008), and every copy whose recorded source fingerprint differs from its object's is behind.
- **Resuming from `halted`** is explicit. The status output shows the sync-log entry that halted the repository. On resume, Strait:
  1. re-reads the object that caused the halt and restores it, if ADR 0007's restore didn't happen;
  2. reconciles that repository on that destination: copies that are behind are queued from the sync state, tombstones whose copies still exist are queued as deletions, and the replica's keys are listed once to find what is missing or native. One explicit listing isn't the repeated export GitLab.com's terms ban (ADR 0006). _Amended after [ADR 0004](0004-canonical-model.md): copies a fail-closed field no longer allows are queued for removal too, as for a source deletion (ADR 0004)._ _Amended by [ADR 0013](0013-source-deletions.md): a tombstone's issue copy is queued as a stub, a copy of any other kind as a deletion._
  3. returns to `replicating`, with read before write as usual.
- **Resuming from `missing`** provisions a fresh replica: `provisioning`, with a new mapping, never onto a GitLab project pending deletion (replicas are keyed by id, so Strait can tell). Its objects get new ids, so objects in other repositories that reference them are re-rendered (ADR 0006's render dependencies).
- **Leaving `orphaned`:** above.
- **`stopped` comes back through the selection,** not through a command.
- **Command names** belong to [ADR 0010](0010-running-strait.md). This ADR fixes the transitions only. _Decided in [ADR 0010](0010-running-strait.md)._

## Amendments to earlier ADRs

- **ADR 0002, authority states.** A new state, `orphaned`: the source repository is gone from the organization. `stopped` is also entered when a repository leaves a destination's selection, or when a person keeps an orphaned replica.
- **ADR 0002, overwritten refs.** "How long `refs/strait/overwritten/*` are kept" is decided: 90 days by default on the destination. Both GitLab and Forgejo accept pushes to `refs/strait/*` (GitLab v19.6.3, Forgejo v17.0.2).
- **ADR 0002, "a blocked path on recreation".** The example is wrong: GitLab.com frees a deleted project's path at once (measured). The example becomes a path taken by a native repository.
- **ADR 0006, `halted`.** Writes for a halted destination are dropped, and resuming runs a reconciliation of that repository first.
- **ADR 0008, deletion bound.** A repository deletion is detected within the 24-hour bound, and its replicas go to `orphaned`; they aren't deleted.
- **ADR 0008, priorities.** A visibility narrowing on a destination comes before everything else, within one sweep cycle of detection.
- **ADR 0008, header-only re-renders.** The exception for a changed login also covers a renamed source repository.
- **ADR 0008, provisioning.** Cursors are taken before the first provisioning read.

## Considered options

- _Added after [the milestone spec](../spec/README.md)._ **Ending provisioning with refs missing:** the replica would open, and count as `replicating`, half-built. Waiting has a cost: a commit too big for any push keeps the replica at its creation visibility until a person raises the limit or takes the commit out of the branch.
- **Explicit repository lists:** every new repository would wait for a person, against the milestone's "whole organization".
- **A deterministic visibility "min" across forges:** visibility isn't ordered the same way on every forge; GitHub `internal` and GitLab `internal` are different audiences.
- **Deleting replicas when the source is deleted:** it destroys the backup and exit-plan use case, and spreads an accidental deletion.
- **Keeping an orphaned replica as it is, forever, unasked:** it keeps third parties' text public after the source deleted it. The default after the window narrows it instead. A private replica still holds the text, which is a stated limit.
- **Deleting an orphaned replica at the end of the window:** it can't be undone, and the replica may be the only copy left.
- **Reusing `stopped` for an orphaned replica:** it would mix "a person removed it" with "the source left".
- **Never archiving replicas:** an archived source would sit beside a writable replica, with `archived` degraded for no reason. Replicas Strait creates lose nothing to archiving.
- **Keeping rewritten tips by default:** it republishes what a force push meant to remove.
- **Keeping rewritten tips only in Strait's cache:** the secret moves to the self-hoster's disk, and pinning it there is the same republishing in a less visible place.
- **Refusing invalid names instead of deriving them:** almost every GitLab destination would fail its first run on `.github`.
- **GitLab's native issue move:** Strait can't choose the new iid, GitLab rewrites the description and notes through its own reference rewriter, and Forgejo would still need recreate-and-stub. Two paths, and less number parity.
- **Queuing writes while `halted`:** unbounded growth for a state that waits for a person.
- **Forgejo's migration as a provisioning bootstrap.** It keeps numbers and dates, sends no notifications, and takes seconds. But it hands the source token to the destination server (on Codeberg, a third party holding read access to private repositories); it needs a second provisioning path plus an adoption pass (comments matched by date and body, every issue locked, every body rewritten); bodies stay verbatim, with live mentions, until rewritten; authors are credited twice (ADR 0005); and imported labels and milestones clash with never adopting by name (ADR 0006). Later candidate: an opt-in for self-hosted Forgejo, where the token stays with one operator.

## Horizon check

- **H2 (N-to-N, two-way):** kept open.
  - Selection and the ceiling are per destination, so N destinations each carry their own.
  - `orphaned` describes a link whose source left. In two-way sync, the same state can say which end left, with no model change.
  - Stubs for transferred issues are rendered pointers, resolved through origins, so H2's loop guard never mistakes a stub for a new object.
- **H3 plugins:** kept open. Path derivation, the limits a destination declares (size, object format, asset size) and the features a replica turns off are per connector, so a plugin connector declares its own. _Amended by [ADR 0011](0011-connector-protocol.md): the visibility order joins them, declared in the probe._
- **H3 interconnection:** kept open. Nothing here assumes one source.
- **H3 point-in-time backups:** served. Overwritten tips, opt-in rewritten tips, and replicas kept after their source is gone are all on the backup side.

## Open questions and known risks

- **Codeberg removes replica-only spaces.** Its Terms of Use let it remove inactive "forks, migrations and testing repos" with no unique contributions, after a 90-day notice (§ 2 (1) 4), and organizations with no contributions of their own (§ 4 (2)). A replica-only organization is both. This collides with the advice to put replicas in a dedicated organization with no human members (below). Codeberg is therefore a destination **supported with caveats**:
  - **Self-hosted Forgejo and GitLab:** a dedicated organization with no human members. Nobody is auto-subscribed, and nobody but Strait can write.
  - **Codeberg:** an organization with real activity on Codeberg. Every member then gets one notification thread per issue at provisioning, a one-time cost per repository. For a large organization, ask Codeberg first.
  - **A docs page** lists both risks. A replica Codeberg removes lands in `missing`, which never reprovisions automatically.
- **GitLab's auto-subscription on new projects is unverified.** The prototype measured Forgejo only: every organization member watches each new repository and gets a thread per issue Strait creates.
- **Forgejo's `has_actions: false`** exists in its repository edit API (v17.0.2); whether it stops every workflow run is unverified.
- **GitLab's issue move**, if ever reconsidered: notes on the old issue are deleted only behind a feature flag that is off by default.

## Not covered

- Command names and shapes: [ADR 0010](0010-running-strait.md). _Decided in [ADR 0010](0010-running-strait.md)._
- How the status output presents decisions waiting for a person, kept tips, and repositories not provisioned: observability. _Decided in [ADR 0016](0016-observability.md)._
- Fields and objects a destination can't hold beyond those named here: the destination rules for objects with no equivalent.
- Members and roles on replicas: beyond the milestone (ADR 0002 documents the recommended roles).
