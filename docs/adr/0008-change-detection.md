---
status: accepted
---

# Change detection: polling under a budgeted scheduler

Strait finds changes by **polling** its sources. Webhooks, pushed or pulled, are only **hints**: they make Strait poll a scope early, and correctness never depends on them. One engine scheduler owns cadence, priority and the **budgets** of every forge instance Strait talks to, sources, destinations and Git included. Each source connector owns its technique and the contents of its cursors. On GitHub, a light GraphQL **sweep** per cycle finds what changed across the organization, a listing of label and release keys covers what the sweep can't order, delta reads fetch the changes, and a daily **reconciliation pass**, which lists keys and never content, catches the deletions the sweep can miss. No source is ever re-read in full on a schedule. Changes reach replicas within one cycle (5 minutes by default), relations changed on their own within 1 hour, and deletions within 24 hours. Renamed or ghosted Actors are re-rendered within 1 hour, from a shared budget of about 500 re-rendered objects an hour across all such Actors. Each bound holds while the source is reachable and the default budget fits. A missed bound is reported, never silent. The defaults fit a personal access token on a 500-repository organization. A destination that lags no longer holds back the source cursor, and a login change re-renders only Strait's header (amends ADR 0005 and ADR 0006).

## Polling and hints

- **Polling is the only mechanism correctness depends on.** Webhooks miss events during outages, GitLab's report no deletions, and a pushed webhook needs a public endpoint and an organization owner. Many self-hosters have neither.
- **The milestone ships polling only.**
- **A hint** tells the scheduler that a scope (a repository, an Actor) should be polled before its turn. It shortens latency. It never replaces a poll, and a poll still reads what changed.
- **Hint sources come later:** pushed webhooks (natural for a hosted offer), pulled webhook deliveries (`/orgs/{org}/hooks/{id}/deliveries`, kept about 3 days, recorded even when the URL is unreachable). A hint source may keep its own position, but it lives outside the cursors. Losing it, or losing every hint, never loses a change.

## The scheduler

### Budgets

- **One budget per (forge instance, credential, bucket).** Buckets are what a forge limits separately: GitHub REST `core`, GitHub GraphQL, GitHub search, Git over HTTPS, GitLab's API and its Git and LFS traffic, GitLab.com's attachment requests. _Amended by [ADR 0010](0010-running-strait.md): one budget per (forge instance, account or installation, bucket); credentials on the same account share it, as GitHub limits personal tokens per user._
- **A bucket is a set of windows,** each with its own limit and period. GitLab.com Free is 100 requests a minute *and* 5,000 an hour, per user. GitLab lists per-group limits that are not in effect yet: they are windows that can be added without a model change. Per-endpoint limits (GitLab note creation, 60 a minute) are windows on a narrower bucket.
- **Read from the forge where it says, configured where it doesn't.** GitHub and GitLab send rate-limit headers. Forgejo sends none: it gets a configured budget, 5,000 requests an hour by default, serial requests, overridable per instance. Every connector honours `429` and `Retry-After`, from the forge or from a proxy in front of it.
- **Trust each response's cost and remaining, not differences between counters.** GitHub's GraphQL `used` was seen advancing as two interleaved sequences.
- **A reserve is never spent:** 20% of every window by default, configurable. A personal access token's budget is shared with everything else its owner runs.
- **When rate-limited, Strait waits for the reset.** It never retries blindly (GitHub's terms, section H; octocrab's default retries 429s three times without waiting, so the GitHub connector turns that off).

### Work and priority

- **A connector estimates, then reports.** Before a pass over a scope, the source connector estimates its cost per bucket. Pagination makes the real cost unknowable up front, so after the pass it reports what it actually spent and how far its cursor got. The scheduler plans on estimates and corrects on actuals. _Amended by [ADR 0011](0011-connector-protocol.md): the engine counts the requests it sends, and the connector reports the costs it reads in responses; the connector still reports cursor progress._
- **Priority, highest first:**
  0. narrowing a replica's visibility, within one sweep cycle of detection. _Added by [ADR 0009](0009-organization-lifecycle.md)._
  1. detecting and reading source changes;
  2. bounded work: deletion confirmations, the reconciliation pass, Actor checks, attribution re-renders;
  3. the gradual queue: rendering-version rewrites and render-dependency re-renders (ADR 0006).
- **Bounded work carries a deadline.** As its remaining slack falls below its estimated time to finish at the current pace, it is promoted above source changes. Strict priority would starve it under heavy change and break its bound.
- **The cycle is 5 minutes by default,** configurable, with a 1-minute floor. When source changes exceed the budget, the cycle doesn't stretch: only the sweep scales with the cycle, and it is cheap. A backlog builds, drains in priority order, and repeated changes to one object coalesce into one read. The status output shows the backlog and the effective latency (backlog ÷ throughput). _Amended by [ADR 0016](0016-observability.md): source backlog per sync with its oldest item's age, write backlog per destination by priority class, lag since detection, and effective latency over the last 15 minutes ("stalled" at zero throughput) are defined there._

## Bounds

| What | Bound | Holds while |
| --- | --- | --- |
| A create or edit on the source | one cycle, 5 minutes by default | the source is reachable and the budget fits the change rate |
| A deletion (issue, comment, label, milestone, release, repository, ref) | 24 hours, usually one cycle | same |
| An edit to a label, or to a release, in a repository with more than 100 of them | the collection-listing cadence, 1 hour by default; one cycle when an issue read reveals it | same |
| A relation added or removed (parent, blocks, relates to, duplicate of) with no other change to either issue | the relation-probe cadence, 1 hour by default; one cycle when either issue is read for another reason | same |
| A renamed or ghosted Actor | detected within the Actor-check cadence (15 minutes by default); every object crediting it re-rendered within 1 hour, from a shared budget of about 500 objects an hour across every renamed or ghosted Actor; beyond that, at the pace of the tightest destination budget | same |

- **A missed bound is reported** in the status output and the sync log, never silent. _Amended by [ADR 0016](0016-observability.md): a missed bound is a condition, holding while the bound's oldest pending work is older than the bound; its start and end are sync-log entries._
- **A repository deletion** is detected within the deletion bound, but its replicas aren't deleted: they go to `orphaned`. _Added by [ADR 0009](0009-organization-lifecycle.md)._
- **Propagating a deletion** means applying [ADR 0013](0013-source-deletions.md)'s rule within the bound: an issue's copy becomes a stub, other copies are deleted, and a label or milestone that a native issue or merge or pull request uses is kept and taken off Strait's copies. _Added by [ADR 0013](0013-source-deletions.md)._
- **Attribution gets a tighter bound than deletions.** A renamed login can be claimed by someone else at once.
- **A volume-dependent attribution bound is acceptable** because the header has no profile link (ADR 0005). A stale login is wrong text, not a link to a stranger.
- **Where the 500 comes from:** a header-only re-render costs 2 requests per destination (Re-renders, below). GitLab.com Free has 4,000 spendable requests an hour, and source changes at the default load take about 2,500 of them, leaving about 1,500. In the 45 minutes left after a 15-minute detection, that is about 1,100 requests, so about 550 objects. **The budget is shared:** two renames in the same hour split it. A prolific Actor with 10,000 credited objects takes about 5 hours of GitLab.com's whole spendable budget.
- **Reactions are not bounded.** GitHub doesn't bump `updated_at` for a reaction, so copied counts refresh with the next other change (ADR 0004).

## GitHub as a source

### The sweep

One light GraphQL query per page of repositories, every cycle:

```graphql
organization(login: $org) {
  repositories(first: $page, after: $cursor) {
    nodes {
      databaseId name isArchived visibility pushedAt
      defaultBranchRef { name } description isFork isTemplate
      repositoryTopics(first: 20) { totalCount nodes { topic { name } } }
      issues(first: 1, orderBy: {field: UPDATED_AT, direction: DESC}) { totalCount nodes { databaseId updatedAt } }
      milestones(first: 1, orderBy: {field: UPDATED_AT, direction: DESC}) { totalCount nodes { number updatedAt } }
      labels(first: 1, orderBy: {field: CREATED_AT, direction: DESC}) { totalCount nodes { id } }
    }
  }
}
```

- **Newest stamps and counts, never collections.** Each connection asks for one node. Cost follows the `first:` arguments, not the data: 1 point per call of 25 repositories, so about 20 per sweep of a 500-repository organization.
- **Repository fields for selection and replicas.** The default branch, description, topics, fork and template flags are read every cycle, for ADR 0009's selection rules and repository events. They are part of the repository's source fingerprint (ADR 0006), so a changed fingerprint surfaces the change within one cycle, and the sync state stores no text. Selection is evaluated on the fresh sweep read and needs nothing stored. GitHub allows at most 20 topics, so `first: 20` reads them all.
- **The release count is not in the sweep.** `releases { totalCount }` took 8.6 to 9 seconds per 100 repositories on `kubernetes` on its own, more than every other field together. The collection listing reads `releases(first: 100) { totalCount … }` every cycle anyway, in 1 to 3.5 seconds per 25 repositories, and its count serves the same purpose (Labels, milestones and releases, below).
- **Why it is light:** a heavier sweep, with labels, milestones and releases listed 100 at a time, **timed out at 100 repositories** (HTTP 502 after about 10.7 seconds, on `kubernetes` and on `rust-lang`). At 50 it took 6 to 8 seconds for 2 points, and every one of those 50 repositories held more than 100 labels. Listing every label every cycle would cost thousands of points an hour.
- **25 repositories per page, measured.** Measured on 2026-12-11:
  - The earlier light sweep, with `releases { totalCount }`, timed out at 100 repositories on `kubernetes`, `kubernetes-sigs`, `apache`, `microsoft` and `rust-lang`, and at 50 on `kubernetes`.
  - The query above, at 100 per page, timed out once and took 8.6 seconds once on `rust-lang`. At 50, its slowest call took 7.2 seconds. At 25, its slowest took 4.5 seconds on `rust-lang` (248 repositories, 10 calls, 32 seconds in all) and 2.6 seconds on `kubernetes`.
  - What each field costs per 100 `kubernetes` repositories, alone: the base fields 0.8 seconds, the newest issue 4.2, labels 2.3, milestones 2.0. Among the new fields, `defaultBranchRef` adds 1.4 to 2.0 seconds and topics 0.6 to 0.9. Description, fork and template add nothing measurable.
- **The page size adapts:** it starts at 25. The scheduler aims for under 5 seconds per call, halves the page after a timeout, and grows it back while calls stay well under the aim. **A timed-out call appears to spend points:** about 13 to 14 each, against 4 for the same call when it succeeds. GitHub's two interleaved counters make this indicative only.
- **Repository `updatedAt` is not read.** No ref, release, asset or label change moved it (measured).
- **Every GraphQL call sends `X-Github-Next-Global-ID: 1`,** so ids always come back in one format.
- _Added by [ADR 0017](0017-personal-namespaces.md): the sweep runs over `organization(login:)` or `user(login:)`, by the kind the configuration declares, with `ownerAffiliations: [OWNER]` on both, since `repositories` otherwise includes repositories the namespace only collaborates on. It reads the namespace's id every cycle; a login that resolves to another id is refused, and a namespace that no longer resolves is looked up by its recorded node id._

### Issues and comments

- **A repository is flagged** when its newest issue `updatedAt` passed the cursor's mark, or its issue count doesn't add up (below).
- **Delta read:** `GET /repos/{o}/{r}/issues?since=…&state=all&sort=updated`, then each changed issue's comments, one paginated call (ADR 0006's opportunistic re-read).
- **Pull requests are filtered out.** This REST endpoint returns pull requests too, marked by a `pull_request` field; the connector drops them (pull requests are rollout step 2). The GraphQL `issues` connection the sweep counts excludes them.
- **No comment probes.** Adding, editing or deleting a comment bumps its issue's `updated_at`, and a deleted comment vanishes from the repository-wide comment list without a trace (prototype, private). The issue is the unit of change.

### Labels, milestones and releases

- **Milestones are exact from the sweep.** They order by `UPDATED_AT`: a creation or an edit moves the newest stamp, and a deletion lowers the count. Either flags the repository, and an ids-and-stamps listing of its milestones (1 point per 100) is diffed against the sync state. _Amended after [the milestone spec](../spec/README.md): the flagged repository's milestones are listed in full over REST (`state=all`, 1 request per 100), not by ids and stamps. A repository holds few milestones, usually under 100, so a full listing is one request, and it is flagged only when a milestone changed. An ids-and-stamps listing costs the same per 100 and still needs a read of each changed milestone after it; the full listing needs none. It is spent from REST `core`, about 50 requests an hour with the label listings (Budget, below)._
- **Label creations and deletions are exact from the sweep.** Labels order by `CREATED_AT`: a creation changes the newest label, a deletion lowers the count, and a deletion plus a creation in one window still changes the newest label. Either flags a listing. Creating or deleting a label moves neither the repository's `updatedAt` nor its `pushedAt` (measured).
- **Label edits and release changes are invisible to the sweep.** Labels and releases can't be ordered by update time. A release's `createdAt` is even its target commit's date, which can move backwards when a draft is published (measured).
- **So a collection listing reads label and release keys with their `updatedAt`, every cycle, for the first 100 of each:** about 25 repositories per query, 1 point each, about 20 points a cycle for 500 repositories. That catches every label and release edit within one cycle in a repository with at most 100 of each. It also reads each repository's release `totalCount`, which the sweep no longer carries. It took 1 to 3.5 seconds per query on `rust-lang` and `kubernetes` (measured).
- **Beyond 100, the remaining pages are listed at a slower cadence,** 1 hour by default, at about 1 point per 100 items. On an organization like `kubernetes`, where every repository holds over 100 labels, that is about 600 points an hour. _Amended after [the milestone spec](../spec/README.md): each sync of a namespace makes this listing for itself: what it finds moves that sync's cursor alone ([ADR 0006](0006-sync-state.md#cursors))._
- **A changed release count, or a tag created or deleted, flags a full release listing for that repository,** all pages, in the same cycle. The tag change comes from the `ls-remote` that a moved `pushedAt` already triggers, so a branch push alone flags nothing. A release's `createdAt` can move backwards when a draft is published, so a newly published release can fall outside the first 100 by creation date: publishing creates its tag, which the `ls-remote` sees, and a release on an existing tag changes the count. In a repository with more than 100 releases, each tag created or deleted then costs about 1 point per 100 releases.
- **Draft releases count.** With push access, a draft appears in `totalCount` and in the REST list (measured). Without it, GitHub lists no drafts, so a read-only token sees neither drafts nor their count. Whether drafts are synced belongs to the canonical model; the count is consistent either way, as long as the token's access doesn't change between sweeps. _Decided in [ADR 0004](0004-canonical-model.md), after [ADR 0004](0004-canonical-model.md): `draft` is fail-closed and no draft reaches a replica in H1. Unpublishing a release moves its `updatedAt` (measured), so the collection listing sees it like any release edit._
- **Issue reads reveal label edits sooner.** An issue read returns its labels in full. A label whose fingerprint differs from the sync state's is updated in the same pass.
- **Release assets:** adding, replacing, deleting or relabelling an asset moves its release's `updatedAt` (measured). A replaced asset gets a new id: a deletion plus a creation.
- **Conditional REST list GETs are not used.** They detect deletions (a `304` is free, any change answers `200` with a content-hash ETag), but at 3 lists per repository they cost 1,500 requests a cycle against an unknown secondary-limit cost. Fallback only.

### Issue deletions and transfers

- **Fast path, every cycle:** the issue count must equal the previous count plus the issues the delta read found that are **new to Strait**. Pull requests count on neither side: the GraphQL count excludes them, and the delta read drops them before counting. Unfiltered, every new pull request would look new to Strait and trigger a false shortfall listing. A transferred-in issue is new to Strait even with an old `createdAt`, and a deletion plus a creation in one window shows as a shortfall of 1. _Amended after [the milestone spec](../spec/README.md): the engine compares the count with the issues the state holds, tombstones left out, plus those the read listed and couldn't read whole that the state doesn't hold. It is the same sum, and a crash or a restart loses none of it._
- **A shortfall** triggers an ids-only listing of that repository's issues (GraphQL, 1 point per 100 issues), diffed against the sync state.
- **Each missing issue is confirmed** with a `GET` of its old REST URL:
  - `301` to an issue: a transfer. Strait follows it and writes a tombstone, moved, naming the successor (ADR 0004).
  - `301` to a discussion: a deletion, since discussions aren't synced.
  - `404` or `410`: Strait checks access to the repository first (ADR 0002), then records a deletion.
- **The fast path is not a guarantee.** It misses whatever the delta read missed. The reconciliation pass bounds the rest at 24 hours.

### Relations

ADR 0004's relations (`parent`, `blocks`, `relates_to`, `duplicate_of`) are the one exception to "the issue is the unit of change". Measured on 2026-12-11 on two throwaway private repositories, since deleted:

- **No relation change moves `updatedAt`, on either end.** That covers a sub-issue added, removed, reordered or moved to another parent, `blocked_by` added or removed, "relates to" added or removed, a duplicate unmarked, and relations across repositories. The sweep and the delta read can't see them. Closing an issue as a duplicate moves its `updatedAt`, because the issue closes too. Unmarking it leaves the issue closed with `stateReason: DUPLICATE`, which is copied as the source holds it.
- **The repository's issue events listing records each of them on both ends** (`sub_issue_added`, `parent_issue_removed`, `blocked_by_added`, `blocking_removed`, `relates_to_added`, `marked_as_duplicate`, `unmarked_as_duplicate`...). For a relation across repositories, the event appears in both repositories. Two cases leave no event: a reorder, which ADR 0004 doesn't model, and a relation that disappears because its other issue was deleted. The deletion is detected (Issue deletions and transfers), and the engine drops the relations of a deleted issue from the sync state. _Amended after [the milestone spec](../spec/README.md): it drops those a transferred issue was read with as well, since its successor is read with its own. Those read with the issue at the other end, which isn't read again for the transfer, name the successor, as references do ([ADR 0007](0007-rendering-text-on-replicas.md))._
- **A relation probe, hourly:** a conditional `GET /repos/{o}/{r}/issues/events?per_page=100` per repository, with the ETag the cursor holds. A `304` is free on the primary limit (measured). Any new event, of any kind, changes the ETag and answers `200` with the newest events. The connector reads back to the newest event id the cursor holds (a further page per 100 events), keeps the relation events, and re-reads the relations of the issues they name. _Amended after [the milestone spec](../spec/README.md): each sync of a namespace probes for itself, as it lists its collections (Labels, milestones and releases, above)._
- **Relations are read in GraphQL,** through `nodes(ids:)`, 100 issues per call: `parent { id }`, `duplicateOf { id }`, `blockedBy(first: 100) { totalCount nodes { id } }` and `relatesTo(first: 100) { totalCount nodes { id } }`. REST gives only `parent_issue_url` and counts. GitHub's `blocked_by` and `blocking` are two views of one `blocks` relation (ADR 0004), so only the blocked side is read. _Amended after [the milestone spec](../spec/README.md): each issue is asked for with its number and its repository too, which the link form of an issue not on the destination needs ([ADR 0007](0007-rendering-text-on-replicas.md)), and `pageInfo` stands in for `totalCount` to tell a connection past 100._
  - **`parent` and `duplicateOf` are single values.** An issue has at most one of each, so they need no page size. GitHub's cap of 100 sub-issues per parent doesn't matter, because the parent is read from each child.
  - **`blockedBy` and `relatesTo` are connections with no documented per-issue cap.** When an issue's `totalCount` exceeds 100, the connector pages through that connection for that issue (`node(id:)` with `after:`, 1 point per 100 relations) before it diffs. A connection is never diffed from a partial read (ADR 0004: incomplete objects are never propagated).
  - **Cost: 2 points per 100 issues,** whether `first:` is 10 or 100. The cost follows the number of connections requested per page of issues, not their page size or the data returned (measured on `kubernetes/kubernetes` and `rust-lang/rust`, under a second per call). Each issue past 100 relations of one kind adds 1 point per further 100.
  - **The timing of a page dense with relations is unmeasured:** the issues measured held none. The page of issues halves after a timeout, as the sweep's does.
- **Every issue read re-reads its relations,** in the same pass, so a relation change on an issue that changed for another reason lands within one cycle.
- **The reconciliation pass lists relation keys** with the issue keys, using the same fields, page size and pagination past 100 as a relation read. That doubles its cost on GitHub to about 2 points per 100 issues, plus the rare issue past 100 relations of one kind. It catches whatever the probe missed, within 24 hours.
- **The probe cadence is configurable,** 1 hour by default, with the cycle as its floor. Probing every cycle would cost 500 requests per cycle on a 500-repository organization, free on the primary limit but at an unknown secondary-limit cost.

### Repositories and Git refs

- **The sweep lists every repository each cycle:** creations, renames, archiving, visibility changes and disappearances surface within one cycle. A vanished repository is confirmed like an issue (`301` for a transfer or rename, then an access check). What destinations do about it belongs to [ADR 0009](0009-organization-lifecycle.md).
- **`pushedAt` is the trigger, `git ls-remote` the truth.** A moved `pushedAt` makes Strait run `ls-remote` on that repository, diff it against the refs it pushed, then fetch and push (ADR 0002's lease). Git over HTTPS costs no REST points (measured).
- **`pushedAt` moves within a second for every ref created or deleted,** by `git push`, through the REST git refs API, or by publishing a release, which creates its tag (measured). A draft release moves nothing until it is published.
- **An `ls-remote` of every repository once a day** is a safety net only, bounding anything the trigger misses at 24 hours.
- **The sweep carries no `refs` connections:** they cap at 100 refs and duplicate `pushedAt`.

### Actors

- **`nodes(ids:)`, 100 Actors per call, 1 point per call.** A changed login is a rename. A deleted account comes back as `null` at its index with a `NOT_FOUND` error, without failing the batch.
- **Node ids are derived from the numeric id the sync state already holds:** `U_` + base64url of the MessagePack array `[0, id]`. `U_` resolves Users, Organizations and Bots alike. No new Actor field. _Amended after [the milestone spec](../spec/README.md): a Bot is asked for with a conditional `GET /user/{id}` all the same, since GraphQL gives it another login than the one its objects carry (measured on 2026-12-26)._
- **The encoding is undocumented, so it is guarded twice.** The connector compares the derived id with the `node_id` GitHub returns whenever it reads an Actor, and the conformance kit pins the encoding. _Amended after [the milestone spec](../spec/README.md): what is compared is what follows the prefix, since GitHub returns an organization's id with `O_` and a bot's with `BOT_` (measured on 2026-12-26)._ If they disagree, the connector falls back to conditional `GET /user/{id}` (a `304` is free on the primary limit, measured on 100 accounts), checked daily instead of at the Actor-check cadence, and the status output reports it.
- **The Actor-check cadence is derived from the attribution bound:** a quarter of it, 15 minutes for the default 1 hour.
- **A `null`:** Strait re-reads one object crediting that Actor. _Amended after [the milestone spec](../spec/README.md): the connector asks for the account itself first, and reports it deleted on a `404` alone; an object that can't be read, or that no longer credits the Actor and shows no `ghost` in their place, says nothing, and another one is read._
  - If it shows `ghost`, every object crediting the Actor is re-rendered as `ghost` and the id is no longer checked.
  - If it still shows the original author (an untested suspended-account case), the id stays and is re-checked daily.

## The reconciliation pass

- **Per (scope, kind), within the 24-hour deletion bound, spread across the day** by the scheduler rather than run in one nightly burst.
- **It lists keys and update stamps, never content.** The engine diffs the keys against the sync state. A missing key goes through the confirmation above, and a moved stamp goes to the normal delta read. _Amended after [#119](https://github.com/strait-sync/strait/issues/119): so does an issue the sync state doesn't hold. The delta read lists only what was updated since the issue cursor, so it never returns an issue dated before it, such as one the forge's listing showed late. Once it has landed, each issue still behind its listed stamp, and each one the state still doesn't hold, is read on its own, with its comments and relations, and its stamp is recorded, so that the next pass doesn't find it again. Each is a unit of bounded work with its own estimate: one that fails is tried again and holds back no other read, nor the detection cursor, which doesn't cover it. Copies keep the source's order all the same: while an issue the state doesn't hold can't be read, no later one is created, and the pass stays due, so that a restart finds it again; an issue read without one of its comments gets no new comment until all are read. The pass lists each issue's number with its key for it, which a read of one the state doesn't hold needs._
- **A connector selects fields where the forge allows it** (GitHub GraphQL, GitLab GraphQL), so the pass transfers no content.
- **On GitHub it covers issues, their relations and Git refs.** Repositories and milestones are exact from the sweep, and labels and releases are listed in full by the collection listing.
- **Whether an instance tolerates repeated full listings is a per-instance setting,** not a property of the forge type. It is off by default for known hosted instances (GitLab.com, Codeberg) and on for the rest. Where it is off, the pass must transfer keys only. If a connector can't do that on that instance (a REST-only Forgejo lists full objects), the pass doesn't run there, and the deletion bound for that instance is stated as "not detected" in the status output.

## Full resync

- **No scheduled full content resync, on any source.** The sweep, the delta reads and the reconciliation pass cover what a nightly resync was for.
- **A repository's objects are read in full only:**
  - **(a)** at provisioning. _Amended by [ADR 0009](0009-organization-lifecycle.md): its cursors are taken before the first read, so source changes made during provisioning are caught afterwards._
  - **(b)** on an explicit `strait resync <repo> [--destination <d>]`;
  - **(c)** automatically, when the source connector reports a cursor **unusable**: an unknown cursor version, or a position older than what the forge can still serve. Where the instance's setting forbids repeated full listings, (c) waits for confirmation.
- **Resuming from `stopped` or `disconnected`** resumes from cursors. Drift checks stay as ADR 0002 sets them. Rendering-version bumps go through the gradual queue.
- **A lost sync state** is recovered by `strait reconcile --adopt` (ADR 0006), not by a resync.

## Cursors

ADR 0006 made cursors opaque blobs owned by the source connector, one per (source instance, scope, object kind). _Amended after [the milestone spec](../spec/README.md): and, for detection, one per sync over its source namespace ([ADR 0006](0006-sync-state.md#cursors))._ The GitHub connector's hold:

- **The window start:** the server's time (its `Date` header, never the local clock) at which the last completed pass *started*. The next window starts there.
- **Per repository:** high-water marks (newest `updatedAt` per kind) and counts (`totalCount` per kind, for the fast path). For the relation probe: the issue events listing's ETag and the newest event id read. _Amended after [the milestone spec](../spec/README.md): before a first probe there is none, and the server's time at which the sweep that first saw the repository started stands in for it._
- **During a pass:** a checkpoint per repository, so a crash resumes mid-organization.
- **Actors:** batch progress only. Logins live in the sync state. _Amended after [the milestone spec](../spec/README.md): with it, when the last whole check started, which the conditional requests ask for changes since, and whether each Actor is checked by itself._

The rules every connector follows:

- **Windows overlap, with inclusive bounds.** A delta read asks for `updated_at >=` the window start, so an object updated in the same second as the last pass started is read twice rather than missed.
- **Replay is idempotent.** An object read again with an unchanged source fingerprint writes nothing.
- **"Applied" means recorded in the sync state** (amends ADR 0006, below).

## Destinations

- **Each destination has its own write queue,** derived from the sync state, not stored beside it. It holds the copies that are behind (the source fingerprint a copy was written from differs from its object's current one) and the origins with no copy on that destination yet, which are creates and go through ADR 0006's pending rows. A crash loses no queue. _Amended by [ADR 0011](0011-connector-protocol.md): writes to one repository go as a batch, with archive and lock choreography around the batch; a replayed batch converges on its end state._ _Amended by [ADR 0015](0015-rejected-objects.md): a queue skips a rejected copy until a retry trigger, and rejected copies count toward neither lag nor backlog._
- **Each queue moves at its own budget's pace.** A slow or `disconnected` destination holds back neither the others nor the source cursor. _Amended by [ADR 0015](0015-rejected-objects.md): transient failures (`unavailable`, `rate_limited`) back off per instance origin, sources included; a long outage changes no authority state._
- **A drained queue entry re-reads the source,** because no text is stored. One read serves every destination whose queue holds that object at that moment. The snapshot is dropped after the write, never persisted.
- **Extra source reads when destinations drift apart:** none while every destination keeps up within a cycle. A destination that falls behind costs about 2 GitHub REST requests per object it catches up on. Catch-up ranks with source changes for its destination but draws on the REST budget that source changes leave. At the default load that is about 1,450 requests an hour, so about 725 objects an hour. A day-long outage at 1,000 changed objects an hour (fewer distinct objects, after coalescing) takes most of a day to catch up.
- **A destination write costs** 1 read-before-write (ADR 0002) plus 1 write, plus 3 for a reopen on GitLab (unlock, reopen, lock).
- **The gradual queue drains per destination,** at the pace of that destination's budget.
- **Attachments and release assets** spend the destination's upload windows (GitLab.com: 10 GiB a day per user, 300 attachment requests a minute on Free). Attachments don't download through GitHub's REST API: a private repository's `user-attachments` URL answers `404` to an installation token. Strait takes the signed `private-user-images.githubusercontent.com` URL from the body's HTML (REST `body_html`, with `application/vnd.github.full+json`, read with the installation token) and downloads it without a token, soon after the read: the URL is short-lived (lifetime not measured). Whether GraphQL's `bodyHTML` carries the same signed URLs is unverified. Measured on 2026-12-10 ([ADR 0010](0010-running-strait.md)).

## Re-renders

- **Header-only re-render for a changed login** (rename or ghosting), amending ADR 0006. The attribution header is a block Strait owns (ADR 0005), and the read before write already fetches the destination body. If that body still matches the written fingerprint, Strait rewrites only the header, with no source read. If it has drifted, Strait falls back to a full re-render, which re-reads the source and corrects the drift (ADR 0002). _Amended by [ADR 0009](0009-organization-lifecycle.md): the same exception covers a renamed source repository, whose URL is in the header._
- **The rewritten body is still neutralised** for its destination (ADR 0007), quick-action escaping on GitLab included.
- **It removes the source read, not the destination cost:** 2 requests per object per destination. That is why the attribution bound depends on volume.
- **Every other re-render** (rendering versions, render dependencies) re-reads the source, as ADR 0006 says.

## Budget: a personal access token, 500 repositories, 5-minute cycle

An illustrative load from the research note (private): 1,000 changed objects an hour, 20,000 Actors.

**GitHub REST `core`:** 5,000 an hour, 1,000 reserved, 4,000 spendable.

| Line item | Per hour |
| --- | --- |
| Delta reads: a `since` page per flagged repository, a comment page per changed issue, about 2 per changed object | 2,000 |
| Deletion confirmations and their access checks | ≤ 50 |
| Milestone and label listings flagged by the sweep, 1 request per 100 items. _Amended after [the milestone spec](../spec/README.md): moved here from GraphQL (Labels, milestones and releases, above)._ | about 50 |
| Relation probes: 500 conditional GETs, `304`s free; a `200` for each repository with any issue or pull request event in the hour, plus a page per further 100 events | ≤ 500 |
| **Subtotal** | **about 2,600 (52%)** |
| Left for catch-up and the gradual queue, at about 2 reads per object | about 1,400 |

**GitHub GraphQL:** 5,000 points an hour, 4,000 spendable.

| Line item | Per hour |
| --- | --- |
| Sweep: about 20 points × 12 cycles | about 240 |
| Collection listing, first 100 labels and releases: about 20 points × 12 cycles | about 240 |
| Collection listing beyond 100, hourly | 0 to about 600 (`kubernetes`-like: every repository over 100 labels) |
| Listings flagged by the sweep (issue ids, milestones, labels). _Amended after [the milestone spec](../spec/README.md): issue ids only; milestones and labels are listed over REST (above)._ | about 50 |
| Relation reads: about 1,000 changed issues and probe hits ÷ 100 × 2 points | about 20 |
| Reconciliation pass: 500 repositories × 2 pages a day, issue and relation keys at 2 points a page | about 84 |
| Actor checks: 20,000 ÷ 100 × 4 per hour | 800 |
| **Total** | **about 1,430 (36%) to about 2,030 (51%)** |

**Git:** `ls-remote` per repository whose `pushedAt` moved, then fetch, plus one `ls-remote` of every repository a day. GitHub recommends at most 15 Git reads a second per repository.

**GitLab.com Free as a destination:** 100 a minute and 5,000 an hour, 4,000 spendable an hour. 1,000 changes an hour take about 2,000 to 2,500. The rest, about 1,500, goes to attribution re-renders and the gradual queue.

**REST binds first,** at about 1,700 changed objects an hour with an empty gradual queue. Above that, the backlog rule applies (The scheduler, above). A GitHub App (12,500 an hour for a 500-repository installation) raises that ceiling; it changes no default.

## Amendments to earlier ADRs

- **ADR 0002, drift check.** "On by default for self-hosted instances" becomes: on by default where the instance's repeated-listing setting allows it, off by default for known hosted instances, GitLab.com and Codeberg alike. Codeberg runs Forgejo but has its own terms.
- **ADR 0005, the attribution bound.** "Within the same bound as propagating deletions" becomes its own bound: detection within the Actor-check cadence; every object crediting a renamed or ghosted Actor re-rendered within 1 hour, from a shared budget of about 500 objects an hour across all such Actors; beyond that, at the pace of the tightest destination budget; a miss reported.
- **ADR 0006, "applied".** "Advanced only after every object it covers has been applied" now means: the object's source fingerprint is recorded in the sync state. Destination writes no longer gate the cursor. Each copy records the **source fingerprint it was written from**, a new column, and a copy whose recorded fingerprint differs is behind. ADR 0006 left "applied" undefined, but its crash-safety reasoning assumed the destination write; this changes the rule, not only its wording.
- **ADR 0006, re-renders.** "A re-render re-reads the source object" gets one exception: a login change re-renders only the attribution header when the destination body hasn't drifted. The same exception applies to two more sentences of ADR 0006: in Actors ("each of them is still re-read from the source") and in Base snapshots ("every re-render re-reads the source object").
- **ADR 0006, the gradual queue.** One queue per destination, not one per deployment.

## Considered options

- **Webhooks as a primary signal:** a public endpoint and an organization owner, and still no deletions on GitLab and no recovery after an outage beyond about 3 days of GitHub deliveries.
- **The events API:** 300 events, up to 6 hours of latency, no edits or deletions.
- **A nightly full resync** (research note, private): the repeated bulk read GitLab.com's terms ban, and needless on GitHub once the sweep lists small collections and the reconciliation pass lists issue keys.
- **One sweep listing every collection 100 at a time:** it timed out at 100 repositories, and a large organization would page through thousands of labels every cycle.
- **Conditional REST probes per repository and collection:** free on the primary limit, but thousands of requests a cycle against an unmeasurable secondary limit.
- **Per-cycle comment probes:** redundant, since comment changes bump the issue.
- **Detecting relation changes through the issue's `updatedAt`:** no relation change moves it (measured).
- **A relation probe every cycle:** a one-cycle bound, but 500 requests a cycle on a 500-repository organization against an unknown secondary-limit cost, the objection that rules out conditional list GETs for labels.
- **Relations through the reconciliation pass only:** no cost per cycle, but a relation changed on its own would take up to 24 hours.
- **The release count in the sweep:** it alone took about 9 seconds per 100 repositories, and the collection listing already reads it.
- **Moving the issue cursor back to the oldest stamp the pass found behind:** no new read, but it lists everything updated since, close to a full read when that stamp is old.
- **Conditional `GET /user/{id}` as the Actor check:** 200 times more requests than `nodes(ids:)`, a full point for each deleted Actor on every pass. Kept as the fallback.
- **Stretching the cycle under load:** it saves GraphQL points, which aren't scarce, and not REST requests, which scale with the change rate.
- **Strict priority without deadlines:** heavy change would starve deletions and Actor checks.
- **One write queue for all destinations, gating the cursor:** the slowest destination would set everyone's latency.
- **Each connector running its own loop:** no one would see the whole budget.

## Horizon check

- **H2 (N-to-N, two-way):** kept open.
  - Every forge that becomes a source in H2 gets the same scheduler, cursors and reconciliation pass. A two-way link polls both ends.
  - Strait recognises its own writes by fingerprint (ADR 0006), so a change read back from a replica it just wrote is not a new change.
  - The window between a change and its detection is a conflict window. Hints are the lever for narrowing it, and they need no model change.
  - Per-destination queues are what N destinations need.
- **H3 plugins:** kept open. A plugin connector keeps its own opaque cursor, estimates and reports its cost, and gets the scheduler, budgets and deadlines for free. How estimates and actuals cross the protocol is for [ADR 0011](0011-connector-protocol.md).
- **H3 interconnection:** kept open. Budgets are per (instance, credential, bucket), not per link, so many links over one instance share one budget correctly. _Amended by [ADR 0010](0010-running-strait.md): per account or installation, not per credential._
- **H3 ForgeFed:** kept open. Inbound activities would be a hint source; polling the outbox would be a connector technique.
- **H3 point-in-time backups:** not affected.

## Open questions

- **Codeberg's terms.** Its Terms of Use (read 2026-12-10, last changed 2026-07-21) set no API limits; § 2 (5) covers "excessive traffic/resource usage", with a warning first. Its docs site, where any rate limits and mirror policy would live, couldn't be reached. Until checked, Codeberg defaults to no repeated full listings. Separately, § 2 (4) and § 4 (2) let Codeberg remove inactive "migration" repositories and organizations with no contributions of their own: a risk for mirror-only organizations, for [ADR 0009](0009-organization-lifecycle.md). _Addressed in [ADR 0009](0009-organization-lifecycle.md): Codeberg is a destination supported with caveats._
- **A known gap: deletions on instances that forbid repeated listings and can't list keys only.** On such an instance the reconciliation pass doesn't run, so deletions the fast paths miss are never detected, not merely reported late. Codeberg as a source (rollout step 3) is the first case: it runs Forgejo, whose REST API returns full objects. Closing the gap needs a keys-only listing on Forgejo, or Codeberg's agreement to repeated listings.
- **GitHub's secondary limit:** whether a `304` or a `nodes(ids:)` call costs secondary points can't be observed without tripping it.
- **Suspended accounts:** whether `nodes(ids:)` returns `null` for a suspended account whose objects keep their author.
- **GitHub App tokens:** whether `GET /orgs/{org}/issues?filter=all` and attachment downloads work with an installation token. _Moved to [ADR 0010](0010-running-strait.md) by [ADR 0010](0010-running-strait.md). Answered there: the org listing answers `404` and the sweep doesn't use it; attachments download through signed URLs (Destinations)._

## Not covered

- What destinations do when a repository is created, renamed, archived, transferred or deleted, and when refs are force-pushed: [ADR 0009](0009-organization-lifecycle.md). _Decided in [ADR 0009](0009-organization-lifecycle.md)._
- Which credentials exist, and the process model: [ADR 0010](0010-running-strait.md). _Decided in [ADR 0010](0010-running-strait.md), which keys budgets per account or installation instead of per credential._
- How estimates, actual costs and cursors cross the protocol: [ADR 0011](0011-connector-protocol.md). _Decided in [ADR 0011](0011-connector-protocol.md)._
- Change detection on GitLab and Forgejo as sources: rollout step 3, under the same rules.
- Which date the attribution header prints for a release, given that GitHub reports a release's `created_at` as its target commit's date: [ADR 0004](0004-canonical-model.md). _Decided in [ADR 0004](0004-canonical-model.md) and [ADR 0005](0005-attribution-as-text.md): `published_at`; `created_at` is left out of the model._
