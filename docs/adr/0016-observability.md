---
status: accepted
---

# Observability: conditions in the status output, events in the sync log, no one's text in process logs

`strait status` shows **conditions**: facts that hold now and clear when their cause clears, each in one of three tiers (action needed, degraded, informational), and exits with the worst tier it shows, using the monitoring-plugin codes 0 to 3. Events (corrections, native objects found, per-object degradations) stay in the sync log, and the status output only counts them. A condition is derived from its cause's own record, never stored as its own row, and takes its start time from that record, so a restart neither forgets it nor resets its escalation. Only conditions that mean sync isn't happening escalate to action needed after 24 hours. `status` never takes the writer lock: without a daemon it reads the state read-only, and liveness is itself a condition, the same for the daemon and for cron. Every degraded or action-needed condition's onset, escalation and clearing is a sync-log entry, aggregated per kind, destination and pass, and read with `strait log`, which never prints overwritten content in a listing. Process logs carry ids, keys and container names, never anything a person wrote or anything that identifies a person, at any level. The milestone ships no metrics endpoint; when one comes, it is a free-edition feature.

## Conditions

- **A condition is a fact about a part of a deployment (the deployment itself, a sync, a destination, a repository on a destination, a credential, a forge instance or one of its origins, a capability scope, a connector, a job)** that holds now and clears when its cause clears. Each kind has a fixed tier (below).
- **The scopes are a closed list,** since `--json` names them: deployment, sync, destination, repository on a destination, credential, forge instance, instance origin, capability scope, connector, job. A new scope is a minor version of the control surface.
- **Derived, never stored as a row of its own.** The status output computes conditions from the sync state and, when a daemon runs, from its memory. There is no conditions table to keep in step with its causes, and nothing to acknowledge.
- **Events are not conditions.** Corrections, native objects found, per-object degradations, degraded spans and failed escapes happen once and live in the sync log. The status output prints a count per entry kind over the last 24 hours and points at `strait log`. A failed escape shows as the `halted` it causes.
- **`stopped`, not selected and `provisioning` are counts,** in each destination's summary line, not conditions.

## Tiers

- **Action needed:** nothing improves until a person acts.
- **Degraded:** Strait works around it, or it may clear by itself, and something is missing from a replica or not syncing meanwhile.
- **Informational:** expected, or stable by configuration or by the instance's nature. Hidden by default (`--all`). A condition that would sit at degraded for ever because of a setting or a forge's nature is informational, or a monitoring check stays at 1 and gets ignored.

| Condition | Scope | Tier | Escalates | Clears when |
| --- | --- | --- | --- | --- |
| `halted` (ADR 0006), with the sync-log entry that halted it | repository on a destination | action needed | | `strait resume` |
| `missing` (ADR 0002) | repository on a destination | action needed | | `strait resume` |
| `orphaned` past its 90-day window (ADR 0009) | repository on a destination | action needed | | `replica keep\|delete`, or the source returns |
| A replica its destination can't hold after narrowing (ADR 0009) | repository on a destination | action needed | | `replica keep\|delete` |
| Not provisioned: path taken by a native repository (ADR 0009), or an unmarked replica blocking its own path (ADR 0010); _added by ADR 0017:_ a path clash between two syncs, a path another sync's replica holds, a full namespace | repository on a destination | action needed | | the path is freed, a path override, or space in the namespace |
| _Added by ADR 0017:_ a namespace renamed or unresolved, waiting for the file to name its new login | sync, or destination | action needed | | the file names it, or the namespace resolves again |
| _Added by ADR 0017:_ a configured login that resolves to another namespace's id | sync, or destination | action needed | | the file names the recorded namespace again |
| A candidate replica `reconcile --adopt` reports for a person to confirm (ADR 0010) | repository on a destination | action needed | | confirmed or refused |
| A ref the destination rejects: a protection, a push rule (ADR 0009) | repository on a destination | action needed | | the push succeeds |
| A replica past the destination's size limit, its refs falling behind (ADR 0009) | repository on a destination | action needed | | the push succeeds |
| A credential expired | credential | action needed | | a credential that works |
| A credential resolving to another account, waiting for `credential accept` (ADR 0010) | credential | action needed | | `credential accept` |
| The configuration file rejected on reload (ADR 0010) | deployment | action needed | | a reload that passes |
| A stamped state waiting for `reconcile --adopt --since` (ADR 0010) | deployment | action needed | | the adopt completes |
| A connector refused at handshake (ADR 0011) | connector | action needed | | a handshake succeeds |
| An instance origin in backoff (ADR 0015), once it has lasted one cycle | instance origin, naming the sources and destinations it affects | degraded | yes | a request succeeds |
| `disconnected` (ADR 0002) | repository on a destination | degraded | yes | access returns |
| A plugin down, restarting with backoff (ADR 0011) | connector | degraded | yes | a handshake succeeds |
| Stale: no sweep completed within `stale_after` (below) | sync | degraded | yes | a sweep completes |
| A missed bound (ADR 0008, below) | sync or destination, per bound | degraded | yes | the oldest pending work is back within the bound |
| Rejected copies (ADR 0015), aggregated, with the dependents blocked behind them | destination, or repository on a destination | degraded | | the records clear |
| A capability downgraded by an outcome (ADR 0011, 0014) | capability scope | degraded | | the lift rule below |
| The scratch namespace's last proof failed (ADR 0011) | forge instance | degraded | | a proof succeeds |
| Not provisioned: object format, size, or no LFS server on a Forgejo destination (ADR 0009, 0010) | repository on a destination | degraded | | the reason clears (the sweep re-checks every cycle) |
| The LFS allowance spent, refs and releases waiting (ADR 0010) | sync (its source organization) | degraded | | the month renews, or the allowance is raised |
| A credential expiring within 30 days, configurable (ADR 0010) | credential | degraded | | a later expiry |
| `orphaned` within its window (ADR 0009) | repository on a destination | degraded | | the source returns, or the window ends (then action needed) |
| A job that failed (ADR 0010) | job | degraded | | a later job of the same kind and scope succeeds |
| A capability lower than full because the probe found it so, and the fallback techniques in use, with why | capability scope | informational | | the probe finds otherwise |
| Deletions not detected where the reconciliation pass can't run (ADR 0008) | sync | informational | | the instance allows keys-only listing |
| Rename re-renders in progress, and an old repository name taken before they finish (ADR 0009) | repository on a destination | informational | | the queue drains |
| Kept tips (ADR 0009) | repository on a destination | informational | | they expire or are purged |
| Labels and milestones kept for native objects (ADR 0013) | repository on a destination | informational | | no native object uses them |
| Deletions pending within their bound (ADR 0013) | destination | informational | | the destination confirms; past the bound, a missed bound |
| The LFS allowance above 80% | sync (its source organization) | informational | | the month renews |
| A replica capped by its ceiling below its source's visibility (ADR 0009) | repository on a destination | informational | | the source narrows, or the ceiling rises |
| A new repository waiting under `auto_join = false` (ADR 0009) | repository on a destination | informational | | it is added |
| A job running (ADR 0010) | job | informational | | it ends |

### Escalation

- **Only kinds that mean sync isn't happening escalate:** an instance in backoff, `disconnected`, a plugin down, stale, a missed bound. After 24 hours, configurable (`escalate_after`), they count as action needed. A stable degradation (not provisioned for size, a downgraded capability) doesn't get worse with time, and escalating it would only make a check alarm for ever.
- **An escalated condition keeps its kind** and shows both tiers: "degraded since 2026-12-10, action needed since 2026-12-11".

### Where a condition's "since" comes from

From its cause's own record, so a daemon restart neither forgets a condition nor resets its escalation:

- **An authority state:** the state row's `since` (amends ADR 0006).
- **Rejected copies:** the rejection record's first time (ADR 0015).
- **Not provisioned:** the reason record's first-seen time (amends ADR 0009).
- **A capability:** its row's `since` (Capability rows, below).
- **A credential:** its expiry date, or the time the probe found the new account.
- **An instance origin in backoff, a plugin down:** the time of the first consecutive failure, persisted in the sync state (amends ADR 0006, ADR 0015). Only the start is persisted; the backoff's current delay stays in memory.
- **Stale:** the sync's last completed sweep (amends ADR 0006).
- **A missed bound:** the age of its oldest pending work.
- **A job, a stamped state:** the job record, the stamp.

The sync log is never read to compute a condition. It is a separate file that backups may leave out (ADR 0010).

## `strait status`

### Reaching the state (amends ADR 0010)

- **`status` never takes the writer lock.** With a daemon, it asks over the socket. With none, or a socket that doesn't answer within a short timeout (a stale socket file), it opens `state.sqlite` read-only (WAL allows concurrent readers), shows what the state holds, marks what only a daemon knows (effective latency, source backlog, remaining budgets) as `unknown`, and says which mode it ran in. Taking the lock would block a cron `run --once` that starts meanwhile.
- **Monitoring agents run checks as their own user,** and `control.sock` (0600) and the data directory belong to Strait's user. No new feature: the docs show `sudo -u strait strait status` for a monitoring check.

### Liveness

- **Stale:** no sweep of a sync has completed within `stale_after`, a deployment setting, 3 cycles by default. A crashed daemon, a stuck scheduler and a forgotten cron job show the same way, from the state alone.
- **Cron deployments set `stale_after` above their cron interval.** The docs say so; with the default, an hourly `run --once` would be stale for ever.
- **The daemon logs the gap when it starts:** a stale condition can't log its own onset, since the daemon is what stopped and `status` writes nothing. On start, if the last completed sweep is older than `stale_after`, the daemon writes one `gap` entry: no sweep from T1 to T2.

### Layout

```
strait 0.1.0 · daemon running · last sweep 2m ago                                  DEGRADED
sync acme (github/acme) · 512 repos · source backlog 14 (oldest 3m)
  home (forgejo)   498 replicating · 3 provisioning · 1 halted · 10 not provisioned   lag 4m  backlog 120 (~6m)
  codeberg         402 replicating · 110 not selected                                  lag 2m  backlog 0

ACTION NEEDED
  home       acme/api  halted since 2026-12-10 14:02 +01:00 · failed escape (log 8812) → strait resume acme/api --destination home
DEGRADED
  home       rejected copies: 37 in 12 repos (validation 35, protocol_error 2), 9 dependents blocked → strait status --destination home --rejected
  codeberg.org  unreachable since 11:02 +01:00, backoff 8m · affects destination codeberg
EVENTS, LAST 24 H
  corrections 3 · native objects found 1 · degraded 12 → strait log --since 24h
```

- **One summary line per destination:** authority states as counts, lag, write backlog and effective latency (Lag and backlog, below). One per sync: the source backlog and its oldest item's age.
- **Conditions grouped by tier,** then destination and kind. A condition that hits many objects of one kind is one line, with a count and a breakdown. Each line names the command that resolves it, or the one that shows more.
- **The rejected-copies line counts the dependents blocked behind them,** since ADR 0015 reports a blocked object once, under its blocker.
- **A backoff line names the instance origin** and the sources and destinations it affects: backoff is per instance origin, not per destination (ADR 0015).
- **Informational conditions show with `--all`.**
- **Times print in local time with their offset.** `--json` uses RFC 3339 in UTC.

### Filters and drill-down

- **`strait status <repo>`:** every destination and every condition of one repository, addressed as in ADR 0010 (`id:<n>` included).
- **`--sync <s>`, `--destination <d>`,** and per-kind listings: `--rejected`, `--not-provisioned`, `--capabilities`, and the like.
- **Global conditions are in every filtered view:** stale, a rejected configuration file, and the conditions of the credentials, instance origins and connectors that the view's syncs and destinations use, not every credential in the deployment. A per-destination check still catches a dead daemon.

### Exit code

The worst tier in the view, global conditions included, using the monitoring-plugin codes, so Nagios, Icinga and their successors run `status` unchanged:

| Code | Meaning |
| --- | --- |
| 0 | OK: informational conditions at most |
| 1 | Degraded |
| 2 | Action needed, escalations included |
| 3 | Unknown: the state can't be read, a usage error, an internal error |

- **Usage errors exit 3, not clap's default 2,** which would read as action needed, as the monitoring-plugin guidelines ask.

### `--json`

- **The control messages (ADR 0010, ADR 0012) are the contract,** in the same JSON Schema source: every condition, unaggregated, with its kind, tier, escalated flag, scope, since and the record it derives from.
- **Condition kinds are an open enum** (ADR 0012). Every condition carries its tier, so a client that doesn't know a kind still computes the exit code and shows it.
- **A kind's tier may change in a minor version** of the control surface. It changes what monitoring sees, so it goes in the changelog.

## Lag and backlog (amends ADR 0008)

ADR 0008 named them; these are their definitions.

- **Source backlog, per sync:** flagged reads not yet done (repositories, listings, objects), with the age of the oldest. Held by the scheduler, so `unknown` without a daemon.
- **Write backlog, per destination:** copies behind and creates pending, split into ADR 0008's priority classes. It excludes rejected copies, dependents blocked behind them (ADR 0015), and repositories that are `halted`.
- **Lag since detection, per destination:** now minus the oldest detection time among copies behind in the source-change class. An object's detection time is when its current source fingerprint was recorded, a new column (amends ADR 0006). It measures the write side; the source backlog's oldest age, printed beside it, measures the detection side. Lag is named "since detection" wherever it is shown, so nobody reads it as end to end.
- **Git refs count too.** A ref waiting to be pushed is behind since its new tip was seen (`ls-remote`, or `pushedAt`), recorded per ref (amends ADR 0006). It enters lag, except when it waits on the LFS allowance, which is its own condition. _Amended by [ADR 0015](0015-rejected-objects.md#refused-refs-amends-adr-0009): nor does a ref a destination's hook refused, which waits for a retry trigger; it is a condition of its own too._
- **The gradual queue is out of lag** (re-renders aren't source changes a reader waits for) and shown as its own count.
- **Effective latency:** write backlog ÷ write throughput over the last 15 minutes, held in memory, `unknown` without a daemon. With zero throughput and a non-empty backlog it reads "stalled", never an infinite latency.
- **A missed bound** (ADR 0008) is a condition. It holds while the bound's oldest pending work is older than the bound: for source changes, the older of the source backlog's oldest item and the oldest copy behind in the source-change class, counted from detection; for scheduled work (the reconciliation pass, Actor checks, the relation probe, collection listings, deletion confirmations), the time since it fell due. Its start and end go to the sync log as condition entries.

## The sync log

### What goes in it (amends ADR 0002, ADR 0006)

- **Every degraded or action-needed condition's onset, escalation and clearing:** a `condition` entry with the kind, tier, scope and cause. Ninety days of history answer "how often was Codeberg unreachable last month?" with the same command as everything else, while process logs may not be kept at all.
- **Informational conditions get no entries.** Ninety days of jobs running, kept tips, re-renders in progress or a repository waiting under `auto_join = false` would be noise; process logs keep jobs at `info` (below).
- **One entry per kind, destination and pass.** Onsets of one kind on one destination found in the same pass are one entry, with the count and the repository ids; so are their escalations and clearings. A revoked token would otherwise write 500 `disconnected` entries, then 500 escalations a day later. The same holds for process-log lines (below).
- **Rejections don't log twice.** A rejected copy already has its `rejected` and `cleared` entries (ADR 0015); they are the rejected-copies condition's history.
- **An instance backoff becomes a condition only once it has lasted one cycle,** so a flapping instance doesn't fill the log. Shorter blips are in process logs only.
- **A `gap` entry** records a stretch with no completed sweep, written by the daemon when it starts (Liveness, above).
- **Capability entries** (ADR 0014) stay, as the history of the capability rows below.
- **Retention:** ADR 0002's 90 days, condition and gap entries included. They hold no one's text, so purge by object (ADR 0005) doesn't concern them.

### `strait log` (amends ADR 0010)

```
strait log [<repo>] [--sync <s>] [--destination <d>] [--kind <k>]… [--object <origin>]
           [--tier <t>] [--since <T>] [--until <T>] [--json] [--follow]
strait log show <entry-id>
```

- **A listing prints each entry's time, kind, scope or origin, copy, and a one-line summary.** Summaries hold kinds, numbers, origins and field names, never a title or any other text from the object.
- **Overwritten content is printed only by `log show <entry-id>`,** one entry at a time. A listing shows its size and fingerprint. It is other people's text (ADR 0002 keeps it 30 days for that reason), and a broad `strait log | grep` shouldn't put it on a terminal or into a pasted ticket. `--json` follows the same rule.
- **`log show` on content that expired or was purged says so,** and which.
- **`--follow` streams new entries** from the daemon over the socket, or polls `log.sqlite` read-only when no daemon runs.
- **Repositories are addressed as in ADR 0010,** `id:<n>` included.

## Capability rows (amends ADR 0006, ADR 0011, ADR 0014)

ADR 0014 records a capability being set, downgraded or upgraded only as a sync-log entry. The current value belongs in the sync state: a condition's "since" needs it, ADR 0015's retry trigger compares a scope's probe-result hash, and a downgrade forgotten at restart would be written, refused and downgraded again, with a fresh entry each time.

- **One row per (capability scope, capability):** the current value; its source (`probe`, `outcome`, `config`); since when; and why, as an enum, never forge text: for neutralisation, the technique in use and how it was proven or why it fell back (`render_endpoint`, `version_table`, `scratch`, `unproven_version`, `no_render_endpoint`); for an outcome downgrade, the outcome.
- **Per capability scope, the hash of its last probe result,** which ADR 0015's rejection records compare.
- **Per instance, the scratch namespace's last proof:** its time and result.
- **The lift rule:** a capability downgraded by an outcome is lifted only by a probe whose result hash differs from the one recorded with the downgrade, or by `strait retry` in its scope. ADR 0011's "until the next probe" alone would loop: a restart probes, finds the same result, writes, and is refused again.
- **The sync-log entries stay** as the rows' history.

## Process logs

### Content

- **What a line may carry:** ids, origins, configuration keys, numbers, durations, HTTP status codes, outcome classes, and the names of the organization's containers: repository full names, ref and tag names, organization and group names, instance base URLs.
- **What it never carries, at any level, `trace` included:** anything a person wrote or anything that identifies a person: titles, bodies, comments, label and milestone names, file names, logins, emails, and forge response bodies, which echo refused text (ADR 0015). Process logs reach journald, Docker and log shippers, where neither the sync log's retention nor a purge by object (ADR 0005) can follow.
- **URLs are logged without their query string.** Signed attachment URLs from `body_html` carry their token there (ADR 0008).
- **Requests are logged by route template, with ids as fields:** `GET /repos/{owner}/{repo}/issues/{number}`, `number=42`, never the concrete path. GitLab's upload paths carry a secret and a file name (`/uploads/<secret>/<filename>`).
- **Tokens are never logged** (ADR 0010).

### Levels

- **`error`:** an action-needed condition's onset, escalation and clearing; engine bugs (`protocol_error`). Aggregated as in the sync log: one line per kind, destination and pass, with the count and the repository ids.
- **`warn`:** a degraded condition's onset and clearing, aggregated the same way. Journald or Loki can alert on these without metrics. Informational conditions log nothing of their own.
- **`info`** (the default): start, stop and reload; a configuration rejected; jobs started and finished; one summary line per completed sweep per sync (duration, reads, writes by outcome class, rejections, remaining budget).
- **`debug`:** one line per request (route template, ids, status, cost, duration) and per batch item (origin, action, outcome).
- **`trace`:** connector-protocol frames as message type, id and size, never their payload, which holds titles and bodies.
- **Set with `RUST_LOG`.**

### Format and output

- **`tracing`, to stderr only:** plain text by default, JSON lines with `log_format = "json"`. No log files and no rotation: journald and Docker capture stderr.
- **Not a contract.** Process log format, messages and field names change without notice. Monitoring reads `status --json` and the exit code, never log lines.

## Metrics

- **No metrics endpoint in the milestone.** `status --json` and the exit code are the integration surface. Nothing in the design waits on metrics: counters can be added later without changing a decision here.
- **A metrics endpoint is a free-edition feature.** The vision sells the hosted offer's operations ("monitoring handled", alerts, a central dashboard), never a self-hoster's view of their own deployment. A self-hoster's metrics are part of a complete engine.
- **A later metrics listener amends ADR 0010's "nothing listens on TCP in H1".**

## Amendments to earlier ADRs

- **ADR 0002, sync log.** "What goes in it" widens to the onsets, escalations and clearings of degraded and action-needed conditions, one entry per kind, destination and pass, `gap` entries, and capability entries. "Reporting" means a condition the status output shows, a sync-log entry it counts, or both.
- **ADR 0006, what the sync state holds.** A `since` on each authority state. A detection time on each object, recorded with its source fingerprint. The source tip and when it was seen, per ref. The start of the current run of failures per instance origin and per plugin. The last completed sweep per sync. Capability rows, each scope's probe-result hash, and each instance's last scratch proof.
- **ADR 0006, sync log.** Two more entry kinds: `condition` and `gap`, with no content.
- **ADR 0008, the scheduler.** Source backlog, write backlog, lag since detection and effective latency are defined above. A missed bound is a condition, with its start and end in the sync log.
- **ADR 0009, not provisioned.** The reason is kept in the sync state with a first-seen time. A path taken by a native repository is action needed; object format and size are degraded.
- **ADR 0010, reaching the daemon.** `status` and `log` never take the writer lock; without a daemon they read the state and the log read-only. `stale_after` is a deployment setting.
- **ADR 0010, commands.** `status` is decided here. `log` and `log show` are added.
- **ADR 0011, capabilities.** An outcome downgrade outlives "the next probe": it is lifted only by a probe whose result hash differs from the one recorded with it, or by `strait retry`.
- **ADR 0014, capabilities at a finer scope.** A capability is recorded as a row in the sync state, as well as a sync-log entry when it is set and when it changes.
- **ADR 0015, transient failures.** The start of an instance origin's backoff is persisted in the sync state; its current delay stays in memory.

## Considered options

- **An alert inbox with `strait ack`:** acknowledgment state to keep, and the "alerts, history" the vision gives the hosted offer. Conditions clear by themselves, and the sync log holds their history.
- **A conditions table:** a second copy of every cause, to keep in step with it. Deriving from the causes can't drift.
- **Reading "since" from the sync log:** the log is a separate file a backup may leave out (ADR 0010), and its entries expire after 90 days.
- **Exit codes 0 and 1 only:** no difference between "wake someone up" and "look tomorrow", and every existing monitoring system expects 0 to 3.
- **Escalating every degraded condition:** stable degradations would alarm for ever, and an alarm that never clears gets ignored.
- **`status` taking the lock when no daemon runs,** as every other command does (ADR 0010): it would block a cron run. Reading needs no lock.
- **Status listing every repository:** 1,500 lines for 500 repositories on three destinations.
- **Lag from the source's own change time:** GitHub's `updatedAt` doesn't move for every change Strait syncs (relations, labels, ADR 0008), so only detection is known for every kind.
- **Text in process logs at `debug` and `trace`:** those levels get switched on in production and stay on, and no purge reaches a log shipper.
- **Concrete request paths in debug logs:** GitLab's upload paths carry a secret and a file name.
- **An opt-in Prometheus listener in the milestone:** a TCP listener to secure, and instrumentation that blocks nothing. **A textfile for node_exporter:** a niche setup, for the same gain later.
- **Parsing process logs for monitoring:** their format would become a contract by accident.

## Horizon check

- **H2 (N-to-N, two-way):** kept open. Conditions are scoped to parts of a deployment (syncs, destinations, repositories on destinations, credentials, instances), which N-to-N keeps. A two-way link adds condition kinds (a conflict waiting for a person) to an open enum, under a minor version of the control surface.
- **H3 plugins:** kept open. Conditions are derived by the engine from outcomes, records and the scheduler; a plugin adds no condition kind and needs none. A plugin down is a condition like any other.
- **H3 interconnection:** kept open. A backoff condition is per instance origin, shared across syncs, and names every sync it affects.
- **H3 ForgeFed, point-in-time backups:** not affected.
- **The hosted offer** (out of scope, not a horizon): not closed. Its dashboard and alerts read the same control messages over another transport (ADR 0010).

## Not covered

- **A metrics endpoint:** after the milestone, in the free edition (above).
- **Dashboards and integrations with alerting tools:** out of the milestone. The exit code and `status --json` are what they would build on.
