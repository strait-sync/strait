---
status: accepted
---

# Rejected objects: set aside per copy, retried when something changes, never a stopped repository

When a destination refuses to write one object, Strait sets that copy aside and goes on with the rest of the batch, the repository and the destination. A rejection never changes an authority state by itself. The one exception is a fail-closed restriction the replica can't take on: that copy is removed by ADR 0013's rule for its kind, and if the removal is refused too, the repository goes to `halted`, as a failed visibility narrowing does (ADR 0009). The engine sorts every outcome into a fixed class. Transient failures pause the instance origin, not the object. A **rejected** copy carries a rejection record, and the write queue skips it until the source object, Strait's rendering, the destination's capabilities or its configuration change, or a person asks. Objects that depend on a rejected one wait for it, or are written without it, and never multiply the rejection. A per-item `writing` flag and an intended value per Git ref close the gaps that pending rows leave after a crash or a timeout.

## Outcome classes

The engine sorts each outcome into one class, from a fixed table. A connector reports outcomes (ADR 0011); it never chooses what the engine does with them.

| Class | Outcomes | What waits | Until |
|---|---|---|---|
| **Transient** | `unavailable` (new, below), `rate_limited` | the instance origin | the backoff ends |
| **Rejected** | `validation`; `refused` while the probe reports the role present; `path_taken` on an object (a label name a native label holds); `protocol_error`; `incomplete` on a destination read; _added by [A `500` on a write](#a-500-on-a-write-amendment):_ `failed_alone` | that copy on that destination | a retry trigger (below) |
| **Capability** | `refused` for a role the account lacks | the capability, for its scope (ADR 0014) | the next probe |
| **Repository** | `no_access` or `not_found` on the parent repository after the access check (ADR 0002: `disconnected`, `missing`); `path_taken` on provisioning (ADR 0009: not provisioned); _added by [ADR 0017](0017-personal-namespaces.md#a-destination-namespace-that-is-full):_ `namespace_full` on provisioning (not provisioned) | that repository on that destination | the existing ADRs' transitions |

- **`not_found` on the object itself,** with the parent repository readable, is a copy deleted on the destination: drift, recreated as ADR 0002 says. Not a rejection.
- **`protocol_error` and `incomplete` are rejections reported as bugs.** They usually mean the connector, not the object, is wrong. A faulty connector can reject hundreds of items at once: each gets its own rejection record and its own `rejected` entry, and a new connector version retries them all (Retry triggers, below).
- **A failure after the write was sent** (a timeout, an `incomplete` re-read) leaves the item's `writing` flag set, so the retry goes through the crash path (Crash safety, below).
- **A failure of the batch choreography** (ADR 0011: the unarchive before a batch, the archive after it) fails every item in the batch. It is classed like any outcome, a `5xx` as transient and a refused unarchive as a missing role, and is not N rejections. It changes no authority state. _Amended by [A `500` on a write](#a-500-on-a-write-amendment): one that fails alone waits for the next cycle too, and the instance doesn't back off._

### `unavailable` (amends ADR 0011)

- **A new outcome: the destination or source didn't answer usefully.** Every `5xx`, every timeout and every network error.
- **The engine assigns it**, because the engine makes every request (ADR 0011) and already handles `429` as standard HTTP. Like `protocol_error`, connectors never return it.
- **A connector may reclassify one `5xx` as `validation`,** only where the kit pins that the forge answers that status for a body it refuses.
- **A minor protocol version.** Protocol enums are closed and follow their surface's versioning (ADR 0012), and the handshake settles the minor. No connector on an older minor ever sends the value, since only the engine assigns it.

### A `500` on a write (amendment)

_Added after the conformance kit's first live runs, on Forgejo 17.0._ Above, every `5xx` is `unavailable`, and an object that causes one is told from an outage only at its third in a row. That pauses the whole instance three times for one object, and every replica on it waits.

- **A `500` can be about the object and not say so.** Forgejo 17.0 answers a bare one to a repository create past the namespace's limit, and, on PostgreSQL, to a milestone's title, a label's name or a label's description over 255 characters, which SQLite keeps whole. GitLab 19.6 answers one to a milestone title from about 2,700 letters.
- **So one read follows a `500` on a write,** whatever the object and whichever the forge, on the same instance, before any backoff. The connector names it with the write: a cheap one that is on its route list, such as `GET /user`.
  - **The read is answered:** the instance works, and the write's outcome is `failed_alone`. The instance doesn't back off. Any answer but a `5xx` or a `429` counts, a refusal included.
  - **It isn't:** `unavailable`, and the instance backs off, as before.
- **Only a `500`, and only on a write.** A `502`, a `503`, a `504`, a timeout and a network error speak of the instance, and are `unavailable` at once, with no read. So are a `500` that carries a `Retry-After`, and any `5xx` to a read.
- **`failed_alone` rejects the copy at the first,** and the rest of its batch is written. The record and the sync log keep it as `unavailable`: like the poison item below, it is tried again every 24 hours, since nothing else tells that the forge now takes it.
- **The cause is only probable,** and the log, `status` and the docs word it so. A forge can fail on one write for a reason that isn't the object's, and then answer a read.
- **A repository create that fails alone is `namespace_full`** ([ADR 0017](0017-personal-namespaces.md#a-destination-namespace-that-is-full)).
- **The object may exist all the same.** Its pending row stays, whatever the call that got the `500` then ended in, and is resolved before anything else is created in its place: a retry, or the stub of a rejected issue.
- **The stub of a rejected issue isn't given up at its first `failed_alone`,** but at its third, as for `unavailable`: the numbers after it would shift for good.
- **A write with no copy to set aside never halts its repository for it.** A narrowing, the removal of a release turned back into a draft, and the batch choreography wait for the next cycle, as after an `unavailable`.
- **An instance that answers reads and fails on every write is down all the same.** Once four different writes in a row got such a `500` on an origin, with none taken in between, the next different one is `unavailable` with no read, and so is every one after it: the origin backs off. A write it takes ends the count, which a restart forgets. A create taken for `namespace_full` isn't counted: the namespace is why, however many repositories wait for it. _What this costs:_ an instance that takes no write at all for a while, with five or more such objects tried again meanwhile, is taken for down too, until it takes one.
- **A connector may send such a write once more,** where its forge is known to fail on it in passing and can't make the object twice. Forgejo's release create is one: it can cross the row Forgejo writes for the tag just pushed, and PostgreSQL then refuses it. The second is `failed_alone` whatever refuses it, since the first may have made the object, but for a rate limit or no answer, which wait for the next cycle as ever.

## Transient failures

- **Backoff is per instance origin** (ADR 0011's origins), not per destination: two destinations on one Forgejo fail together, and so do a source and a destination on the same instance. _Amended by [ADR 0016](0016-observability.md): the start of the current run of failures is persisted in the sync state, so a restart doesn't reset the condition's escalation; the current delay stays in memory._
- **`Retry-After` is honoured when present.** Otherwise the backoff is exponential from 30 seconds, doubling to a 30-minute cap, with full jitter. A success resets it. Configurable per instance. _Amended after [the milestone spec](../spec/README.md): full jitter can draw a wait near zero, which would retry a rate limit blindly against ADR 0008. A `rate_limited` without `Retry-After` waits at least 60 seconds, as GitHub advises for its secondary limits, then the drawn backoff if longer._
- **A create that timed out or got a `5xx` may exist.** Before it is retried, its pending row is resolved exactly as after a crash (ADR 0006): Strait lists what its account created and completes the row on a matching origin marker. A blind retry would duplicate the object.
- **An unavailable source read doesn't advance the cursor,** since the cursor moves only on recorded results (ADR 0006, ADR 0008).
- **Poison item:** once the origin's backoff has reset, so other requests succeed, an item that gets `unavailable` on 3 consecutive attempts becomes rejected with outcome `unavailable`. One body can't pause a destination for ever. _Amended by [A `500` on a write](#a-500-on-a-write-amendment): one that gets a `500` which the forge answers a read right after is rejected at the first, and pauses nothing._
- **A long outage changes no authority state.** The repository stays `replicating`. `disconnected` stays about access (ADR 0002), and the backlog and lag show the outage (ADR 0008).

## Rejected copies

### The rejection record (amends ADR 0006)

- **A copy's status stays its write lifecycle** (`pending`, `writing`, `written`, `pending-delete`). A rejection is a record beside it on the copy row, because it can hit an update of a written copy, a create with no key, or a deletion that must stay `pending-delete` (ADR 0013).
- **The record holds:** the outcome and its field name; the source fingerprint it was refused at; the rendering version (ADR 0006); the destination connector's version; a hash of the probe result for its capability scope (ADR 0014); a hash of that destination's section of the configuration; the first and last times.
- **Never the forge's error message.** GitLab and others echo the refused title or body in validation errors, which would bring third parties' text into the state through the back door (ADR 0006).
- **A copy with a live rejection record is rejected,** whatever its status.

### Retry triggers

- **The write queue skips a rejected copy** while every key in its record still matches (amends ADR 0008). It is retried when:
  - the source fingerprint changes; _Amended after [the milestone spec](../spec/README.md): or the relations an issue's body shows do, which its fingerprint doesn't cover;_
  - the rendering version changes: a `validation` rejection is often caused by Strait's own render, and a fixed render ships in a new version that no other key detects;
  - the destination connector's version changes, for the same reason on the connector's side;
  - the probe result for its capability scope changes. A daily probe that finds the same capabilities retries nothing;
  - that destination's section of the configuration changes;
  - a person asks (`strait retry`, below).
- **A poison item retries on age as well,** every 24 hours by default, since nothing else would catch a fix on the forge's side.
- **A retry that succeeds deletes the record.** One that is refused again keeps it, with fresh keys.
- **Rejected copies count toward neither lag nor backlog** (ADR 0008). They wait for a trigger, not for budget.

### `strait retry` (amends ADR 0010)

- **`strait retry [<repo>] [--destination <d>] [--object <origin>]`** deletes the rejection records in scope, so those copies go back into the queue at the next drain. It reads nothing by itself. _Amended with [Refused refs](#refused-refs-amends-adr-0009): it has the refused refs in scope pushed again too, except under `--object`, which names no ref._
- **`strait resync` also clears the rejection records in its scope,** since it re-reads every object anyway.

### Removals the destination refuses (ADR 0013)

- **A refused deletion stays `pending-delete`** with a rejection record, retried on the same triggers. Its row is never dropped, so it never turns into a native object.

## Refused refs (amends ADR 0009)

_Added after [the milestone spec](../spec/README.md)._ ADR 0009 reports a ref the destination refuses and goes on with the others. It doesn't say what the next cycle does. Pushed with the others again, the ref is refused again, and where the hook sees the whole push, as Forgejo's `pre-receive` does, two such refs make every cycle push the replica's refs in halves to find them.

Refs aren't copies: they have no copy row, and Git answers their push, not a connector, so there is no outcome to class. They get a record of their own.

- **A ref that a destination's hook refuses,** for a protection or a push rule, is remembered. Its record holds the source value it was refused at (a commit, or "absent" for a deletion), a hash of that destination's section of the configuration, and the first and last times. Never the hook's message.
- **Only a hook's refusal is remembered.** Git names it (`hook declined`). Any other refusal, such as a push too big or a name another ref still holds, depends on what else the push carried or on the replica at that moment, and the ref is pushed again next cycle.
- **It is retried on triggers, not every cycle:**
  - its source value changes;
  - that destination's section of the configuration changes;
  - a person asks (`strait retry`), which keeps the record, so that the ref still goes apart;
  - 24 hours have passed since it was last refused, the age that retries a poison item (`rejected_retry_interval`). A protection lifted on the forge is a fix nothing else detects, since no probe reads protections.
- **The other keys of a rejection record don't apply.** Strait doesn't render a ref, and neither the connector's version nor a capability decides whether a hook takes it.
- **A retried ref goes in a push of its own,** whatever made it due, until one lands. The replica's other refs go in one push, which a ref known to be refused can no longer fail.
- **A push that lands deletes the record.** So does a source whose ref goes back to the value the replica holds. A ref refused again keeps its record, with fresh keys.
- **A remembered ref isn't pending work.** Like a rejected copy, it counts toward neither lag nor backlog, and it holds back neither the end of its replica's provisioning nor the replica's first archiving (ADR 0009). A later retry unarchives the replica and archives it again, as any batch does.
- **It writes no `rejected` entry.** A refused ref is a condition of its own ([ADR 0016](0016-observability.md)), whose start and end are its history.

## Dependents

- **Blocked is not rejected.** An object that waits for another (a comment for its issue, a release for its tag) has no rejection record of its own. It is queued again when its blocker is written, and reported once, under the blocker.

### Issues

- **Comments on an issue whose create was rejected are blocked by it.** So are comments on an issue whose copy is a rejection stub (below): a thread under an empty issue would mislead.
- **Numbers, per destination:**
  - **Forgejo, and GitLab without Owner:** the destination numbers issues in creation order, so a rejected create would shift every later number. ADR 0013's "Not available on this replica" stub is created in its place, before the next create in the batch, or the number is lost anyway.
  - **GitLab with Owner:** Strait sets `iid`, and GitLab gives a new issue the highest `iid` plus one, so a native issue never fills the gap (read from code, see Open questions). No stub: the gap stays, later issues keep their numbers, and a retry creates the issue at its own `iid`.
- **A rejection stub is a copy with a key.** Retrying it is ADR 0013's "when the field loosens again": the stub is rewritten from the source and keeps its number. Native references point at its number, so the retry re-renders nothing.
- **Retrying a GitLab gap needs Owner.** If Owner was lost since, the copy stays rejected. It is never created at the highest `iid` plus one.
- **A refused stub leaves no gap on Forgejo:** numbers shift, and ADR 0002's number map records them, as after a native issue took a number.

### Labels and milestones

- **An issue using a rejected label or milestone is written without it.** Blocking would let one label freeze hundreds of issues. This covers the GitLab milestone whose title an ancestor group's milestone already uses (ADR 0014): a `validation` rejection like any other. The ancestor's milestone is never used, which would adopt a native object (ADR 0002), and no disambiguated title is invented.
- **The loss is recorded once,** in the label's or milestone's rejection entry, never per issue, as ADR 0014 records a capability loss once rather than on every write.
- **An issue missing a rejected label isn't drift.** The field mask and written fingerprint cover what Strait wrote.
- **When the label or milestone copy appears, the issues that use it are written again** through the gradual queue (ADR 0008). Render dependencies (ADR 0006) extend from text targets to label and milestone membership.

### References, tags and attachments

- **A reference to a rejected object with no copy** (a comment, a release, a GitLab gap) is ADR 0007's "target not copied": a source link, re-rendered when the copy appears.
- **A release whose tag push was refused waits for its tag,** as ADR 0010 holds releases whose tags wait on the LFS allowance. The refused ref is reported, as ADR 0009 says.
- **An attachment or asset a destination refuses** (over a size limit) is already degraded per object (ADR 0007, ADR 0014). The body syncs with the source link.

## Fail-closed restrictions a destination refuses (amends ADR 0013)

- **A rejected write that would tighten a fail-closed field** is not set aside. The copy is removed by ADR 0013's rule for its kind: a stub for an issue, a deletion for every other kind.
- **If the removal is refused, the repository goes to `halted`** on that destination. A replica looser than its source is what only a person can resolve, as when narrowing a repository's visibility fails (ADR 0009).
- **In H1 only a release's `draft` tightens** (ADR 0013): the release's copy is deleted, or the repository is halted.

## Crash safety (amends ADR 0006)

Pending rows cover creates (ADR 0006), and an expected rendering is never drift (ADR 0010). Three gaps remain.

### Updates: the `writing` flag

- **Each batch item's copy is marked `writing`, with a timestamp,** in the transaction before its write. The flag clears in the transaction that records the result.
- **It covers a crash, and a write whose answer never came** (a timeout, a `5xx`).
- **On the next attempt, the destination is first compared with the new render,** through the connector's normalisation, since ADR 0006 fingerprints the response, not the text sent. A match is ADR 0010's expected rendering: the fingerprint is recorded and nothing is written. A false mismatch only logs a false drift, the safe direction.
- **Otherwise a `writing` copy's mismatch is corrected as drift,** its overwritten content logged as ADR 0002 says, with the entry marked "after a crash". It may be Strait's own unrecorded write when the source changed in the meantime, but it may also be a person's edit, and ADR 0002 never loses one without a trace. _Amended after [the milestone spec](../spec/README.md): a copy that still holds exactly what Strait last recorded there is neither: the write never landed, and is sent again with nothing logged, as for a ref that still holds the value last pushed._

### Git refs (amends ADR 0002)

- **Each ref Strait pushes records its intended value** (a commit, or "absent" for a deletion) in the transaction before the push. This covers the force pushes and ref deletions ADR 0009 propagates with the lease.
- **If the lease then fails and the destination ref holds the intended value,** the push was Strait's own: it is recorded, with no drift, no overwritten tip and no report. A ref already absent when its intended value is "absent" is the same. Commit ids are exact, so nothing is logged.
- **Any other value is drift,** corrected as ADR 0002 says.
- **Before pushing an overwritten tip,** Strait checks whether a `refs/strait/overwritten/<ref>/*` ref already points at that commit. A crash between the backup push and the force-update would otherwise leave a second backup under a new timestamp.

### Uploads (amends ADR 0006)

- **Every upload gets a pending row:** attachments and release assets. Uploads carry no origin marker, so a replay would upload again: an orphan GitLab project upload counted against storage, or a duplicate in a Forgejo attachment list.
- **On restart, the destination's uploads for that parent are listed:** GitLab's project uploads (the API ADR 0013 deletes by id with), Forgejo's issue, comment and release asset lists. The row completes on a match of file name and size, created after the pending row, on Strait's copy, and by Strait's account where the forge reports the uploader. With no match, Strait uploads again.
- **A release asset with the same name on Strait's release copy** completes the row if its size matches, and is replaced if it doesn't: the release is a replica, and its asset names are unique.
- **A GitLab release asset is two writes** (a project upload, then a release link, ADR 0014). The pending row covers the upload, and the link completes by its unique name.
- _Amended after [the milestone spec](../spec/README.md): GitLab's uploads listing says no upload's secret, which every link to it holds. An upload that landed with no link to it, an attachment's always, can't complete its row: it is deleted by its id and uploaded again, so that no duplicate stays. Before GitLab 17.2, which deletes none, it stays as an orphan. On both forges a row is completed as its file is uploaded again, not on its own: where the source has removed the file meanwhile, what landed stays in the replica._

## Sync log (amends ADR 0006)

- **Two new entry kinds: `rejected`,** when a copy becomes rejected, **and `cleared`,** when its record is deleted. A self-hoster asks afterwards what was refused and for how long, and the record alone forgets it once cleared.
- **An entry holds the outcome, its field name, the origin and the copy.** Never the refused text, and never the forge's error message (above).
- **A rejection refused again with the same outcome logs nothing,** including the poison item's daily retry. Only becoming rejected and clearing are logged.
- **A crash recovery on an update is a correction** marked "after a crash". One on a Git ref logs nothing.
- **A fail-closed removal ending in `halted`** keeps the `halted` entry kind (ADR 0006).

## Amendments to earlier ADRs

- **ADR 0002, push lease.** A failed lease whose destination ref holds the value Strait intended to push (or is absent, for a deletion) is Strait's own write, not drift. An overwritten tip already backed up under `refs/strait/overwritten/<ref>/*` isn't backed up again.
- **ADR 0005, purge by object.** It also deletes the object's rejection records and its `rejected` and `cleared` sync log entries.
- **ADR 0006, copy status.** `pending`, `writing`, `written`, `pending-delete`. A rejection record sits beside the status.
- **ADR 0006, crash safety.** The `writing` flag for updates, intended values for refs, pending rows for uploads.
- **ADR 0006, render dependencies.** A label or milestone copy appearing re-writes the issues that use it.
- **ADR 0006, sync log.** Two entry kinds, `rejected` and `cleared`, with no content.
- **ADR 0008, write queues.** A queue skips a rejected copy until a retry trigger. Rejected copies count toward neither lag nor backlog. Transient failures back off per instance origin, sources included.
- **ADR 0009, refused refs.** A ref a destination's hook refuses is remembered and retried on triggers, in a push of its own ([Refused refs](#refused-refs-amends-adr-0009)).
- **ADR 0010, commands.** `strait retry`. `strait resync` clears rejection records in its scope.
- **ADR 0010, the account behind a credential.** The open line on old copies the new account can't edit is closed with no separate path. A GitLab Maintainer can edit and delete other accounts' notes and releases and edit their issues, and Forgejo's Write is enough for comments, issues and releases (GitLab v19.6.3-ee, `lib/api/helpers/notes_helpers.rb`, `config/authz/roles/maintainer.yml`; Forgejo v17.0.3, `routers/api/v1/repo/issue_comment.go`, `routers/api/v1/permissions/req_edit_issue.go`). The new account is probed like any credential (ADR 0011), and a destination whose account is below the required role is refused: below Maintainer on GitLab (ADR 0010), below Write on the replicas on Forgejo. ADR 0010 states no Forgejo minimum, so this ADR sets it: Write is what locking an issue (ADR 0013) and editing or deleting comments, issues and releases need. _Amended after [the milestone spec](../spec/README.md): Write stays enough for issues, comments, releases and the lock, but not for repository operations. Creating a replica needs organization Owner or a team allowed to create repositories, its settings need Admin on it, and deleting it needs Owner ([ADR 0010](0010-running-strait.md#forgejo-destinations))._ The warning that the new account "may be unable to edit" the old one's comments is dropped. A `refused` on one object while the probe reports the role present is a per-object rejection; only a missing role is a capability downgrade.
- **ADR 0011, outcomes.** `unavailable`, assigned by the engine. A connector may reclassify a `5xx` the kit pins as `validation`. _Amended:_ and `failed_alone`, a `500` on a write whose instance answers the read after it.
- **ADR 0011, conformance kit.** It also pins: each forge's `5xx` answers that mean `validation`; _amended:_ the length past which a forge's database may fail on a text, with a `500` that a read right after tells is about the text; that GitLab accepts an explicit `iid` below the current highest and that a native issue never fills a gap; GitLab's project uploads listing, the version it appeared in and the role it needs.
- **ADR 0013, refused removals.** A refused deletion stays `pending-delete` with a rejection record. A refused fail-closed removal halts the repository.
- **ADR 0014, milestone title.** A title an ancestor group's milestone uses is a `validation` rejection; issues are written without the milestone.
- **ADR 0016, lag.** A ref a hook refused enters neither lag nor backlog while it waits for a retry trigger ([Refused refs](#refused-refs-amends-adr-0009)).

## Considered options

- **Stopping the repository's pass on one rejection,** as GitLab's importer does: one object's lag becomes the whole repository's.
- **A `rejected` status in place of a record:** it can't say both `pending-delete` and rejected, and a refused deletion would turn into a native object.
- **Retrying every rejection on a timer:** each cycle re-sends what the destination refused, against ADR 0008's budget. Only a poison item retries on age, since nothing else detects a forge-side fix.
- **Pushing a refused ref again every cycle,** in a push of its own: one push per refused ref, every five minutes for ever, each a failure in the forge's own logs. The person who lifts the protection can run `strait retry`, and otherwise waits a day at most.
- **Remembering every refused ref, whatever refused it:** a branch renamed from `a` to `a/b` can be refused once, only because the same push still held `a`. It would wait a day for nothing.
- **Connectors assigning `unavailable`:** the engine makes every request, and owns `429` already.
- **Pinning each `500` that is about its object,** as for `validation`: Forgejo's carries no word of its cause, and the same text is refused on one database and kept on another. The list would never be whole, and each case left out would pause an instance.
- **Matching the text of a `500`:** Forgejo gives it only to a site administrator, which Strait's account shouldn't be.
- **Backoff per destination:** two destinations on one instance would hammer it in turn.
- **`disconnected` for a long outage:** it mixes "the forge is down" with "Strait lost access".
- **Blocking issues on a rejected label or milestone:** one label could freeze hundreds of issues.
- **The ancestor group's milestone, or a disambiguated title,** for GitLab's collision: adopting a native object, or a synthetic value.
- **Logging the forge's error message:** forges echo the refused text.
- **Silent overwrite after a crash:** it loses a person's edit without a trace. **Accepting false drift after a crash:** a false report, and on refs a stray backup kept 90 days.
- **Accepting duplicate uploads:** storage counted against a 100 MiB-per-file destination, and visible duplicates on Forgejo.
- **`strait resync` for a person's retry:** a full source read, which waits for confirmation where repeated listings are forbidden (ADR 0008).
- **An update, stub, delete chain for fail-closed removals:** ADR 0013 already fixes one removal per kind.

## Horizon check

- **H2 (N-to-N, two-way):** kept open. Rejection records, `writing` flags and intended ref values are per copy, so they hold for N destinations and for whichever end holds a copy. A rejection on one end never changes authority, so it can't move ownership.
- **H3 plugins:** kept open. A plugin reports outcomes from the closed set and never decides retries; the engine's class table applies to every connector alike. `unavailable` is engine-assigned, so older plugins are unaffected.
- **H3 interconnection:** kept open. Backoff is per instance origin, shared across syncs.
- **H3 ForgeFed, point-in-time backups:** not affected.

## Open questions

- **GitLab's gap behaviour.** That a native issue never fills a gap is read from code (ADR 0013: `InternalId` only increases), not measured. That GitLab accepts an explicit `iid` below the current highest is a hypothesis, backed by nothing yet. The kit tests both on CE 19.6.3 and pins them.
- **GitLab's project uploads listing:** the version it appeared in and the role it needs are for the kit to pin.

## Not covered

- **How the status output shows rejected copies, blocked dependents and a destination unreachable for a long time:** [ADR 0016](0016-observability.md). None of them changes a state. _Decided in [ADR 0016](0016-observability.md)._
