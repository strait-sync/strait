---
status: accepted
---

# The sync state: ids and fingerprints, not text

Strait keeps a **sync state** so that a sync can continue: which object on each destination replicates which origin, what Strait last wrote there, and how far it has read each source. In H1 it holds ids, numbers, **fingerprints** and Actors' logins. The only text it holds is the content that corrections overwrote, kept in the sync log for 30 days (ADR 0002). A **base snapshot** is captured only when an object starts syncing two ways, so H2 keeps its three-way merge without H1 keeping everyone's text at rest (amends ADR 0004). The state lives behind an engine-internal store interface: one SQLite file per deployment in H1, with a single writer. Copies of an object are addressed like origins, so H2 can resolve any copy to its origin, and Strait recognises its own writes by their fingerprint: together, that is the loop guard. Every body Strait writes carries a hidden origin marker, so neither a crash nor a lost state creates duplicates. A write whose outcome Strait can't undo puts the repository in a new authority state, `halted` (amends ADR 0002).

## Storage

- **An engine-internal store interface.** It isn't part of the connector protocol (ADR 0001), so it can change without a protocol version.
- **H1: one SQLite file per deployment.** A self-hoster runs one binary and one file. Postgres can come behind the same interface, for a hosted offer.
- **One writer per deployment**, held by an exclusive lock. A second process on the same state refuses to start: two writers would both create the same objects. _Where the file lives, backups and the process model: [ADR 0010](0010-running-strait.md)._

## What the sync state holds

_Amended by [ADR 0016](0016-observability.md): it also holds the start of the current run of failures per instance origin and per plugin, the last completed sweep per sync, the reason a repository is not provisioned with its first-seen time, and capability rows (the current value per capability scope, its source, since when and why), each scope's probe-result hash, and each instance's last scratch proof._

### Objects

One row per origin (ADR 0004):

- **Source fingerprint:** a hash of the canonical snapshot as Strait last read it, times truncated to seconds. An unchanged fingerprint means there is nothing to write. _Amended by [ADR 0016](0016-observability.md): recorded with its detection time, from which lag is measured; each Git ref likewise records its source tip and when it was seen._
- **Source number** (issues, milestones), indexed by (repository, number) so references resolve to origins.
- **The Actor ids it holds:** `author`, `assignees`, `closed_by`, indexed, so a redaction or a rename finds every object that credits an Actor without scanning the source or reading bodies (ADR 0005).
- **Tombstone status:** deleted, or moved with its successor's origin (ADR 0004). A tombstone keeps only its origin, its source number and its successor, and drops its Actor ids. It is kept indefinitely, so references to a deleted or moved issue still resolve. _Amended after [the milestone spec](../spec/README.md): it keeps where its successor was found too, its repository's origin and full name and its number: a stub or a reference links there when the state holds nothing else of the successor ([ADR 0007](0007-rendering-text-on-replicas.md))._

### Copies

One row per object and destination:

- **The destination's native key**, unique on (forge instance, object kind, key), like an origin.
- **The destination number.** This is the number map. GitLab keeps the source number only when Strait's token has the Owner role (ADR 0004) and no native issue holds it (ADR 0002). Otherwise, and always on Forgejo, the destination assigns its own.
- **Written fingerprint:** a hash of the destination's response to Strait's last write, of the fields Strait writes, normalised by the destination connector. It is not a hash of the text Strait sent, because destinations change text: GitLab strips the quick-action lines it runs, and line endings can change. Read before write compares the destination object with it (ADR 0002). _Amended by [ADR 0012](0012-schema-and-model-evolution.md): stored with the field mask it covers; read before write compares only the fields in both the stored and the current mask._
- **Rendering version:** the version of Strait's rendering that produced what was last written. A new rendering rewrites objects gradually, below source changes, within the rate-limit budget (prototype input, private).
- **Render dependencies** (below).
- **Status:** `pending` or `written` (see Crash safety). _Amended by [ADR 0013](0013-source-deletions.md): or `pending-delete`, until the destination confirms a deletion; the row is dropped only then._ _Amended by [ADR 0015](0015-rejected-objects.md): or `writing`, while an update's result isn't recorded; a rejection record sits beside the status, and a copy that has one is rejected._
- **The source fingerprint it was written from**, so a copy whose recorded fingerprint differs from its object's is behind. _Added by [ADR 0008](0008-change-detection.md)._

Copies and origins are addressed the same way, by (forge instance, object kind, key). Which side leads is recorded in the authority state (ADR 0002), not in these tables.

### Relations and attachments

- **Relations** are rows keyed by (kind, from, to) (ADR 0004), with copies like any other object. _Amended after [the milestone spec](../spec/README.md): and by the sync that read them, since a sync's replicas show only what its own token can read. Another sync's token may see more, and a relation it read would name a private repository to people this one never could._
- **Attachments** are rows keyed by (forge instance, upload token) (ADR 0004), with copies in each destination's upload store, and their **referrers**: the ids of the objects whose bodies embed them, computed from the bodies at render time.

### Render dependencies

- **Each copy records the targets its last rendering used:** object origins, repository origins (for cross-repository references and paths), and (repository, number) when no origin is known, such as a PR in the first milestone or a number Strait hasn't seen yet.
- **A change to a target re-renders its referrers:** a target's copy appears, disappears or changes number; a repository's path on the destination changes; an issue appears at a recorded (repository, number). _Amended by [ADR 0015](0015-rejected-objects.md): a label or milestone copy appears, which re-writes the issues that use it._
- **Re-renders go through the gradual queue**, with rendering-version rewrites and Actor renames: below source changes, within the budget. _Amended by [ADR 0008](0008-change-detection.md): one gradual queue per destination; attribution re-renders carry a deadline._
- **A re-render re-reads the source object**, because no text is stored. [ADR 0008](0008-change-detection.md) budgets those reads. _Amended by [ADR 0008](0008-change-detection.md): a login change re-renders only the attribution header, with no source read, when the destination body hasn't drifted._

### Actors

- **One row per Actor that at least one synced object refers to:** `{ instance, id, login, kind }` (ADR 0004, 0005). A row that no synced object refers to any more is deleted. _Amended after [the milestone spec](../spec/README.md): it also keeps how often the login or the kind changed and when it last did, by which the copies that name the Actor as they were are found without a read ([ADR 0008](0008-change-detection.md)), and, for an account the source doesn't find, since when and how many of its objects couldn't be read to tell why, or when to check it again._
- **The login is kept to detect renames and ghostings.** A changed login tells Strait which objects to re-render; each of them is still re-read from the source (above). _Amended by [ADR 0008](0008-change-detection.md): a login change re-renders only the attribution header, with no source read, when the destination body hasn't drifted._
- **A redaction reduces the row to its id.** The shared ghost Actor is never redacted (ADR 0005).

### Authority state

One per repository and destination: ADR 0002's states, plus `halted` (below). _Amended by [ADR 0009](0009-organization-lifecycle.md): plus `orphaned`._ _Amended by [ADR 0016](0016-observability.md): each state records since when it holds._

### Redactions

The Actor id, plus the origins the redaction resolved to when it was made (ADR 0005). They stay covered after the person's content becomes `ghost` and no longer matches the id.

### Cursors

- **One per (source instance, scope, object kind)**, Actors included, for renames and ghostings. _Amended after [the milestone spec](../spec/README.md): but for detection's, of which each sync has its own over its source namespace. With one for every sync of a namespace, a sync whose reads all landed moved it past changes another sync still had to read, which only that sync's memory held: a failed read and a restart lost them. The cursors of a repository's issues and of the Actors stay shared: each advances once what it covers is in the sync state, which every sync reads._
- **An opaque, versioned blob owned by the source connector.** The engine stores it and never reads it. What goes in it is for [ADR 0008](0008-change-detection.md).
- **Positions only:** ETags, timestamps, counts, ids. Never logins or text, which only the engine can purge.
- **Advanced only after every object it covers has been applied**, so a crash replays instead of skipping, as GitLab's importer writes the last applied `updated_at` last. _Amended by [ADR 0008](0008-change-detection.md): applied means the object's source fingerprint is recorded in the sync state; destination writes no longer gate the cursor._

### Sync log

ADR 0002 left its storage and entries open.

- **Its own append-only table in the same store**, with its own retention. _Amended by [ADR 0010](0010-running-strait.md): its own file, `log.sqlite`, so state backups don't carry overwritten text; its entry is committed before the destination write and the sync state._
- **An entry holds:** the time; the kind (correction, native object found, degraded, redaction, failed escape, halted); the object's origin and its copy; the fingerprints before and after; the overwritten content, if any; the actor, when the forge attributes the change. _Amended by [ADR 0014](0014-destination-rules.md): an entry may name a capability scope instead of an object, for a capability set, downgraded or upgraded there._ _Amended by [ADR 0015](0015-rejected-objects.md): two more kinds, `rejected` and `cleared`, holding the outcome and its field name, never the refused text or the forge's error message._ _Amended by [ADR 0016](0016-observability.md): two more kinds, `condition` (a condition's onset, escalation or clearing) and `gap` (no completed sweep from T1 to T2), with no content._
- **Retention and purge** stay as ADR 0002 and ADR 0005 set them: 90 days for an entry, 30 days for overwritten content, purge by object.

## Base snapshots (amends ADR 0004)

ADR 0004 asked the sync state to keep the last synced snapshot of every object, as the base for H2's per-field three-way merge, and made that the condition for keeping the H2 door open.

- **H1 keeps no base snapshots.** No H1 feature reads them: drift is detected against fingerprints, and overwritten content goes to the sync log.
- **A merge needs a base only from the moment an object syncs two ways.** When a link becomes two-way, Strait first brings the replica to the source's state, and that state is the first base. From then on, H2's state holds the text of two-way objects, and only theirs.
- **Why:** a full snapshot keeps every title, body and comment at rest for as long as the object syncs. The legal research note (private) recommends ids, mappings and hashes only (GDPR art. 5(1)(c), 5(1)(e) and 25).
- **The cost:** every re-render re-reads the source object (rendering versions, Actor renames and ghostings, render dependencies). _Amended by [ADR 0008](0008-change-detection.md): except a login change on a destination body that hasn't drifted, which rewrites only the attribution header._
- **Never a base:** objects that sync one way, in H2 too, and redacted objects (ADR 0005).

## Crash safety

- **A pending row is written before every create.** It becomes `written`, with the destination's key and fingerprint, in the transaction that records the response.
- **On restart, a pending row is resolved by listing what Strait's account created** on that destination since the row was written: issues, comments, releases. The object whose origin marker matches completes the row. If none matches, Strait creates it again. _Amended after [the milestone spec](../spec/README.md): a repository gets its marker (ADR 0010) only after its row is completed. In an organization or a group, one without a marker that Strait's account created since the row, at the path the row names, and that holds no ref, completes it. In a personal namespace, one without a marker never does ([ADR 0017](0017-personal-namespaces.md)): it is reported, and a person deletes it._
- **Labels and milestones have no author** on GitLab or Forgejo. A pending label or milestone completes if an object with exactly the fields Strait sent now exists. _Amended after [the milestone spec](../spec/README.md): but for the space around its name or title, which GitLab takes off._ Completing Strait's own write isn't adoption: ADR 0002's rule against adopting is about objects people created.
- _Amended by [ADR 0015](0015-rejected-objects.md): a `writing` flag before every update, an intended value recorded before every ref push, and a pending row for every upload, completed by file name and size._

## Origin marker

- **Every body Strait writes carries the origin** of what it replicates (issues, comments, releases): the Strait-assigned instance id, the object kind and the native key. It sits in Strait's header block (ADR 0005) as an HTML comment, which neither destination displays.
- **Letters, digits and spaces only.** GitLab searches issue bodies by full text, and punctuation such as `:` breaks its queries. Native keys can hold anything (a GitLab release's tag name, such as `v1.2.0` or `release/x`), so the key is encoded in lowercase base32 without padding (RFC 4648).
- **Used for** resolving pending rows (on objects already listed) and for adoption (below).

## Lost state: `strait reconcile --adopt`

- **Explicit, never automatic.** It reads each replica once. One explicit read isn't the repeated export that GitLab.com's terms ban (ADR 0002, research note, private).
- **Adopts an object only if it carries a marker and Strait's account created it** on that destination. _Amended by [ADR 0010](0010-running-strait.md): "Strait's account" is any account the state has recorded on that instance; `--since T` adopts only what Strait did after a restored backup's time._ Anyone can copy a marker into their own issue, but not as Strait. _Amended by [ADR 0017](0017-personal-namespaces.md): in a namespace Strait's account owns, the owner and Strait are the same author, so adoption there rests on the origin marker and on `refs/strait/replica`; a repository without the repository marker is reported for a person to confirm, never adopted._
- **Marker search narrows the candidates** (GitLab: full-text issue search and basic notes search; Forgejo: the issue indexer, which is asynchronous and returns issues, not comments). Every candidate is fetched and its marker checked exactly.
- **Never adopts a label or milestone by name.** They are recreated, or reported when the name is taken (ADR 0002). _Amended by [ADR 0010](0010-running-strait.md): after a restore, `--since T` completes a label or milestone whose fields exactly match a source object with no copy in the state, as for pending ones (Crash safety); a milestone must also be created after T._
- **Adopted objects** take their fingerprints from that read, and their rendering version is unknown, so the gradual queue re-renders them.

## Halted (amends ADR 0002)

- **A new authority state, per repository and destination:** Strait stopped writing because a write had an outcome it can't undo. The first cause is a failed quick-action escape on GitLab (ADR 0007): `/move` or `/clone` can't be reversed.
- **Still a replica**, with the source authoritative. Strait neither writes nor corrects until a person checks the replica and resumes explicitly, as `missing` waits for confirmation. The one exception is the restore that follows a failed escape, made after the repository is halted (ADR 0007). _Amended by [ADR 0009](0009-organization-lifecycle.md): writes for a halted destination are dropped, not queued, and resuming first reconciles that repository on that destination._ _Amended after [ADR 0009](0009-organization-lifecycle.md#narrowing): a narrowing is a second exception. A source that goes private narrows a halted replica as any other, since waiting for a person would leave what the source made private open, and a change of visibility can neither run a command nor undo what one did. The replica stays `halted`, and isn't widened again before it is resumed. A narrowing the destination refuses waits for a person, as in ADR 0009, and isn't asked for again before the source narrows anew._
- **Recorded in the sync log** and surfaced by the status output.
- **Why not reuse a state:** `stopped` means a person removed the repository from sync, and `disconnected` recovers by itself.

## Considered options

- **Full base snapshots from H1** (ADR 0004 as written): everyone's text at rest for a merge H1 never runs.
- **Postgres required:** a second service on a homelab, for one writer.
- **Files or a Git branch:** no transaction to tie a copy row to its cursor.
- **Cursors typed by the engine:** the engine would know every forge's change-detection scheme, and plugins couldn't keep their own.
- **Actors inside cursors:** a redaction couldn't reach the login.
- **Fingerprint of the text sent:** every destination that normalises text would look drifted.
- **No markers:** a lost state would mean refusing to run against a non-empty replica, or duplicating everything.
- **Marker search for crash recovery:** Forgejo indexes asynchronously, so a just-created issue can be missed. Listing by creator and time is exact.
- **Reusing `stopped` for a failed escape:** it mixes "a person removed it" with "Strait refused to go on".
- **Protecting synced branches on Forgejo by default.** A protected branch refuses every force push and deletion before the push allowlist is consulted (Forgejo v17, `routers/private/hook_pre_receive.go`). Mirroring either would take lift, push, restore, with a window in which humans can push. The push lease and `refs/strait/overwritten/*` already catch that drift and keep the overwritten tip (ADR 0002). Later candidate: opt-in protection of the default branch only.

## Horizon check

- **H2 (N-to-N, two-way):** kept open, **by amending ADR 0004.** ADR 0004 made keeping base snapshots from H1 the condition for H2. This ADR replaces it: a base is captured when an object starts syncing two ways, after Strait brings the replica to the source's state, and H2's state holds the text of two-way objects. What else serves H2:
  - **Loop guard:** a copy resolves to its origin, so an object read back from a replica is never taken for a new one; a change that matches the written fingerprint is Strait's own write.
  - The number map is per copy, so it holds for N destinations.
  - Redacted objects stay out of merge (ADR 0005).
- **H3 plugins:** kept open. A plugin keeps its own cursor as an opaque blob, and the store interface never enters the protocol.
- **H3 interconnection:** kept open. Origins and copies are keyed on Strait-assigned instance ids, and the tables don't assume one source: the authority state says which side leads.
- **H3 ForgeFed:** kept open. An origin on a ForgeFed instance is a row like any other.
- **H3 point-in-time backups:** not affected. The state holds no content, so a backup is an export of its own.

## Not covered

- **What a cursor holds, detecting Actor changes, budgeting re-reads, the opportunistic comment re-read:** [ADR 0008](0008-change-detection.md).
- **Resuming from `halted`; filling the mapping after a `/repos/migrate` bootstrap:** [ADR 0009](0009-organization-lifecycle.md). _Decided in [ADR 0009](0009-organization-lifecycle.md): the resume transition; the bootstrap isn't used in the milestone._
- **Where the file lives, the process model, backing up the state:** [ADR 0010](0010-running-strait.md). _Decided in [ADR 0010](0010-running-strait.md)._
- **How cursors cross the connector protocol:** [ADR 0011](0011-connector-protocol.md). _Decided in [ADR 0011](0011-connector-protocol.md): as opaque blobs in `list`, `detect` and `actors` results, passed back as arguments._
- **Rendering text on replicas:** ADR 0007.
- **Objects a destination rejects, and partial failures beyond a pending row:** still unspecified. _Decided in [ADR 0015](0015-rejected-objects.md)._
