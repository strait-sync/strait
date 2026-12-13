# Sync state and sync log

The sync state is what Strait keeps so that a sync can continue. In the milestone it holds ids, numbers, fingerprints and Actors' logins, and no one's text [ADR 0006](../adr/0006-sync-state.md). The sync log is the append-only record of what Strait did beyond replicating the source, in its own file [ADR 0002](../adr/0002-destinations-are-replicas.md#sync-log) [ADR 0010](../adr/0010-running-strait.md#the-sync-log-in-its-own-file). How the engine uses both is in [`engine.md`](engine.md).

## Storage

- **ST-1.** The state sits behind an engine-internal store interface, outside the connector protocol, so it can change without a protocol version [ADR 0006](../adr/0006-sync-state.md#storage).
- **ST-2.** One SQLite file per deployment, `state.sqlite` in the data directory, in WAL mode so readers don't block the writer [ADR 0010](../adr/0010-running-strait.md#data-directory) [ADR 0016](../adr/0016-observability.md#reaching-the-state-amends-adr-0010).
- **ST-3.** One writer per deployment, held by an exclusive lock on the `lock` file. A second process that would write the same state refuses to start [ADR 0006](../adr/0006-sync-state.md#storage) [ADR 0010](../adr/0010-running-strait.md#data-directory).
- **ST-4.** The data directory is on a local filesystem; `config check` warns when it detects a network filesystem [ADR 0010](../adr/0010-running-strait.md#data-directory).
- **ST-5.** No base snapshots: no object's text is kept at rest, for one-way objects in H2 too [ADR 0006](../adr/0006-sync-state.md#base-snapshots-amends-adr-0004).

## What the state holds

- **ST-6. Objects,** one row per origin (forge instance, object kind, native key):
  - the source fingerprint, a hash of the canonical snapshot as last read with times truncated to seconds, and its detection time;
  - the source number for issues and milestones, indexed by (repository, number);
  - the Actor ids it credits (`author`, `assignees`, `closed_by`), indexed;
  - tombstone status: deleted, or moved with its successor's origin. A tombstone keeps only its origin, source number and successor, drops its Actor ids, and is kept indefinitely.

  [ADR 0006](../adr/0006-sync-state.md#objects) [ADR 0016](../adr/0016-observability.md#amendments-to-earlier-adrs)
- **ST-7. Copies,** one row per object and destination:
  - the destination's native key, unique on (forge instance, object kind, key), addressed like an origin;
  - the destination number: the number map;
  - the written fingerprint, a hash of the destination's response to the last write over the fields Strait writes, normalised by the destination connector, stored with the field mask it covers;
  - the rendering version and the render dependencies of the last write;
  - the source fingerprint the copy was written from;
  - a status: `pending`, `writing` (with a timestamp), `written` or `pending-delete`;
  - beside the status, a rejection record when the copy is rejected (ST-8).

  [ADR 0006](../adr/0006-sync-state.md#copies) [ADR 0012](../adr/0012-schema-and-model-evolution.md#values) [ADR 0008](../adr/0008-change-detection.md#amendments-to-earlier-adrs) [ADR 0013](../adr/0013-source-deletions.md#pending-delete-amends-adr-0006) [ADR 0015](../adr/0015-rejected-objects.md#crash-safety-amends-adr-0006)
- **ST-8.** A rejection record holds the outcome and its field name; the source fingerprint, rendering version, destination connector version, probe-result hash of its capability scope and hash of the destination's configuration section it was refused at; its first and last times. Never the forge's error message or the refused text [ADR 0015](../adr/0015-rejected-objects.md#the-rejection-record-amends-adr-0006).
- **ST-9.** Relations are rows keyed by (kind, from, to), with copies. Attachments are rows keyed by (forge instance, upload token), with copies in each destination's upload store and their referrers, computed from bodies at render time [ADR 0006](../adr/0006-sync-state.md#relations-and-attachments).
- **ST-10.** Render dependencies record object origins, repository origins, (repository, number) where no origin is known, and label and milestone membership [ADR 0006](../adr/0006-sync-state.md#render-dependencies) [ADR 0015](../adr/0015-rejected-objects.md#labels-and-milestones).
- **ST-11.** Actors: one row `{ instance, id, login, kind }` per Actor that a synced object credits, deleted when none does. The login is kept only to detect renames and ghostings [ADR 0006](../adr/0006-sync-state.md#actors).
- **ST-12.** Authority states, one per (repository, destination), each with its `since`. `orphaned` also records its reason (a deletion, a transfer out, or a deleted source namespace), the new location of a transfer, and the visibility the source last had; `halted` the sync-log entry that caused it [ADR 0006](../adr/0006-sync-state.md#authority-state) [ADR 0009](../adr/0009-organization-lifecycle.md#orphaned) [ADR 0016](../adr/0016-observability.md#where-a-conditions-since-comes-from).
- **ST-13.** Not-provisioned reasons per (repository, destination), with a first-seen time [ADR 0016](../adr/0016-observability.md#amendments-to-earlier-adrs).
- **ST-14.** Cursors, one per (source instance, scope, object kind), Actors included: an opaque, versioned string owned by the source connector (a connector that needs bytes encodes them, e.g. base64), holding positions only, never logins or text. The engine stores it and never reads it [ADR 0006](../adr/0006-sync-state.md#cursors).
- **ST-15.** Per Git ref Strait pushes: the value it last pushed, which the lease names; the intended value, recorded before each push; the source tip and when it was seen [ADR 0002](../adr/0002-destinations-are-replicas.md#detecting-drift) [ADR 0015](../adr/0015-rejected-objects.md#git-refs-amends-adr-0002) [ADR 0016](../adr/0016-observability.md#lag-and-backlog-amends-adr-0008).
- **ST-16.** Capability rows, one per (capability scope, capability): the current value, its source (`probe`, `outcome`, `config`), since when, and why as an enum, never forge text. Per scope, the hash of its last probe result; per instance, the scratch namespace's last proof [ADR 0016](../adr/0016-observability.md#capability-rows-amends-adr-0006-adr-0011-adr-0014).
- **ST-17.** Accounts: the account each credential resolved to at first use, and every account Strait has written as on each instance, which is what "Strait's account" means in adoption [ADR 0010](../adr/0010-running-strait.md#the-account-behind-a-credential).
- **ST-18.** Scheduling and liveness: the last completed sweep per sync; the start of the current run of failures per instance origin and per plugin; what each budget (ENG-1) spent in its current windows, the forge's latest figures still in force, a bucket held until a `Retry-After`, and the account each credential was last probed as, so consecutive `run --once` from cron share one window instead of each starting it full; next-due times for scheduled work, so `run --once` from cron still honours the bounds roughly [ADR 0016](../adr/0016-observability.md#amendments-to-earlier-adrs) [ADR 0010](../adr/0010-running-strait.md#process-model).
- **ST-19.** Jobs (`reconcile --adopt`, `resync`), so a daemon restart resumes them [ADR 0010](../adr/0010-running-strait.md#jobs).
- **ST-20.** The configuration keys the state knows: instance ids, destination keys and their namespace, sync keys and their source namespace, each namespace with its kind, configured login, numeric id and, on GitHub, node id (ENG-91) [ADR 0010](../adr/0010-running-strait.md#keys-the-state-knows).
- **ST-21.** A backup stamp, when the file is a backup taken at T or was declared restored to T; the live file never carries one [ADR 0010](../adr/0010-running-strait.md#backup-and-restore).
- **ST-22.** Redaction isn't built. What it will need is already there: Actor ids indexed on objects (ST-6), and Actor rows that can be reduced to their id [ADR 0005](../adr/0005-attribution-as-text.md#redaction) [ADR 0006](../adr/0006-sync-state.md#redactions).

## The sync log

- **ST-23.** Its own append-only file, `log.sqlite`, so a backup of the state can leave it out. Its entry is committed before the destination write and the sync state (ENG-86) [ADR 0010](../adr/0010-running-strait.md#the-sync-log-in-its-own-file).
- **ST-24.** An entry holds the time; the kind; the object's origin and its copy, or a capability scope or another condition scope instead; the fingerprints before and after; the overwritten content, if any; the actor, when the forge attributes the change [ADR 0006](../adr/0006-sync-state.md#sync-log) [ADR 0014](../adr/0014-destination-rules.md#capabilities-at-a-finer-scope-amends-adr-0004-adr-0006-adr-0011).
- **ST-25.** Entry kinds: correction (marked "after a crash" when it follows a `writing` flag), native object found, degraded, failed escape, halted, rejected, cleared, condition, gap, capability, ref purge, handover (ENG-90), and redaction, reserved [ADR 0006](../adr/0006-sync-state.md#sync-log) [ADR 0015](../adr/0015-rejected-objects.md#sync-log-amends-adr-0006) [ADR 0016](../adr/0016-observability.md#what-goes-in-it-amends-adr-0002-adr-0006) [ADR 0009](../adr/0009-organization-lifecycle.md#kept-tips). ADR 0009 records a purge by ref in the sync log without naming its kind; this spec names it `ref purge`, because kind names are part of the versioned control surface (`strait log --kind`) [ADR 0016](../adr/0016-observability.md#strait-log-amends-adr-0010) [ADR 0012](../adr/0012-schema-and-model-evolution.md#one-schema-three-versioned-surfaces).
- **ST-26.** `rejected` and `cleared` entries hold the outcome and its field name only. `condition` and `gap` entries hold no content. A rejection refused again with the same outcome logs nothing [ADR 0015](../adr/0015-rejected-objects.md#sync-log-amends-adr-0006) [ADR 0016](../adr/0016-observability.md#what-goes-in-it-amends-adr-0002-adr-0006).
- **ST-27.** Condition onsets, escalations and clearings of one kind on one destination in one pass are one entry, with the count and the repository ids. Informational conditions get no entries [ADR 0016](../adr/0016-observability.md#what-goes-in-it-amends-adr-0002-adr-0006).
- **ST-28.** Retention: 90 days for an entry, 30 days for overwritten content, both configurable [ADR 0002](../adr/0002-destinations-are-replicas.md#sync-log) [ADR 0005](../adr/0005-attribution-as-text.md#sync-log-purge-amends-adr-0002).
- **ST-29.** Purge by object (`strait log purge`): drops the overwritten content of every correction on the named objects, whoever wrote it, and deletes their rejection records and their `rejected` and `cleared` entries [ADR 0005](../adr/0005-attribution-as-text.md#sync-log-purge-amends-adr-0002) [ADR 0015](../adr/0015-rejected-objects.md#amendments-to-earlier-adrs) [ADR 0010](../adr/0010-running-strait.md#commands).
- **ST-30.** Losing `log.sqlite` loses the correction history and overwritten content; sync is unaffected [ADR 0010](../adr/0010-running-strait.md#the-sync-log-in-its-own-file).

## Backup, restore and adoption

- **ST-31.** `strait state backup <path>` copies `state.sqlite` through SQLite's online backup API, consistent while the daemon runs, and stamps the copy [ADR 0010](../adr/0010-running-strait.md#backup-and-restore).
- **ST-32.** `strait state restored <T>` stamps a state restored by other means. A stamped state writes nothing until `strait reconcile --adopt --since T` has run [ADR 0010](../adr/0010-running-strait.md#backup-and-restore).
- **ST-33.** `strait reconcile --adopt`, for a lost state, is explicit and reads each replica once. It adopts an object only if it carries an origin marker and one of Strait's accounts created it. Candidates come from marker search (GitLab full-text issue search and notes search; Forgejo's issue indexer) and each is fetched and its marker checked exactly. Labels and milestones are never adopted by name. Adopted objects take their fingerprints from that read, and their unknown rendering version sends them through the gradual queue [ADR 0006](../adr/0006-sync-state.md#lost-state-strait-reconcile---adopt).
- **ST-34.** `--since T` finds only what Strait did on each destination after T, by the listings ADR 0010 sets per kind and forge: repositories by `refs/strait/replica` plus GitLab's `creator_id` or Forgejo's `create_repo` activity entry; issues, comments and releases by origin marker; labels and milestones by exact fields matching a source object with no copy, a milestone created after T. A Forgejo repository with no `create_repo` entry is reported for a person to confirm, never adopted on the marker alone [ADR 0010](../adr/0010-running-strait.md#what-reconcile---adopt---since-t-does).
- **ST-35.** For each copy edited after T, `--since T` re-reads the source and renders it: a match refreshes the written fingerprint; a mismatch queues the copy as behind and logs the overwritten content as a possible correction [ADR 0010](../adr/0010-running-strait.md#what-reconcile---adopt---since-t-does).
- **ST-36.** An unmarked replica left by a crash between creating a repository and pushing its marker, combined with a restore from before it, is reported for a person to resolve [ADR 0010](../adr/0010-running-strait.md#what-reconcile---adopt---since-t-does).

## Acceptance

Run against the fake-forge example connector, with a fake clock. Fixtures plant a unique sentinel string in every title, body, comment, label name and refused value.

- **ST-A1** (ST-1 to ST-4). A second `strait run` on the same data directory refuses to start; `strait status` reads the state while the daemon writes; `config check` warns on an NFS-mounted data directory.
- **ST-A2** (ST-5 to ST-11, ST-22). After provisioning and a day of changes on a fixture organization, no sentinel appears anywhere in `state.sqlite`, and every object crediting an Actor is found through the Actor-id index without reading a body.
- **ST-A3** (ST-12, ST-13, ST-16, ST-18). After a daemon restart, every condition keeps its `since`, an escalated condition stays escalated, and a downgraded capability stays downgraded.
- **ST-A4** (ST-14). A cursor blob round-trips byte for byte through the store, and an object read after a crash at any point is read again rather than skipped.
- **ST-A5** (ST-15). A push whose lease fails while the destination ref holds the recorded intended value is recorded as Strait's own write, with no log entry.
- **ST-A6** (ST-17, ST-20). A credential that resolves to another account stops `run` until `credential accept`; `config check` refuses renaming a known instance, destination or sync key and accepts a changed base URL.
- **ST-A7** (ST-19). A daemon killed during a `reconcile --adopt` job resumes it on restart.
- **ST-A8** (ST-23 to ST-30). A log entry exists for every correction the destination shows, even after a crash between the two; no `rejected`, `cleared`, `condition` or `gap` entry contains a sentinel; 500 repositories going `disconnected` in one pass write one entry; with a fake clock, overwritten content is gone after 30 days and the entry after 90; a purge by object removes its overwritten content and rejection entries; deleting `log.sqlite` leaves sync running.
- **ST-A9** (ST-21, ST-31, ST-32, ST-35). A backup taken while the daemon writes opens consistent and stamped. Restored, it writes nothing until `reconcile --adopt --since T`; after that, nothing is duplicated, and Strait's own edits after T are not logged as drift when they match the current render.
- **ST-A10** (ST-33, ST-34, ST-36). With `state.sqlite` deleted, `reconcile --adopt` restores the mapping with no duplicate; an issue a native account created with a copied marker is not adopted; a label is never adopted by name; a Forgejo repository without its `create_repo` entry is reported, not adopted; an unmarked replica blocking its own path is reported.
- **ST-A11** (ST-12, ST-20, ST-25). The state records each namespace's kind, login and id; a login edit resolving to the recorded id is accepted under a known key, and one resolving to another id refused; a handover writes one `handover` entry and moves the mapping without a new copy row; an orphaned replica of a deleted namespace records that reason.
