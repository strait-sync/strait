---
status: accepted
---

# The canonical model: source-faithful snapshots with origins

Connectors translate each forge's objects to and from one canonical model. A canonical object is a **snapshot** of an object's current state. It is **faithful to its source**: it carries every field that passes an admission rule, even when only one forge has that field. Destinations write what they can, and report what they can't hold as **degraded**, except for **fail-closed fields**, which never lose a restriction: a destination holds them exactly or more strictly, or the object isn't synced. Every object carries an **origin** keyed on the most stable identifier its forge offers, so a move or a rename never passes for an edit. Plugins will speak this model (H3), so it is a versioned, schema-first contract from the start, with a slot for typed namespaced fields reserved but empty.

## Shape

- **Snapshots, not operations.** A connector reads and writes whole objects, and the engine compares them with its sync state. No forge exposes reliable operations: GitHub's timeline has no event for body edits, and Forgejo's records only title changes (prototype).
- **The sync state keeps the last synced snapshot of each object**, not only a fingerprint of it. H2 detects concurrent changes with a per-field three-way merge, and that needs the base values. The snapshot holds people's text, so it is purged with its object, and weighed against data minimisation, by the sync-state ticket. If [ADR 0006](0006-sync-state.md) can't keep it, the H2 door closes, and that ADR must say so. _Amended by [ADR 0006](0006-sync-state.md): H1 keeps no base snapshots; a base is captured when an object starts syncing two ways._
- **Source-faithful superset.** The model doesn't reduce objects to what every forge has. Approximation happens at the destination edge, never in the model.
- **Degraded, never silent.** When a destination can't hold a field or an object exactly, Strait writes an approximation or nothing, and records it in the sync log. This includes fields a destination connector doesn't know because they arrived in a newer model version. _Amended by [ADR 0014](0014-destination-rules.md): a loss the destination's capabilities cause is recorded once per capability scope, when the capability is set or changes; a loss that depends on the object's value is recorded per object; a documented rendering is never recorded per object._
- **Fail-closed fields never lose a restriction.** A fail-closed field limits who can see an object. A destination may hold it exactly or approximate it more strictly (a repository's `internal` becomes `private`), but never more loosely. If neither is possible, the object isn't synced. Fail-closed fields: an issue's `confidential`, a comment's `internal`, a repository's `visibility`, a release's `draft`. Forgejo has no confidential issues and no stricter equivalent for one issue, so a confidential issue never reaches a Forgejo replica. No destination holds a draft in H1, so a draft release reaches no replica until it is published (Release, below). When a fail-closed field changes at the source so that a destination can no longer hold it exactly or more strictly, the object's copy there is removed as for a source deletion ([ADR 0013](0013-source-deletions.md) decides between deleting and a stub), but the object isn't a tombstone (ADR 0006); ADR 0009's reconciliation queues any such copy that remains. What a replica's visibility should be is a policy for [ADR 0009](0009-organization-lifecycle.md). _Amended after the decision on release dates ([Release](#release)): `draft` added, before any model version is released, so ADR 0012's rule that a minor version never adds a fail-closed field isn't broken; copies a fail-closed field no longer allows are removed._ _Amended by [ADR 0013](0013-source-deletions.md): removing means a stub for an issue and a deletion for every other kind; an issue's stub is rewritten from the source when the field loosens again._
- **Incomplete objects are never propagated.** A connector never returns an empty value for something it failed to read (permissions, interrupted pagination, an API error). It fails the object or marks it incomplete. This matters most for lists, where absent, `null` and empty all mean empty.

## Admission rule

A field enters the core model only if all four hold:

1. **A person sets it**, or it records something a person did, and the forge doesn't derive it. This excludes counters, rendered output (`description_html`), links (`_links`, `references`), per-viewer state (`subscribed`) and import markers (`imported_from`).
2. **It can be read** through the API of at least one supported forge, with the token Strait holds.
3. **Its meaning holds without any one forge.** The schema defines it in forge-neutral terms, with a documented mapping for each forge, "no equivalent" included.
4. **Losing it would harm a use case:** backup, exit plan, migration, or H2's way back.

A field that passes 1, 2 and 4 but means something on only one forge (GitLab's `severity` for incidents) goes to a namespaced field or is left out. Every object below lists what it leaves out, so each exclusion is a recorded decision.

## Namespaced fields

Every object has a reserved `namespaced_fields` slot: `{ "<namespace>/<name>": { version, value } }`. The name avoids "extension", which the glossary reserves for user extensions.

- **A namespace belongs to one party:** `gitlab`, `forgejo`, or a plugin's id. The owner publishes the schema and version of each namespaced field.
- **The engine carries namespaced fields without interpreting them.** A destination connector that doesn't declare one reports it as degraded.
- **Graduation:** a namespaced field that a second forge adopts becomes a core field in a minor version, with an upgrade step.
- **Empty in H1.** No core connector writes to it. How the engine validates their schemas is for [ADR 0011](0011-connector-protocol.md). _Decided in [ADR 0012](0012-schema-and-model-evolution.md): owners publish self-contained schemas in their manifests, the engine validates each value at the wire, and plugin namespaces are reverse domain names._

The user-extension point (still unspecified) may attach here too.

## Contract and versions

- **Schema-first.** The model is defined in a language-neutral schema, and the Rust types are derived from it (ADR 0003). The format is chosen by [ADR 0011](0011-connector-protocol.md). It is Apache-2.0, like the protocol (ADR 0001). _Decided in [ADR 0012](0012-schema-and-model-evolution.md): JSON Schema 2020-12 in a restricted profile, Rust generated with typify; the model has its own version, apart from the protocol and control messages._
- **One model version, semver.** Adding an optional field is a minor version. A reader doesn't fail on a field it doesn't know, but a destination that can't write it reports it as degraded. Objects stored at an older version go through an explicit upgrade step, as Terraform does with `UpgradeResourceState`. _Amended by [ADR 0012](0012-schema-and-model-evolution.md): a minor version never adds a fail-closed field nor a value to one; enums are open, and an unknown value in a fail-closed field means the object isn't synced. Each major also ships a downgrade step, for destinations on the previous major._

## Values

- **No value, unsupported, not read.**
  - **No value:** `None`, or an empty list. For lists, absent, `null` and empty are the same.
  - **Unsupported:** each connector declares, per forge instance, which fields of each object it can read and which it can write. Support varies with tier, role and version (GitLab silently drops `iid` without Owner), so it lives in capabilities, not in each value. The engine never writes a field that the source connector doesn't declare readable, so GitHub having no due date never clears a due date on GitLab. The declaration format is for the connector interface ADR. _Amended by [ADR 0012](0012-schema-and-model-evolution.md): on writes, unsupported is expressed by a field mask; the declaration is the probe of [ADR 0011](0011-connector-protocol.md)._
  - **Not read:** the object is incomplete (above).
- **Time.** Instants are UTC: RFC 3339 on the wire, `jiff::Timestamp` in Rust. Connectors convert at the boundary (octocrab uses `jiff`, forgejo-api uses `time`). Fingerprints truncate to seconds, so a different precision is never a change. Calendar dates (due and start dates) are civil dates. GitHub's milestone `due_on` is a timestamp that the UI treats as a date: the GitHub connector pins that conversion, and the conformance kit tests it.
- **Text.** Bodies and descriptions are the source's raw text plus a dialect tag (`gfm`, `glfm`, `forgejo`). References, mentions and quick-action escaping are handled at render time on each destination, by the sync-state ticket.
- **Actor.** `{ instance, id, login, url, kind: user | bot | ghost }`. No email, display name or avatar (legal research note, private). `ghost` covers GitHub's re-attribution of deleted users. Linking one person across forges is for [ADR 0005](0005-attribution-as-text.md).
- **Emoji.** The key is the Unicode emoji sequence, with variation selector U+FE0F removed. Skin-tone variants stay separate keys: folding them into the base emoji would be an approximation, and approximations belong at the destination edge. Connectors map their shortcodes to it (GitHub `+1`, GitLab `thumbsup`). A custom emoji has the key `custom:<name>`; a destination without it reports it as degraded.
- **Git object ids.** `{ format: sha1 | sha256, hex }`.

## Identity

- **Origin = (forge instance, object kind, native key).** Object kind is part of the key because ids are per kind.
- **A forge instance has an id that Strait assigns.** Its base URL is an attribute and can change.
- **The native key is the most stable identifier the forge offers:**
  - **A global immutable id when there is one:** a GitHub issue's `id`, never its `number`; a GitLab issue's `id`, never its `iid`; a repository's id, never its path.
  - **Otherwise, the parent's origin plus a natural key:** a GitLab release is (project origin, tag name), since GitLab's REST API gives releases no id; a branch or tag is (repository origin, full ref name); a GitLab upload is (project origin, secret). Renaming a ref, or the tag of a GitLab release, is a delete plus a create.
- **Numbers are ordinary fields.** GitHub's `number`, GitLab's `iid` and Forgejo's index all go in `number`.
- **Ids are unique per kind on an instance.** Checked in GitLab's schema: group and project milestones share one table and one sequence, and so do labels (`milestones`, `labels`), so `id` alone is unique.
- **Scope is a reference to the owning container**, a repository or an organization, not part of the key. Strait's organization is a GitHub organization, a GitLab group or a Forgejo organization. GitLab's new organization level, above top-level groups, isn't modelled in H1. It can become another container kind later without a major version.
- **Tombstones and succession.** When an origin no longer exists at its forge, it becomes a **tombstone**. If the object moved, the tombstone names its successor's origin.
  - **On every forge that can move an issue, the move creates a new object.** On GitHub a transfer gives the issue a new `id`, `node_id` and number, and its comments new ids. That comes from two live samples; GitHub doesn't document it. GitLab's move creates a new issue and new notes, and sets `moved_to_id` on the closed original. Forgejo can't move issues.
  - **References resolve through the successor**, so rewritten references follow a moved issue. A successor outside the sync is referenced fully qualified.
  - How a transfer is detected, and what destinations do with one, belong to other tickets (below).

## Objects

The model defines more objects than the first milestone syncs; the milestone's object list lives in the spec. Each object below also has `origin` and `namespaced_fields`.

### Organization

`path`, `name`. It is the parent of repositories and the owner of organization-scoped labels and milestones. The milestone doesn't sync organization metadata.

### Repository

- **Core:**
  - `name`, `path`, `description`, `homepage`, `topics`
  - `visibility: public | internal | private` (fail-closed)
  - `default_branch`, `archived`, `template`
  - `fork_of` (an origin, possibly outside the sync)
  - `features: { issues, wiki, … }`, `object_format: sha1 | sha256`, `created_at`
- **Left out:** detected licence and language (derived), `pushed_at` (a change-detection signal, not state), GitHub custom properties, stars, watchers.
- **Homepage on replicas:** ADR 0002's signposting overwrites a replica's website field, so `homepage` is reported as degraded there. _Amended by [ADR 0014](0014-destination-rules.md): not held, recorded once per capability scope._

### Branch and tag

- **Branch:** `name`, `target`.
- **Tag:** `name`, `target`, `annotated`.

Git data moves through the `git` CLI (ADR 0003), so the model has no commit, tree or tagger objects. Branch protections are left out.

### Issue

- **Core:**
  - `number`, `title`, `body`, `author`
  - `state: open | closed`, `close_reason: completed | not_planned | duplicate`, `closed_by`
  - `created_at`, `updated_at`, `closed_at`
  - `locked`, `lock_reason`
  - `assignees`, `labels`, `milestone`
  - `due`, `start` (dates)
  - `confidential` (fail-closed)
  - `issue_type` (a name: GitHub's types are defined per organization, GitLab's are work item types)
  - `reactions`
- **Left out:**
  - counters (`merge_requests_count`, `blocking_issues_count`, `task_completion_status`, `task_status`, `has_tasks`), and `upvotes` and `downvotes`, which `reactions` covers
  - `time_stats` and `weight` (GitLab-only planning; candidates for namespaced fields)
  - `severity` and `service_desk_reply_to` (GitLab-only)
  - pinned state, `author_association` (derived), `imported` and `imported_from`, `description_html`, `references`, `_links`, the deprecated singular `assignee`
  - `moved_to_id`, which becomes a tombstone's successor
  - GitHub's `status` (public preview: `Draft, Backlog, Todo, In progress, In review, Done, Not planned, Duplicate`). A minor version admits it as `status: { name, category }` once GitHub makes it generally available; `state` and `close_reason` carry what it means for a closed issue. _Added by [ADR 0014](0014-destination-rules.md)._

### Relation

`{ kind, from, to }`, keyed by (kind, from, to), stored once as an object of its own.

| Kind | `from` | `to` |
| --- | --- | --- |
| `parent` | child | parent |
| `duplicate_of` | duplicate | original |
| `blocks` | blocking issue | blocked issue |
| `relates_to` | the issue whose origin sorts first | the other |

- **Origin and authority follow `from`.** No forge gives a relation an id of its own. Its origin is on the `from` object's forge instance, with the native key (kind, `from` origin, `to` origin). Under ADR 0002, its authority follows the repository of its `from` end.
- **Reverse views are computed, never stored.** "Blocked by" and "children" are examples. GitHub's `blocked_by` is read from the blocked side, and the connector turns it into `blocks`.
- **A relation isn't held on an issue.** On an issue, a link would be lost whenever the holding side is out of scope or fail-closed while the other side syncs. Each destination decides how to render a relation one of whose ends it doesn't have.

### Comment

- **Core:**
  - `body`, `author`, `created_at`, `updated_at`
  - `reply_to` (GitLab discussion threads; never set from GitHub)
  - `minimized` (a reason: spam, off-topic, outdated…) _Amended by [ADR 0014](0014-destination-rules.md): `spam | abuse | off_topic | outdated | resolved | duplicate | low_quality`, an open enum._
  - `internal` (GitLab internal notes; fail-closed)
  - `reactions`
- **Left out:**
  - **Timeline events and system notes** ("labeled", "closed", "renamed", "referenced from commit"). No forge lets a client write them, because each forge generates its own when Strait acts. The snapshot keeps the final state and `closed_by`. For point-in-time backups, this is a known limit (see the Horizon check).
  - `commands_changes`, the note `type` (diff notes belong to merge requests), `imported_from`, `project_id`, `author_association`.

### Reactions

Counts per emoji key, on issues and comments, with no actors. No forge lets Strait react on someone else's behalf, so on destinations they can only be text. GitHub doesn't bump `updated_at` for a reaction, so copied counts refresh only when something else changes the object. The docs say so. _Amended by [ADR 0011](0011-connector-protocol.md): the engine renders them as text._ _Amended by [ADR 0014](0014-destination-rules.md): in a reactions footer, or at the end of the header block when the source text isn't closed._

### Release

- **Core:**
  - `tag` (a reference to the tag's origin), `name`, `body`, `author`
  - `draft` (fail-closed), `prerelease`, `latest` (GitHub's `make_latest` is a choice a person makes)
  - `published_at`: when the release is or was made public; empty for a draft
  - `milestones` (GitLab links releases to milestones)
  - `assets`
- **`published_at` per forge.** _Amended after the decision on release dates: the release's only date; `created_at` is left out (below)._
  - **GitHub:** `published_at`, read as empty whenever `draft` is true. REST keeps the last publication time on a release turned back into a draft, GraphQL returns `null`; publishing again sets a new time (measured). GitHub's release page shows this date ("released this…"), not `created_at` (measured).
  - **GitLab:** `released_at`, on read and on write. A person sets it, in the past (a historical release) or in the future (an upcoming release, so a `published_at` in the future). Written exactly, so a GitLab replica's dates are not degraded. GitLab lists releases by `released_at`, while GitHub's API and web UI list them by `created_at`, the target commit's date: a release published later on an older commit is first on GitLab and further down on GitHub (measured).
  - **Forgejo:** one date per release, returned as both `created_at` and `published_at`, and no API sets it. On a replica it is the tag's date when Strait pushes the tag first, otherwise untested: [Test: Forgejo release date when the release is created right after its tag push](https://github.com/strait-sync/strait/issues/2). Written, `published_at` is degraded, as an issue's `created_at` is on a destination that can't backdate; the attribution header carries the source date (ADR 0005). Read, when Forgejo is a source (H2), it is an approximation.
  - **GitHub as a destination (H2):** no API sets `published_at` either: the same documented rendering as Forgejo.
- **`draft` is fail-closed.** Only people with write access see a draft, on GitHub and on Forgejo. No destination holds it in H1: GitLab has no draft releases, and Forgejo publishes a draft whenever a tag it names is pushed, which Strait's Git sync does. So a release reaches a replica when it is published at the source.
  - **Back to draft.** GitHub lets a published release become a draft again. The replica's release is removed as for a source deletion and its tag stays, but the object isn't a tombstone (ADR 0006): its origin still exists at the source, and only its copies go. Unpublishing moves the release's `updatedAt` (measured), so it is detected within ADR 0008's bound for a release edit, and always within the deletion bound. Publishing again writes a new copy under the same origin. _Amended by [ADR 0013](0013-source-deletions.md): the copy is deleted with the asset bytes Strait stored for it._
- **`latest` on GitLab.** GitLab has no latest flag: its latest release is the one with the newest `released_at`. On GitHub, publishing makes a release latest unless a person chooses otherwise, so a GitLab replica's latest matches the source's only while nobody has, and is reported as degraded otherwise.
- **Asset:** `name`, `label`, `content_type`, `size`, `digest` (SHA-256), `created_at`, `kind: file | link`, and `url` for `kind: link`. `link` is GitLab's release link, an external URL. The bytes aren't in the model: an asset refers to content the engine copies.
- **Left out:**
  - `created_at`. GitHub's is the target commit's date on a published release (derived, measured), and the drafting time on a draft, which publication discards. GitLab's is when the record was made, and Forgejo's is its one date (above). No forge lets a client set it. ADR 0008 still reads GitHub's `createdAt` as a change-detection signal: that is connector-side and unaffected.
  - `download_count` (derived)
  - `target_commitish`: it only matters when a release creates its tag, and replicas push tags first
  - `upcoming_release` (derived)
  - GitHub's discussion category

### Label

- **Core:**
  - `name`, `color` (normalised to `#rrggbb`), `description`, `scope`
  - `archived` (GitLab)
  - `exclusive`: Forgejo's flag; GitLab writes it into the name as `scope::value`, and the connector maps it
- **Left out:** GitLab's per-project label priority, `description_html`, `subscribed`.

### Milestone

- **Core:** `number`, `title`, `description`, `state`, `due` and `start` (dates), `created_at`, `updated_at`, `closed_at`, `scope`.
- **Left out:** derived fields only, such as open and closed issue counts and progress.

**On a GitLab destination, labels and milestones from a GitHub repository are created at project level**, never as group objects. ADR 0002 keeps authority state per repository, and a group object would be shared by several replicas.

### Attachment

A file embedded in a body (GitHub `user-attachments`, GitLab `/uploads/…`, Forgejo `/attachments/…`), or listed in a Forgejo issue's or comment's `assets`.

- **Origin key:** the upload token, the stable part of the URL:
  - **GitHub:** the uuid, or the full path for the legacy forms.
  - **GitLab:** (project origin, secret), never the project path.
  - **Forgejo:** the uuid.
- **Fields:** `name`, `content_type`, `size`, `digest`, and `referrers`. The same upload can be embedded in several bodies, so `referrers` lists every issue, comment or release that uses it. No forge stores referrers: Strait computes them from the bodies, and from the `assets` lists on Forgejo.
- **The engine copies the bytes** to the destination's upload store, and the renderer rewrites the link through the mapping.
- **When a download fails** (an SSO org, a private image uploaded before May 2023), the attachment is incomplete, and the body keeps the source URL, reported as degraded. The body still syncs, because the attachment is a separate object.
- **Why they are objects:** links left pointing at the source don't render on private repositories, and they break the backup and exit-plan use cases once the source is gone.

## F3

[F3](https://code.forgejo.org/f3/f3-schemas) is a forge-neutral JSON Schema format, and ForgeFed names it as its migration format. We **align with it but don't adopt it**.

- **Aligned:** where its field names agree with this model, we use them (`due`, `is_locked` as `locked`, `draft`, `prerelease`, `sha256` as `digest`).
- **Why not adopt it:**
  - It has no origin per object (only the root forge has a URL).
  - Its user type carries email, avatar and password.
  - It has no written compatibility policy, and its Go structs have drifted from its schemas.
  - Its tooling has no GitHub driver and only a partial GitLab driver.
  - Forgejo removed it in v17.0 ("until it is ready").
- **Later:** an F3 export is an H3 candidate, for backups and ForgeFed.

## Considered options

- **Operations instead of snapshots** (git-bug). No forge API gives operations reliably, so they would be computed from snapshots anyway.
- **Lowest common denominator.** It throws away what H2's way back needs, such as GitLab due dates on a GitLab-to-GitHub-and-back path.
- **A raw per-forge bag.** It turns the model into a dumping ground, and plugins would start depending on raw shapes. Typed namespaced fields replace it.
- **Parsed text** (an AST, or typed spans for references). It would mean owning a Markdown parser for three dialects inside the contract.
- **Rust types first, schema later.** That would close ADR 0003's H3 door.
- **A three-state value on every field** (`Unsupported | None | Some`). Support depends on the connector and the instance, not on the value.
- **Adopting F3.** See above.
- **Links held on issues.** The link is lost whenever the holding side doesn't sync.
- **Leaving attachment links pointing at the source.** It breaks private repositories and the exit plan.

## Horizon check

- **H2 (N-to-N, two-way):** kept open, **on one condition**: the sync state keeps the last synced snapshot of each object, the base for a per-field three-way merge. _Amended by [ADR 0006](0006-sync-state.md): the base is captured when an object starts syncing two ways, not kept from H1._ What else serves H2:
  - Per-field read capabilities stop one side from clearing a field the other side lacks.
  - Origins and tombstones carry ownership and moves.
  - Text kept as source text plus dialect can be parsed back on the return path, for example to remove the backslash escapes before `/`.
  - **Known limit:** GitHub has no supported API to upload a file into an issue or comment (`gh --attach` uses an undocumented endpoint that takes images and video only, accepts only some Apps and doesn't exist on GHES). Attachments written to a GitHub destination therefore degrade to links.
- **H3 plugins:** kept open. The model is a versioned, schema-first contract with an upgrade step, and namespaced fields carry what the core doesn't.
- **H3 ForgeFed:** kept open. Field names are aligned with F3, an F3 export is an H3 candidate, and every object has a single home, as ForgeFed requires.
- **H3 point-in-time backups:** **known limit.** Timeline events and system notes are left out, so a backup keeps each object's final state and `closed_by`, but not who added which label when. Revisit when backups are designed: events could enter as a read-only object kind without changing existing objects.
- **H3 interconnection:** kept open. Strait-assigned instance ids and per-object origins don't assume a single source.
- **H3 CI translation:** not affected.

## Not covered

- **Destination rules for each field with no equivalent** (conversion, documented approximation, no sync) and how each degradation is rendered: still unspecified. _Decided in [ADR 0014](0014-destination-rules.md)._
- **The schema format, validation of namespaced fields and the capability declaration:** [ADR 0011](0011-connector-protocol.md). _Decided in [ADR 0011](0011-connector-protocol.md) and [ADR 0012](0012-schema-and-model-evolution.md)._
- **Storing and purging base snapshots, resolving references through successors:** [ADR 0006](0006-sync-state.md).
- **Detecting transfers, and budgeting attachment downloads:** [ADR 0008](0008-change-detection.md).
- **What destinations do with a transfer, the fail-closed and visibility policy:** [ADR 0009](0009-organization-lifecycle.md). _Decided in [ADR 0009](0009-organization-lifecycle.md): a transferred issue's old copy becomes a stub pointing to its successor; visibility is mapped per destination and capped by its ceiling, GitHub `internal` always becoming `private`._
- **Linking one person's accounts across forges:** [ADR 0005](0005-attribution-as-text.md).
