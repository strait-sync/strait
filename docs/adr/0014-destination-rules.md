---
status: accepted
---

# Destination rules: native only when it behaves the same, text in Strait's blocks otherwise

For each field GitHub fills in, each destination gets one of four outcomes. A field is written **natively** only when the destination's feature means the same thing and behaves the same way: a GitLab task, a GitLab Premium status or a Forgejo dependency that blocks closing looks like GitHub's but isn't. Otherwise the field gets a **documented rendering** in one of Strait's blocks: a fields line in the header, a reactions footer, or a collapse around a minimized comment. No synthetic labels, no quick actions. A field that has no home and no rendering is **not held**: a capability loss, recorded once per capability scope rather than on every write. In the milestone that makes every relation text on both destinations, and puts release asset bytes in GitLab project uploads behind release links.

## Outcomes

| Outcome | What is written | What is recorded |
| --- | --- | --- |
| **Native** | The field, exactly or **converted** (a different shape with the same meaning: GitHub's `due_on` timestamp as a date, ADR 0004) | Nothing |
| **Rendered** (a documented rendering) | Text in a Strait block standing in for the field. The docs state it | Nothing per object (ADR 0005's precedent for assignees) |
| **Dropped** | Nothing, because the field describes the copy itself and the replica records its own (`updated_at`), or the destination derives it from what Strait writes (an asset's `size` and `digest`) | Nothing |
| **Not held** | Nothing: no home on the destination and no rendering | Once per capability scope (below) |

**Degraded** keeps ADR 0004's meaning: a destination holds an approximation, or nothing, where it should hold the value. A degradation that the destination's capabilities cause, the same for every object (Forgejo stamps its own close time on a milestone), is recorded once per capability scope, like a field not held. One that depends on the object's value or circumstances (an asset over the file limit, a label name containing `::`, an unknown enum value, a failed download) is recorded per object, as a `degraded` entry.

## Capabilities at a finer scope (amends ADR 0004, ADR 0006, ADR 0011)

ADR 0011 probes per (forge instance, credential), but some capabilities vary below that: GitLab's tier per top-level group, Forgejo's dependency switch per repository, GitLab's Service Desk and package registry per project.

- **The manifest states each capability's scope:** `instance`, `organization` (a GitLab top-level group, a Forgejo organization) or `repository`.
- **A container probe** runs when a container joins a sync, and at each of ADR 0011's probe triggers. It reads only what the API exposes cheaply about that container: a GitLab project's feature access levels, a Forgejo repository's `internal_tracker` settings, a GitLab namespace's plan where the token can read it.
- **An outcome downgrade covers what no probe sees.** A refusal (`403`), or a field the read-back after a write finds dropped or changed, lowers that capability for that scope until the next probe. GitLab drops `iid`, `created_at`, `issue_type`, `discussion_locked` and the dates silently when the role is too low (fact 3 of the research note, private), so the read-back covers every field in the mask. The object is then rewritten with that field's documented rendering, or the field becomes not held, so no value is lost silently.
- **Recorded once per (scope, capability)**, when it is set and when it changes, as a sync log entry that names the scope instead of an object. The status output shows it, and the docs carry the tables below. _Amended by [ADR 0016](0016-observability.md): the current value is also a row in the sync state, with its source, since when and why; the entries are its history._
- **Upgrades come only from a probe,** never from a write that happened to succeed. Objects whose rendering depends on the capability are re-rendered at ADR 0008's re-render pace.
- **In the milestone, no field Strait writes varies below the instance.** `issue_type` is never written (Issue, below). `discussion_locked` needs `admin_issue`, which starts at Planner or Reporter, below the Maintainer or Owner role ADR 0010 accepts. Relations are text. The mechanism is still built, so a read-back drop is never silent and plugins inherit it.

## Strait's blocks

A replica body can now carry three marked parts that Strait renders and owns. The source text sits outside the header and footer, and inside the collapse.

```
<!-- strait:attribution -->
octocat on GitHub · source link · 2024-03-01
Assigned to alice, bob · Closed by carol on 2024-05-02
Type: Bug · Closed as not planned · Locked as too heated
Sub-issue of #7 · Blocks #12 · Blocked by o/other#3
<!-- /strait -->
<!-- strait:minimized -->
<details><summary>Hidden on the source as off-topic</summary>

<source text>

</details>
<!-- /strait -->
<!-- strait:reactions -->
👍 3 · 🎉 1
<!-- /strait -->
```

- **The header block** (ADR 0005, ADR 0007) has four lines, each shown only when it isn't empty, in this order:
  1. attribution (ADR 0005);
  2. assignees and `closed_by` (ADR 0005), and now `closed_at` as the date after `closed_by`;
  3. **fields**: values the destination doesn't hold natively, in the order of the tables below;
  4. **relations** (ADR 0007, as amended below).
- **The reactions footer** comes last, after the collapse if there is one. One line, counts per emoji key in the source's order, shown only when there is at least one reaction. ADR 0004 already says it refreshes only when something else changes the object.
- **The collapse** wraps a minimized comment's source text (Comment, below).
- **Strait finds its blocks by position, never by searching the text.** The header is at the start, the collapse and the footer at the end, and their extent is known from the expected rendering. Source text may contain a literal `<!-- strait:reactions -->` or `<!-- /strait -->`, so a marker found anywhere else means nothing. Neutralisation never applies inside a block's own lines and never yields `<!-- strait:` (ADR 0011).
- **Read before write is safe in H1,** because it compares the whole body with the expected rendering, all blocks included (ADR 0002). H2's return path, which removes all three blocks (ADR 0007), depends on the position rule.
- **A change to a rendered field rewrites the body** and adds a body version on the replica, as an assignment change does (ADR 0005).

### Text after the source text

The footer and the collapse's closing tag come after the source text, and a source text that ends inside an open construct would swallow them: an unclosed fence or HTML comment, an open HTML block or `<details>`, or an unmatched `</details>` that closes the collapse early and lets spam out. The header can't be swallowed, because it comes first.

- **The source connector's `parse` reports whether the text is closed** (amends ADR 0011): nothing left open at its end, and no unmatched `</details>`. It already tracks positions (ADR 0007).
- **When the text isn't closed:**
  - the reactions line moves to the end of the header block, after relations;
  - a minimized comment's source text goes inside the collapse as a fenced code block, with a fence longer than any backtick run in it (ADR 0007's technique). Nothing inside a fence is parsed, so the collapse holds by construction. It is recorded as degraded, per object.
- **The conformance kit proves both forms on each destination,** with bodies that end in an unclosed fence, an unclosed HTML comment and an open `<details>`, and with a body containing `</details>`. It also proves that the blank line after `<summary>` makes the source text render as Markdown, and that a source body containing forged markers (`<!-- strait:attribution -->`, `<!-- strait:reactions -->`, `<!-- /strait -->`) neither moves nor hides a Strait block.

## Scope of the tables

GitHub.com is the only source in the milestone, and the engine never writes a field the source connector can't read (ADR 0004). So the tables list only fields GitHub fills in. Cells for `due` and `start` on issues, a milestone's `start`, a release's `milestones`, `reply_to`, `internal`, `confidential`, label `archived` and `exclusive`, and link assets come when another forge becomes a source. Fields settled elsewhere point to their ADR.

## Repository

| Field | GitLab | Forgejo |
| --- | --- | --- |
| `name`, `path` | Native; derived path when invalid, degraded when taken (ADR 0009) | Same |
| `description`, `default_branch` | Native | Native |
| `topics` | Native | Native; a topic Forgejo's validation refuses is degraded, per object. The kit pins its limits |
| `homepage` | Not held: signposting owns the field (ADR 0002). _Amended after [the milestone spec](../spec/README.md): not held because a project has no website field._ | Not held: signposting owns the field (ADR 0002) |
| `visibility` (fail-closed) | Mapped and capped by the ceiling (ADR 0009) | Same |
| `archived` | Native with Owner; not held under Maintainer (ADR 0010) | Native |
| `template` | Not held: GitLab has no per-project template flag | Native |
| `fork_of` | Degraded, per object (ADR 0009) | Same |
| `features` | Not held: replica settings follow policy (ADR 0009, ADR 0011) | Same |
| `object_format` | Not provisioned when it can't be hosted (ADR 0009) | Same |
| `created_at` | Not held | Not held |

## Issue

| Field | GitLab | Forgejo |
| --- | --- | --- |
| `number` | ADR 0006, ADR 0010 | ADR 0006 |
| `title` | Native. A title longer than GitLab accepts is cut, with an ellipsis, and the full title is the first item on the fields line: rendered | Same, at Forgejo's limit, which the kit pins |
| `body` | Rendered (ADR 0007) | Same |
| `author` | Rendered: header (ADR 0005) | Same |
| `state` | Native | Native |
| `close_reason` | `completed`: native (a plain close). `not_planned`, `duplicate`: rendered, "Closed as not planned", "Closed as duplicate" | Same |
| `closed_by` | Rendered: header (ADR 0005) | Same |
| `closed_at` | Rendered: header, after `closed_by` | Same |
| `created_at` | Native with Owner. Otherwise rendered: header (ADR 0005), and the missing role is recorded once per scope (ADR 0010) | Rendered: header (ADR 0005) |
| `updated_at` | Dropped | Dropped |
| `locked`, `lock_reason` | Rendered: "Locked as too heated", or "Locked" with no reason. With ADR 0002's lock protection on, the default, every copy is locked anyway. With it off, `locked` is also native | Same. Forgejo's lock call requires a reason. Under the lock protection, Strait's own lock carries a fixed signposting reason, "Replica: comment on the source". With the protection off and the source locked, it carries GitHub's reason. Strait never relocks to change a reason |
| `assignees` | Rendered: header (ADR 0005) | Same |
| `labels` | Native | Native |
| `milestone` | Native. A milestone with no copy here is rendered: "Milestone: v1.0". _Amended by [An issue in a closed milestone](#an-issue-in-a-closed-milestone-amendment): so is one already closed here when the issue comes to it._ | Native. A milestone with no copy here is rendered, as on GitLab |
| `issue_type` | Rendered: "Type: Bug". Every copy is a plain issue | Same |
| `reactions` | Rendered: footer | Same |

- **Fields line order:** full title, type, close reason, lock, milestone.
- **Why `issue_type` is never native:** GitLab's types behave differently. A task must be a child, an incident has its own UI, the issues API changes a type only among issue, incident and test_case, and a type the role can't create is dropped silently. Forgejo has none. GitHub's types are defined per organization, so no mapping table could be fixed in the connector either.
- **Why lock reasons aren't native on Forgejo:** changing one means unlock then lock, two writes with an unlocked window in between, and Forgejo exposes the reason only in a timeline comment, so read before write (ADR 0002) can't verify it. GitLab has no reason field.
- **Why close reasons aren't native:** neither destination has one on Free. GitLab Premium's "Won't do" and "Duplicate" are work item statuses, group-only and configurable.

## Relations

In the milestone, **no relation is written natively on either destination.** GitHub produces `parent`, `blocks` and `duplicate_of`. _Amended after [the milestone spec](../spec/README.md): and `relates_to`, which [ADR 0008](0008-change-detection.md#relations) reads from `relatesTo`._

- **`parent`:** no tier of GitLab and no Forgejo version lets one issue be the child of another.
- **`blocks`:** GitLab needs Premium for the top-level group (GitLab.com Free answers `403`), and a tier change would force a bulk rewrite between native links and text with no source change behind it. Forgejo refuses to close an issue with open blockers (`412`), which GitHub allows.
- **`duplicate_of`:** GitLab sets it only through the `/duplicate` quick action, which also closes the issue and adds a `relates_to` link, and Strait never writes a command into a body (ADR 0007). Forgejo has none.
- **`relates_to`:** _Added after [the milestone spec](../spec/README.md)._ GitLab Free has a native "relates to" issue link that means the same, but it stays text. The milestone writes no relation natively, and a relation one of whose ends isn't copied can only be text (ADR 0007). A native `relates_to` would mix the two forms on one replica depending on what is copied, and the same relation would move between native and text as its ends are copied or removed. Forgejo has no equivalent.

Each is a line in the header block's relations line, as ADR 0007 renders a relation whose other end is missing:

| Kind | `from` end shows | `to` end shows |
| --- | --- | --- |
| `parent` | "Sub-issue of #7" | "Sub-issues: #9, #10" |
| `blocks` | "Blocks #12" | "Blocked by #4" |
| `duplicate_of` | "Duplicate of #3" | Nothing |
| `relates_to` (_added after [the milestone spec](../spec/README.md)_) | "Relates to #N" | "Relates to #N" |

- **Both ends copied:** both ends show their line, as GitHub shows both. The target is a native reference (ADR 0007).
- **One end copied:** that end shows its line, with the target in ADR 0007's link form.
- **`duplicate_of` shows on the duplicate only.** The native reference makes the destination add a cross-reference note on the original, which is ADR 0007's autolink parity and matches GitHub's `marked_as_duplicate` event on the target.
- **A documented rendering, never a degradation.** Adding or removing a relation rewrites the bodies that show it (ADR 0007).

## Comment

| Field | GitLab | Forgejo |
| --- | --- | --- |
| `body` | Rendered (ADR 0007) | Same |
| `author` | Rendered: header (ADR 0005) | Same |
| `created_at` | Native with Owner. Otherwise rendered: header (ADR 0005), and the missing role is recorded once per scope (ADR 0010) | Rendered: header (ADR 0005) |
| `updated_at` | Dropped | Dropped |
| `minimized` | Rendered: the collapse | Same |
| `reactions` | Rendered: footer | Same |

- **The collapse** reads "Hidden on the source as off-topic". The attribution header stays outside it, so the credit stays visible, and a blank line follows `<summary>`. Spam and abuse stay folded on the replica, and the text is kept for backups and the exit plan.
- **Canonical reasons** follow the model's snake_case: `spam | abuse | off_topic | outdated | resolved | duplicate | low_quality` (amends ADR 0004). The GitHub connector maps both of GitHub's spellings, REST's kebab case and GraphQL's enum. The enum is open (ADR 0012), so an unknown reason prints as it arrives.

## Release

| Field | GitLab | Forgejo |
| --- | --- | --- |
| `tag` | Native, through the Git sync (ADR 0009) | Same |
| `name`, `body` | Native; body rendered (ADR 0007). _Amended after [#138](https://github.com/strait-sync/strait/issues/138): a name longer than GitLab accepts is cut as an issue's `title` is, and the full one is the first item on the fields line: rendered._ | Same, at Forgejo's limit |
| `author` | Rendered: header (ADR 0005) | Same |
| `draft` (fail-closed) | No draft reaches a replica (ADR 0004) | Same |
| `prerelease` | Rendered: "Pre-release" | Native |
| `latest` | Degraded, per object, when GitLab's latest (newest `released_at`) differs from the source's | Degraded, per object, when Forgejo's latest (newest non-draft, non-prerelease release by its date) differs from the source's |
| `published_at` | Native (ADR 0004) | Degraded; the header carries it (ADR 0004) |
| `assets` | Below | Below |

- **Fields line order:** full title, pre-release, then asset labels on Forgejo. _Amended after [#138](https://github.com/strait-sync/strait/issues/138): the full title comes first, as on an issue's._
- **Why a name is cut:** _Added after [#138](https://github.com/strait-sync/strait/issues/138)._ GitLab refuses a release whose name is longer than 255 code points, and its assets are lost with it; Forgejo answers `201` and stores the name cut at 255 bytes, with nothing on the replica to say so. Both are the limits they hold an issue's title to, measured on GitLab CE 19.6.3 and Forgejo 17.0.3.
- **Why not a name suffix for `prerelease`:** the name stays the source's. GitLab may then make a newer prerelease its latest, which GitHub never does; `latest` reports it.

### Assets

| Field | GitLab | Forgejo |
| --- | --- | --- |
| bytes | A project upload, plus a release link to it | A release attachment |
| `name` (the file name) | The upload's file name, and `direct_asset_path` = `/<name>` when it fits GitLab's 128 characters and pattern | `name`, so download URLs keep GitHub's shape (`/releases/download/<tag>/<name>`) |
| `label` | The link's `name` when set, otherwise the file name. Link names are unique per release: on a duplicate, the file name, and the label is degraded, per object | Rendered on the fields line: "Assets: app-linux.tar.gz (Linux build)", for assets that have a label |
| `content_type` | Dropped: GitLab derives it from the bytes | Not held: a Forgejo asset has no content type |
| `size`, `digest` | Dropped: the destination derives them from the bytes | Same |
| `created_at` | Not held | Not held |

- **GitLab link:** the absolute id-based upload URL, `/-/project/<id>/uploads/<secret>/<file>` (the upload's `full_path`, returned since GitLab 17.1). The id-based route looks the project up by id, so it survives renames and transfers. The path-based route answers `404` for uploads recorded as version 2, which new uploads are (code reading); the kit proves which form works. `link_type` is `other`.
- _Added after [the milestone spec](../spec/README.md)._ **GitLab body attachments** link to the same id-based `full_path` as release assets. An attachment embedded in an issue's or comment's body is a project upload, and the rewritten body links to its `/-/project/<id>/uploads/<secret>/<file>` URL, for the same reasons: it survives renames and transfers, and it avoids the path-based route's `404` for version-2 uploads. It needs GitLab 17.1, which returns `full_path`. Below 17.1 the attachment keeps its source link, degraded, recorded once per capability scope. The kit proves the form.
- _Added after [the milestone spec](../spec/README.md)._ **Forgejo body attachments** link to the attachment's `browser_download_url`, `/attachments/<uuid>`. An attachment embedded in an issue's or comment's body is uploaded to that issue's or comment's attachment list, and the rewritten body links to it by uuid, which survives renames and transfers. The URL's host is the instance's configured origin ([ADR 0003](0003-rust-for-engine-and-core-connectors.md#consequences)'s origins), never the `ROOT_URL` Forgejo puts in the response. The kit proves the form, and that on a private replica the URL is refused without access to the repository. Release assets keep `/releases/download/<tag>/<name>` (above).
- **The GitHub connector reads assets through REST,** since GraphQL has no `label`.
- **Costs, written down:**
  - **100 MiB is GitLab's file limit** for uploads, on GitLab.com and by default on self-managed. Under ADR 0009's rule for an asset over a destination's file limit, a larger asset isn't copied and is degraded, per object. For release binaries this will be common.
  - **On a private replica, a token can't download the asset.** GitLab's upload URLs don't accept tokens, so only a person signed in who can view the project downloads it. Inferred from two docs pages, not tested on a live instance; the kit checks it. A stated limit.
  - **Deleting the bytes** (ADR 0013) needs Maintainer and GitLab 17.2 or later.

## Label

| Field | GitLab | Forgejo |
| --- | --- | --- |
| `name` | Native; `::` converted (below) | Native |
| `color`, `description` | Native | Native |

- **`::` on GitLab.** On Premium, `scope::value` labels are exclusive: adding a second `priority::…` to an issue silently removes the first, which GitHub allows. The GitLab connector writes `::` in a label name as `:`, U+200B, `:`, which displays the same and isn't parsed as a scope, whatever the tier. It maps the sequence back to `::` on read, or read before write would see drift on every such label forever, and H2's return path needs the inverse. Degraded, per label. The kit proves GitLab accepts the name and doesn't scope it. The docs say that filtering by `priority::high` on a replica finds nothing.
- **Forgejo:** names with `/` are safe, because Strait never sets `exclusive`.

## Milestone

| Field | GitLab | Forgejo |
| --- | --- | --- |
| `number` | Not held: GitLab assigns it | Not held: Forgejo addresses milestones by id |
| `title` | Native. A title an ancestor group's milestone already uses is a rejected object: [ADR 0015](0015-rejected-objects.md). _Decided in [ADR 0015](0015-rejected-objects.md): a `validation` rejection; issues are written without the milestone._ | Native |
| `description` | Native | Native |
| `state` | Native. _Amended by [An issue in a closed milestone](#an-issue-in-a-closed-milestone-amendment): a milestone is created open, and closed once its issues are in it._ | Native |
| `due` | Native | Native; a cleared due date is written as Forgejo's 9999-12-31 "no date" value (converted) |
| `created_at` | Not held | Not held |
| `updated_at` | Dropped | Dropped |
| `closed_at` | Not held: GitLab has no closed date, and milestones have no Strait header | Degraded: Forgejo records the time Strait closes it |

Milestones are created at project level on GitLab (ADR 0004).

### An issue in a closed milestone (amendment)

_Added after [#134](https://github.com/strait-sync/strait/issues/134)._ GitLab ignores a closed milestone put on an issue: it answers `200` or `201`, and leaves the issue in the milestone it had, or in none. Even the milestone an issue is in is lost that way, when it is taken off the issue and put back. An issue stays in a milestone that closes after it, and an edit that doesn't name the milestone leaves it there. Measured on GitLab CE 19.6.3; Forgejo 17.0.3 takes a closed milestone. Most issues of an old repository are in one, and each would lose it at the first copy. So, on a destination that takes no issue in a closed milestone:

- **Its connector says so,** as the capability `issue.closed_milestone`, not held, for the reason `forge`: no version, role or setting would change it. _Amended after [#146](https://github.com/strait-sync/strait/issues/146): GitLab takes a closed milestone from 19.8 on, so its connector says so below that version alone, for the reason `version`, and 19.8 keeps Forgejo's order. The probe that finds an instance upgraded to it has the issues that named a closed milestone on their fields line put in it, and a milestone that waited for its issues is closed._ The engine knows no forge by name, and a destination whose connector doesn't list it, as Forgejo's, keeps its order and its copies.
- **A milestone closed at the source is created open and closed after its issues.** Its copy stays queued until it is closed, so a run stopped in between leaves the closing to the next one, which finds the issues where they are. Only the closing waits: its title, description and due date are written at once, so that a title it leaves is free for the milestone that takes it. One created or edited, and not read back, is read before the issues; as long as it can't be, it isn't closed.
- **The closing waits for the issues still to be written.** While some are to be created, any of them may belong to any milestone, so every closing waits: during a first copy that takes days, the milestones closed at the source are open on the replica, and so they are while the source's list of issues can't be read whole. A create that failed holds them too: issues are created in order, and those after it wait with it. An issue whose update failed holds its own milestone alone. None is held by an issue that may never land: one the destination refused (ADR 0015), one deleted at the source, or one that has a copy and that the source doesn't serve, which would hold it for ever once the first copy is done. That last one names its milestone on the fields line if it comes to it once it is closed.
- **An issue that comes to a milestone closed on the replica names it on the fields line,** "Milestone: v1.0", as for a milestone with no copy, and is in no other. So does one that someone took out of it on the replica: the correction can't put it back. Strait reads a copy before it decides, so an issue that is in the milestone stays in it.
- **A milestone reopened at the source takes them back.** Once its copy is open, the issues that named it on their fields line are written again below every source change, as render dependencies are (ADR 0006), and are in it from then on. When it closes again before they were, the closing waits for them.
- **Copies written before this rule** lost their milestone, and it is closed now: they name it on the fields line. Reopening each milestone on the replica for the time of a write would put them back in it, and show every reader of the replica a milestone that opens and closes, with an event for each.

On every destination, **an update sends an issue's milestone only when it changed**, compared with the copy read just before the write (ADR 0002). The written fingerprint covers the milestone all the same.

One case is left: a milestone open at the source that someone closed on a GitLab replica. Until Strait corrects it, an issue put in it stays out, with a `degraded` entry, and the issue's next change puts it in.

## Amendments to earlier ADRs

- **ADR 0002, locking every synced issue.** On Forgejo, the protection's lock carries a fixed signposting reason, "Replica: comment on the source". GitHub's lock reason is passed only when the protection is off and the source issue is locked.
- **ADR 0004, "Degraded, never silent".** A loss caused by a destination's capabilities is recorded once per capability scope, when the capability is set or changes. A loss that depends on the object's value is recorded per object. Documented renderings are never recorded per object.
- **ADR 0004, Issue.** GitHub's issue `status` (public preview: `Draft, Backlog, Todo, In progress, In review, Done, Not planned, Duplicate`) is left out of model v1. A minor version admits it as `status: { name, category }` once GitHub makes it generally available (ADR 0012 lets a minor version add a field that isn't fail-closed). `state` and `close_reason` carry what it means for a closed issue; the open-side position is lost meanwhile. GitHub returns the duplicate target through GraphQL only.
- **ADR 0004, Comment.** `minimized` takes the snake_case values above.
- **ADR 0005, header.** The second line also carries `closed_at`, a third line carries fields, and relations come fourth (ADR 0007). Reactions have their own footer block.
- **ADR 0006, sync log.** An entry may name a capability scope instead of an object.
- **ADR 0007, relations.** Both ends copied: no relation is written natively in the milestone, and both ends show their line. "Duplicate of" shows on the duplicate only.
- **ADR 0007, Strait's header block.** It is one of Strait's blocks, with the reactions footer and the collapse, all found by position against the expected rendering, never by searching the text. The return path removes all three; a fenced collapse is restored from the base snapshot, like any ambiguous inverse.
- **ADR 0009, a release asset over a destination's file limit.** GitLab's limit is 100 MiB, for project uploads.
- **ADR 0011, `parse`.** It also reports whether a text is closed.
- **ADR 0011, write results.** A field the read-back finds dropped or changed downgrades the capability for its scope, and is recorded once per scope. Only a value-dependent drop is degraded per object.
- **ADR 0011, capabilities.** The manifest states each capability's scope, a container probe reads finer scopes, and an outcome downgrades a capability for its scope, not for the whole instance and credential.
- **ADR 0011, `#<!-- -->1`.** It is never applied inside any of Strait's blocks.
- **ADR 0011, conformance kit.** It also checks that every Strait block survives a write and a read back with its markers, the text-after-source cases above, forged markers in a source body, GitLab's `::` conversion, the upload URL form, and a token download from a private GitLab replica.
- **ADR 0013, asset bytes.** On a GitLab replica they are project uploads, deleted by id.

## Considered options

- **Synthetic labels** (`type::Bug`, `prerelease`). Filterable, but they are objects with no origin, can collide with native labels, and complicate ADR 0013's label rules. A user extension can map types to labels later.
- **Native features that look alike:** GitLab tasks and incidents for issue types, epics or tasks for sub-issues, Premium statuses for close reasons. They behave differently.
- **Native Forgejo `blocks`, with a write order** (drop the dependency, close, add it back). Three writes with no transaction and a wrong state in between, a `500` on a cycle or a duplicate, and a per-repository switch plus read access on the blocker's repository.
- **Native GitLab `blocks` on Premium in the milestone.** The only native relation tied to a tier (_amended after [the milestone spec](../spec/README.md): GitLab Free's `relates_to` could be written natively too, below_). After the milestone.
- **The `/duplicate` quick action.** Strait never writes a command into a body.
- **Native GitLab `relates_to` in the milestone.** _Added after [the milestone spec](../spec/README.md)._ GitLab Free links issues as "relates to", with the same meaning as GitHub's. But no relation is native in the milestone, a relation with one end not copied can only be text, so native links would mix forms depending on what is copied and move a relation between forms as its ends are copied or removed, and Forgejo has no equivalent. After the milestone, with native GitLab `blocks`.
- **The generic package registry for GitLab assets.** ADR 0009 turns it off on replicas, and a project owner turning it off breaks every link. Its 5 GB file limit doesn't outweigh that.
- **Links to the source's assets.** They break the exit plan and private repositories, as for attachments (ADR 0004).
- **A name suffix for prereleases.** It changes the release's name.
- **Reactions in the header.** Noise above every comment; GitHub shows them below the body.
- **Not syncing minimized comments, or a header line only.** The first loses text, the second unfolds spam.
- **Lock reasons native on Forgejo.** An unlocked window on each change, and no way to verify the reason.
- **Recording every capability loss on every write.** The same entry on every object fills the sync log.

## Horizon check

- **H2 (N-to-N, two-way):** kept open.
  - Rendered fields live in marked blocks that the return path removes; the base snapshot restores the fenced collapse, as for any ambiguous inverse (ADR 0007).
  - A field a destination doesn't hold is unreadable there, so as a source that destination never clears it elsewhere (ADR 0004).
  - The `::` conversion is reversed on read.
  - Text relations don't flow back: two-way relations need native ones, and native GitLab `blocks` waits for after the milestone (_amended after [the milestone spec](../spec/README.md):_ and so does native GitLab `relates_to`), on the capability-scope mechanism above.
- **H3 plugins:** kept open. Rules come from capabilities and their scopes, which a plugin declares in its manifest and probe, and the engine renders every block.
- **H3 interconnection:** kept open. Capabilities are per scope and per destination.
- **H3 point-in-time backups:** served. Rendered fields keep their values on the replica.

## Not covered

- **A milestone title an ancestor group already uses, and other objects a destination rejects:** [ADR 0015](0015-rejected-objects.md). _Decided in [ADR 0015](0015-rejected-objects.md)._
- **How the status output shows capability records and degradations:** [ADR 0016](0016-observability.md). _Decided in [ADR 0016](0016-observability.md)._
- **Native GitLab `blocks` on Premium:** after the milestone. _Amended after [the milestone spec](../spec/README.md): and native GitLab `relates_to`, on Free._
- **GitHub's issue `status`:** when GitHub makes it generally available.
- **Cells for fields GitHub doesn't fill in:** when another forge becomes a source.
