# Git transport

The engine moves Git data itself with the `git` CLI, between a bare cache of each source repository and its replicas. ADR 0003 delegates the transport design to the spec: "The transport design itself (bare cache, `--force-with-lease`, LFS) belongs to the spec" [ADR 0003](../adr/0003-rust-for-engine-and-core-connectors.md#consequences). Details no ADR decides (no forge-native mirror, the fetch refspecs, never `refs/pull/*`, `--porcelain`, an empty replica, the chunking step, one LFS download per object) are decided here under that delegation and cite ADR 0003. The Git transport research note (private) is their background, not their authority. Everything else cites the ADR that decides it: leases, kept tips, LFS, provisioning.

## Tooling

- **GIT-1.** Git data moves through the `git` CLI, version 2.41 or later, and `git-lfs`, which the engine runs. No `gix` for pushes, no libgit2 [ADR 0003](../adr/0003-rust-for-engine-and-core-connectors.md#consequences) [ADR 0011](../adr/0011-connector-protocol.md#git-and-blobs).
- **GIT-2.** No forge-native mirror is used, on any side [ADR 0003](../adr/0003-rust-for-engine-and-core-connectors.md#consequences) (background: research note, private).
- **GIT-3.** A connector's `git_remote(repository, side)` returns the remote URL and a presentation scheme (basic auth with `x-access-token` on GitHub); the engine fills in the credential, only for the instance's Git origin. Tokens are never logged [ADR 0011](../adr/0011-connector-protocol.md#git-and-blobs) [ADR 0011](../adr/0011-connector-protocol.md#credentials) [ADR 0010](../adr/0010-running-strait.md#secrets).

## The cache

- **GIT-4.** One bare repository per source repository under `git/` in the data directory, relocatable with `git_cache_dir`, created with the source's object format. It also holds the repository's LFS objects [ADR 0010](../adr/0010-running-strait.md#data-directory) [ADR 0003](../adr/0003-rust-for-engine-and-core-connectors.md#consequences) (background: research note, private).
- **GIT-5.** A lost cache is refetched from the source; every LFS object is then downloaded again, against the LFS allowance (GIT-22) [ADR 0010](../adr/0010-running-strait.md#the-git-cache).

## Detecting and fetching

- **GIT-6.** A moved `pushedAt` in the sweep makes the engine run `git ls-remote` on that repository and diff it with the refs it pushed; only then does it fetch and push. Every repository also gets one `ls-remote` a day, as a safety net [ADR 0008](../adr/0008-change-detection.md#repositories-and-git-refs).
- **GIT-7.** Git over HTTPS is its own budget bucket and costs no REST points; Git stays under GitHub's recommended 15 Git reads a second, a window of 15 a second on GitHub's `git` bucket by default, so it holds even with Git commands in parallel [ADR 0008](../adr/0008-change-detection.md#budgets) [ADR 0008](../adr/0008-change-detection.md#budget-a-personal-access-token-500-repositories-5-minute-cycle).
- **GIT-8.** The fetch is `git fetch --prune --porcelain <source> '+refs/heads/*:refs/heads/*' '+refs/tags/*:refs/tags/*'`: branches and tags only, forced so tag updates are accepted. Never `clone --mirror`, and `refs/pull/*` is never fetched or pushed [ADR 0009](../adr/0009-organization-lifecycle.md#kept-tips) [ADR 0003](../adr/0003-rust-for-engine-and-core-connectors.md#consequences) (background: research note, private).

## Pushing

- **GIT-9.** Each changed ref is pushed with an explicit refspec and its own `--force-with-lease=<ref>:<value Strait last pushed>`; a ref the source deleted is pushed as a deletion under the same lease. `--porcelain`, never `--atomic`: each ref succeeds or fails on its own, a ref the destination still rejects (a protection, a push rule) is reported, and the rest of the sync goes on [ADR 0002](../adr/0002-destinations-are-replicas.md#detecting-drift) [ADR 0009](../adr/0009-organization-lifecycle.md#git-refs) [ADR 0003](../adr/0003-rust-for-engine-and-core-connectors.md#consequences) (background: research note, private).
- **GIT-32.** A replica's changed refs go in one push. A destination hook that sees the whole push, such as the `pre-receive` hook in which Forgejo enforces branch protection, refuses every ref in it when one ref fails, and Git reports each as `[remote rejected]`. So when more than one ref of a push comes back `[remote rejected]`, the engine pushes those refs again in two halves under the same leases, and splits again while a push gets more than one, down to single refs: a ref is reported refused only when a push gets that refusal with no other ref rejected by the remote, and every other ref lands. A ref its lease refuses (`[rejected]`, stale info) is not pushed again. A push with at most one ref rejected by the remote is the only one, so a run without refusals makes one push per replica (in chunks of at most 200 refs). Each refused ref is reported by name [ADR 0009](../adr/0009-organization-lifecycle.md#git-refs) [ADR 0016](../adr/0016-observability.md#content).
- **GIT-10.** Only refs Strait tracks are pushed. A ref that exists only on the destination is never touched [ADR 0002](../adr/0002-destinations-are-replicas.md#objects-created-on-a-replica).
- **GIT-11.** Force pushes and ref deletions at the source propagate to replicas, under the lease [ADR 0009](../adr/0009-organization-lifecycle.md#git-refs).
- **GIT-12.** Before each push, the ref's intended value (a commit, or "absent") is recorded. A failed lease whose destination ref holds the intended value, or is absent when the intended value is "absent", is Strait's own write: recorded, with no drift and no log entry [ADR 0015](../adr/0015-rejected-objects.md#git-refs-amends-adr-0002).
- **GIT-13.** Any other failed lease is drift. Strait pushes the destination's tip to `refs/strait/overwritten/<ref>/<timestamp>`, unless a `refs/strait/overwritten/<ref>/*` ref already points at that commit, then force-updates the ref to the source tip, and reports the correction. If a forge refuses pushes to `refs/strait/*`, the tip is kept in the cache instead [ADR 0002](../adr/0002-destinations-are-replicas.md#correcting-drift) [ADR 0015](../adr/0015-rejected-objects.md#git-refs-amends-adr-0002).
- **GIT-14.** Tags are pushed before releases are created; a release whose tag is refused or waiting waits with it [ADR 0009](../adr/0009-organization-lifecycle.md#git-refs) [ADR 0015](../adr/0015-rejected-objects.md#references-tags-and-attachments).
- **GIT-15.** A default-branch change pushes the branch before making it the default (ENG-62) [ADR 0009](../adr/0009-organization-lifecycle.md#repository-events).

## Kept tips and Strait's refs

- **GIT-16.** Overwritten tips are kept on the destination for 90 days by default, per destination, `0` to turn off [ADR 0009](../adr/0009-organization-lifecycle.md#kept-tips).
- **GIT-17.** Rewritten tips, `refs/strait/rewritten/<ref>/<timestamp>`, keep what a source force push or ref deletion replaced. Opt-in per destination, off by default, 90 days when on. When off, nothing is kept anywhere: the cache fetches with `--prune` and Git's garbage collection drops the objects [ADR 0009](../adr/0009-organization-lifecycle.md#kept-tips).
- **GIT-18.** Expired tips are deleted in the daily `ls-remote` pass. Before a push would take a replica past the destination's size limit, the oldest kept tips are pruned first, and this is reported [ADR 0009](../adr/0009-organization-lifecycle.md#kept-tips).
- **GIT-19.** `strait refs purge <repo> (--ref <ref> | --commit <sha>)` deletes every matching `refs/strait/*` ref on destinations and in the cache, never `refs/strait/replica`, and records a `ref purge` entry (ST-25). The destination keeps the unreachable objects until its own garbage collection, a stated limit [ADR 0009](../adr/0009-organization-lifecycle.md#kept-tips) [ADR 0010](../adr/0010-running-strait.md#commands).
- **GIT-20.** Right after creating a replica, before its settings and any other ref, the engine pushes `refs/strait/replica`: an empty orphan commit whose message is the repository's origin marker in ADR 0006's encoding (ENG-87) [ADR 0010](../adr/0010-running-strait.md#the-repository-marker).

## LFS

- **GIT-21.** LFS is on by default. Each repository's LFS objects are downloaded once into the cache and pushed to a destination before any ref that needs them, since GitLab rejects a push whose LFS objects aren't uploaded [ADR 0010](../adr/0010-running-strait.md#git-lfs) [ADR 0003](../adr/0003-rust-for-engine-and-core-connectors.md#consequences) (background: research note, private).
- **GIT-22.** Downloads are held to an LFS allowance per source namespace and billing month, 5 GiB by default, configurable. Strait counts it from the sizes in the pointer files, before downloading; where the credential can read the organization's billing usage, it also reads the actual figure and uses whichever leaves less [ADR 0010](../adr/0010-running-strait.md#git-lfs).
- **GIT-23.** When the allowance is spent, a repository whose new refs need LFS objects not yet copied keeps those refs, and the releases on their tags, waiting until the next month, reported. Its other objects keep syncing. Pointer-only refs are never pushed [ADR 0010](../adr/0010-running-strait.md#git-lfs).
- **GIT-24.** `lfs = false` on a destination copies no LFS objects, turns LFS off on its replicas and pushes pointers as plain files, a reported degradation. It is fixed when a replica is created; changing it takes a resync. A Forgejo destination without an LFS server doesn't provision a repository with LFS objects unless it has `lfs = false` [ADR 0010](../adr/0010-running-strait.md#git-lfs).

## Object format and size

- **GIT-25.** A replica is created with the source's object format, empty: no README, licence or `.gitignore`. A destination that can't host that format doesn't provision the repository; nothing is ever converted. Commit ids are then identical on every side [ADR 0009](../adr/0009-organization-lifecycle.md#repositories-a-destination-cant-host) [ADR 0004](../adr/0004-canonical-model.md#values) [ADR 0003](../adr/0003-rust-for-engine-and-core-connectors.md#consequences) (background: research note, private).
- **GIT-26.** Size is checked twice against the destination's repository limit: before fetching, against GitHub's repository `size`; after fetching and before any push, against the Git size plus the LFS objects reachable from the refs to push. Over the limit, the repository isn't provisioned. A replica that grows past it stays `replicating`, its refs fall behind, and this is reported [ADR 0009](../adr/0009-organization-lifecycle.md#repositories-a-destination-cant-host).
- **GIT-27.** A first push bigger than the destination's push limit (GitLab.com: 5 GiB) is cut into chunks: successive commits of a branch, pushed in turn, with a smaller step after a `pack exceeds maximum allowed size` refusal [ADR 0009](../adr/0009-organization-lifecycle.md#repositories-a-destination-cant-host) [ADR 0003](../adr/0003-rust-for-engine-and-core-connectors.md#consequences) (background: research note, private).

## Provisioning order

- **GIT-28.** A new replica is provisioned in this order, within each destination's budget and resumable from pending rows, after taking the source's cursors (`cursor_now`) so that changes made meanwhile are caught afterwards:
  1. the repository, created private, then `refs/strait/replica` (GIT-20), its settings and protections (ENG-67), then signposting;
  2. LFS objects, then refs, chunked if needed;
  3. labels, then milestones;
  4. issues in source-number order, each followed by its comments, then relations;
  5. releases, once their tags exist;
  6. attachments, as the objects embedding them are written;
  7. visibility widened to its final value.

  The replica becomes `replicating` once every step completes. Provisioning uses REST only; Forgejo's `POST /repos/migrate` is not used [ADR 0009](../adr/0009-organization-lifecycle.md#provisioning) [ADR 0010](../adr/0010-running-strait.md#the-repository-marker) [ADR 0011](../adr/0011-connector-protocol.md#operations).
- **GIT-29.** When the LFS allowance is spent during provisioning, steps 3 to 6 go on; refs, releases and the final widening wait, and the replica stays at its creation visibility and in `provisioning` until they land. Copies already written keep receiving source changes [ADR 0010](../adr/0010-running-strait.md#git-lfs).
- **GIT-30.** A replica is created private and widened last unless the destination's `protections.create_private` is `false`, its default on Codeberg (CLI-9, CLI-10). Then the replica is created at its final visibility, public when that is public, and signposting is set before any content is pushed. It never makes a replica looser than its final visibility [ADR 0009](../adr/0009-organization-lifecycle.md#what-strait-sets-on-the-repositories-it-creates).
- **GIT-31.** A ref waiting to be pushed counts in lag from the time its new tip was seen, except while it waits on the LFS allowance, which is its own condition [ADR 0016](../adr/0016-observability.md#lag-and-backlog-amends-adr-0008).

## Acceptance

Run against local bare repositories served over HTTP as the fake forge's Git side, with a fake clock.

- **GIT-A1** (GIT-1 to GIT-4, GIT-8). A source with branches, annotated and lightweight tags and 1,000 `refs/pull/*` refs: the cache and the replica hold exactly its branches and tags, the cache is bare and in the source's object format, and no process log line holds the token.
- **GIT-A2** (GIT-5). With the cache deleted, the next pass refetches it and the LFS bytes count against the allowance again.
- **GIT-A3** (GIT-6, GIT-7). A `pushedAt` move triggers one `ls-remote` and a fetch only when a ref differs; a ref changed without a `pushedAt` move is caught by the daily `ls-remote`; no Git request draws on the REST bucket.
- **GIT-A4** (GIT-9 to GIT-11, GIT-14, GIT-15, GIT-32). A force push, a branch deletion and a tag deletion at the source reach the replica; a destination-only branch is untouched; one ref refused by a hook is reported by name while the others land, whether the hook sees each ref (`update`) or the whole push (`pre-receive`), and a run with no refusal pushes once (GIT-32); a release is created only after its tag; a new default branch exists on the replica before it becomes the default.
- **GIT-A5** (GIT-12, GIT-13). A crash between a push and its recording leaves no drift entry on restart; a branch moved on the replica by someone else is backed up once under `refs/strait/overwritten/`, restored, and reported, and a crash between the backup and the force-update doesn't make a second backup.
- **GIT-A6** (GIT-16 to GIT-19). With a fake clock, overwritten tips are gone after 90 days and never kept with `0`; rewritten tips appear only when opted in; a push that would pass the size limit prunes the oldest kept tips first; `refs purge` removes matching refs on the replica and in the cache, leaves `refs/strait/replica`, and logs a `ref purge` entry.
- **GIT-A7** (GIT-20). Every replica's first ref is `refs/strait/replica`, an orphan commit whose message decodes to the repository's origin.
- **GIT-A8** (GIT-21 to GIT-24). LFS objects reach a destination before the ref that needs them; with an allowance smaller than a repository's LFS total, its refs and releases wait, other objects sync, and no pointer-only ref is pushed; `lfs = false` pushes pointers as plain files and logs a degradation; a Forgejo without an LFS server doesn't provision an LFS repository.
- **GIT-A9** (GIT-25 to GIT-27). A SHA-256 source on a destination without SHA-256 isn't provisioned; a repository over the size limit after adding its LFS objects isn't provisioned; a first push over a fake push limit lands in chunks.
- **GIT-A10** (GIT-28 to GIT-31). Provisioning a fixture repository writes in the order of GIT-28, and a source change made mid-provisioning reaches the replica afterwards; with the allowance spent, labels, issues and attachments land while refs, releases and widening wait in `provisioning`; on a Codeberg-like destination a public replica is created public with signposting before its first push; a waiting ref counts in lag except on the allowance.
