# First milestone

Strait's first public milestone: continuous one-way sync of a whole GitHub namespace, an organization or a personal account, to a GitLab group and to a Forgejo organization or personal namespace, covering the repository lifecycle, Git, releases, and issues with their comments, labels and milestones (rollout step 1). This spec says what to build. The ADRs in [`../adr/`](../adr/) say why. The spec decides only what an ADR delegates to it, and every other line cites the ADR that decides it. Where the spec and an ADR disagree, the ADR is right and the spec has a bug. Research notes and prototypes were written before publication and stay private ([ADR 0001](../adr/0001-licence-split-and-dco.md#publication-of-design-documents)); citations marked (private) point to them.

What the ADRs delegate to the spec:

- **The Git transport recipe** ([ADR 0003](../adr/0003-rust-for-engine-and-core-connectors.md#consequences)): the fetch refspecs, push flags, empty replicas, chunking and LFS downloads, in [`git-transport.md`](git-transport.md).
- **The milestone's object list** ([ADR 0004](../adr/0004-canonical-model.md#objects)): SCOPE-12 to SCOPE-23 below.
- **The full destination-only syntax lists, and each destination's techniques with the kit** ([ADR 0007](../adr/0007-rendering-text-on-replicas.md#neutralisation)), in [`neutralisation.md`](neutralisation.md).
- **The plugin configuration keys** ([ADR 0011](../adr/0011-connector-protocol.md#running-plugins)), in [`protocol-and-sdk.md`](protocol-and-sdk.md).
- **The test organization and test users, their tokens and the nightly runner** ([ADR 0011](../adr/0011-connector-protocol.md#conformance-kit)): requirements only, in [`conformance-kit.md`](conformance-kit.md).
- **Names the ADRs leave unnamed**, because they are part of a versioned surface: the `ref purge` and `handover` sync-log kinds (ST-25), the namespace events `namespace_renamed`, `namespace_deleted`, `namespace_unresolved` and `namespace_reused` (GH-43), the `git` budget bucket for Git over HTTPS (GH-7), GitLab's `api`, `git` and `uploads` buckets (GL-5), Forgejo's `api` and `git` buckets (FJ-4), and the configuration keys the ADRs describe without naming: `cycle`, `attribution_bound`, `relation_probe_interval`, `collection_listing_interval`, `rejected_retry_interval`, `expiry_warning`, `log_retention`, `log_content_retention` (CLI-5); `origins`, `repeated_listings`, `reserve`, `budgets` with `windows` and `serial`, `backoff` with `initial` and `max`, `scratch_namespace`, `settings` (CLI-6); the `github-app` credential kind with `app_id`, `installation_id` and `private_key_file` (CLI-7); `lfs_allowance` (CLI-8); `include`, `exclude`, `paths`, `keep_overwritten_tips`, `keep_rewritten_tips`, `archive_orphaned`, and `protections` with `lock_issues`, `signposting`, `features_off`, `forking_off`, `branch_protection` and `create_private` (CLI-9); and the plugin keys (PROTO-15).

Terms follow the glossary in [`CONTEXT.md`](../../CONTEXT.md).

## How to read it

| File | Component | Ids |
| --- | --- | --- |
| [`README.md`](README.md) | Scope, forges, versions, known limits | `SCOPE` |
| [`engine.md`](engine.md) | Scheduler and budgets, write queues, rendering, lifecycle, deletions, rejections, crash safety | `ENG` |
| [`sync-state.md`](sync-state.md) | What the state and the sync log hold, copy statuses, backup and adoption | `ST` |
| [`git-transport.md`](git-transport.md) | The `git` CLI, the bare cache, leases, LFS, object format, `refs/strait/*`, provisioning order | `GIT` |
| [`github-source.md`](github-source.md) | The GitHub source connector | `GH` |
| [`gitlab-destination.md`](gitlab-destination.md) | The GitLab destination connector | `GL` |
| [`forgejo-destination.md`](forgejo-destination.md) | The Forgejo destination connector | `FJ` |
| [`neutralisation.md`](neutralisation.md) | Destination-only syntax, techniques per destination, and how they are proven | `NEU` |
| [`protocol-and-sdk.md`](protocol-and-sdk.md) | Schema, protocol, SDK, plugins, the example connector | `PROTO` |
| [`cli-and-configuration.md`](cli-and-configuration.md) | Commands, settings, data directory, status, logs, packaging | `CLI` |
| [`conformance-kit.md`](conformance-kit.md) | The live kit and its test instances | `KIT` |

- **Each requirement has an id** (`ENG-12`) and cites the ADR section that decides it.
- **Each component file ends with an Acceptance section,** whose criteria cite the requirement ids they test. Every requirement id is cited by at least one criterion, or marked "proven by the kit" with its `KIT` id.
- **Licences follow the component's role** ([ADR 0001](../adr/0001-licence-split-and-dco.md#the-rule)): the canonical model, connector protocol, SDK, conformance kit and example connector are `Apache-2.0`; the engine, core connectors and the CLI that embeds the engine are `AGPL-3.0-or-later`. One Cargo workspace, a licence per crate ([ADR 0003](../adr/0003-rust-for-engine-and-core-connectors.md)).

## Forges and roles

- **SCOPE-1.** The only source is GitHub.com, read with a GitHub App the self-hoster registers or a fine-grained PAT. Classic PATs and OAuth flows are not supported ([ADR 0010](../adr/0010-running-strait.md#what-each-forge-supports-in-the-milestone)). The source is one namespace, an organization or a user (SCOPE-25).
- **SCOPE-2.** The destinations are GitLab groups, on GitLab.com and self-managed, and Forgejo organizations and personal namespaces, self-hosted or Codeberg. Codeberg is a destination supported with caveats ([ADR 0009](../adr/0009-organization-lifecycle.md#open-questions-and-known-risks)):
  - config validation refuses a Codeberg destination without an explicit `ceiling = "public"` ([ADR 0009](../adr/0009-organization-lifecycle.md#the-ceiling));
  - its default selection is public repositories only, since Codeberg takes public FLOSS repositories ([ADR 0009](../adr/0009-organization-lifecycle.md#selection), [ADR 0009](../adr/0009-organization-lifecycle.md#the-ceiling));
  - Codeberg may remove inactive replica-only repositories and namespaces, so the docs advise a namespace with real activity there, a personal account's included, and a removed replica lands in `missing`, which never reprovisions by itself ([ADR 0009](../adr/0009-organization-lifecycle.md#open-questions-and-known-risks));
  - Codeberg caps a namespace at 100 repositories: a repository past the cap is not provisioned (`namespace_full`, ENG-65), and `plan` warns ahead (CLI-34) ([ADR 0017](../adr/0017-personal-namespaces.md#a-destination-namespace-that-is-full)).
- **SCOPE-3.** A GitLab destination needs Owner, or Maintainer under a `private` ceiling, and is refused below Maintainer. A Forgejo destination needs an account that can create repositories in the organization, Owner in the docs' setup, and is refused below Write on its replicas; without Owner, `strait replica delete` is refused by the forge ([ADR 0010](../adr/0010-running-strait.md#gitlab-destinations-without-owner), [ADR 0010](../adr/0010-running-strait.md#forgejo-destinations), [ADR 0015](../adr/0015-rejected-objects.md#amendments-to-earlier-adrs)). A personal Forgejo destination is written with its owner's own token and refused with any other account's (FJ-6) ([ADR 0017](../adr/0017-personal-namespaces.md#the-credential)).
- **SCOPE-4.** A deployment holds one or more syncs; each sync has exactly one source namespace and any number of destinations, and several syncs may share a destination namespace (ENG-89) ([ADR 0010](../adr/0010-running-strait.md#deployment)).
- **SCOPE-5.** Every authority state ships except `cut over` ([ADR 0002](../adr/0002-destinations-are-replicas.md#authority)), with `halted` ([ADR 0006](../adr/0006-sync-state.md#halted-amends-adr-0002)) and `orphaned` ([ADR 0009](../adr/0009-organization-lifecycle.md#orphaned)).
- **SCOPE-6.** No drift check runs in the milestone, scheduled or on demand; `strait verify` is reserved ([ADR 0002](../adr/0002-destinations-are-replicas.md#detecting-drift), [ADR 0010](../adr/0010-running-strait.md#commands)). Drift is found by read before write and the push lease alone.
- **SCOPE-7.** Polling only: no webhook or other hint source ships ([ADR 0008](../adr/0008-change-detection.md#polling-and-hints)).
- **SCOPE-8.** Account links and the redaction command are designed and not built; `strait redact` is reserved ([ADR 0005](../adr/0005-attribution-as-text.md#account-links), [ADR 0010](../adr/0010-running-strait.md#what-the-configuration-does-not-hold)). Nothing built may block them.
- **SCOPE-25.** Personal namespaces ([ADR 0017](../adr/0017-personal-namespaces.md)):
  - a source and a destination each declare their namespace with `org` or `user` (CLI-8, CLI-9). Besides organization to organization or group, the milestone pairs a GitHub user with a Forgejo user or organization, and a GitHub organization with a Forgejo user;
  - a personal source holds only the repositories the user owns, read with that user's own fine-grained PAT or an App installed on their account (GH-9, GH-10);
  - a GitLab personal namespace as a destination waits for [Test: a GitLab personal namespace as a destination](https://github.com/strait-sync/strait/issues/68), and `config check` refuses a `user` on a GitLab destination until it lands. If the test finds real complications, it moves after the milestone;
  - every namespace is known by its id: a rename stops its sync or destination until the file names the new login, and a reused login is refused (ENG-91);
  - a repository moving between two syncs of a deployment is handed over on the destination namespaces they share (ENG-90).

## Versions

- **SCOPE-9.** The conformance kit's reference lines are GitLab 19.6 and Forgejo 17.0: the lines the ADRs measured and the kit proves first ([ADR 0011](../adr/0011-connector-protocol.md#proving-neutralisation)).
- **SCOPE-10.** Older lines are accepted and run on whatever the probe finds. Support varies with tier, role and version, so it lives in capabilities ([ADR 0004](../adr/0004-canonical-model.md#values)); the probe runs again when an instance's version changes ([ADR 0011](../adr/0011-connector-protocol.md#capabilities)), and a capability lower than full is shown with its reason, `unproven_version` included ([ADR 0016](../adr/0016-observability.md#capability-rows-amends-adr-0006-adr-0011-adr-0014)).
- **SCOPE-11.** The version-dependent capabilities the milestone knows of:

  | Capability | Depends on | Below it | Decided in |
  | --- | --- | --- | --- |
  | Neutralisation techniques, for bodies, titles and GitLab quick actions | The release line, through the proven-versions table or the render endpoint | Fallbacks that work by construction, recorded as degraded | [ADR 0011](../adr/0011-connector-protocol.md#proving-neutralisation) |
  | GitLab release asset bytes and body attachments | GitLab 17.1, which returns the id-based upload URL a release link and a body link point to | The GitLab connector reports asset bytes and attachments not writable: a loss recorded once per capability scope; the release syncs with the source link, and each attachment keeps its source link | [ADR 0004](../adr/0004-canonical-model.md#values), [ADR 0014](../adr/0014-destination-rules.md#assets), [ADR 0015](../adr/0015-rejected-objects.md#references-tags-and-attachments) |
  | Deleting a GitLab upload by id | GitLab 17.2, and Maintainer | The bytes stay on the replica, a stated limit | [ADR 0013](../adr/0013-source-deletions.md#comments-releases-and-attachments-deleted) |
  | GitLab's project uploads listing, for completing upload pending rows | A version and role the kit pins | | [ADR 0015](../adr/0015-rejected-objects.md#open-questions) |
  | GitLab service accounts on Free | GitLab 18.11 | Another credential kind from SCOPE-1's table | [ADR 0010](../adr/0010-running-strait.md#what-each-forge-supports-in-the-milestone) |
  | SHA-256 repositories on GitLab | A feature flag, off by default | Not provisioned | [ADR 0009](../adr/0009-organization-lifecycle.md#repositories-a-destination-cant-host) |

## What the milestone syncs

Each bound holds while the source is reachable and the default budget fits. A missed bound is a condition, never silent ([ADR 0008](../adr/0008-change-detection.md#bounds), [ADR 0016](../adr/0016-observability.md#lag-and-backlog-amends-adr-0008)).

| Id | Kind | What reaches a replica | Bound | Decided in |
| --- | --- | --- | --- | --- |
| SCOPE-12 | Repository | Created when selected; follows renames, archiving, visibility (mapped and capped), default branch, description and topics. A deleted or transferred-out source makes the replica `orphaned`, never deleted | One cycle (5 minutes by default); a deletion detected within 24 hours | [ADR 0009](../adr/0009-organization-lifecycle.md), [ADR 0008](../adr/0008-change-detection.md#repositories-and-git-refs) |
| SCOPE-13 | Branch and tag | Every branch and tag, force pushes and deletions included, with LFS objects within the LFS allowance | One cycle; 24 hours for anything the `pushedAt` trigger misses | [ADR 0009](../adr/0009-organization-lifecycle.md#git-refs), [ADR 0010](../adr/0010-running-strait.md#git-lfs) |
| SCOPE-14 | Issue | Title, body, state and the rest of the model, with attribution; a deleted issue's copy becomes a stub; a transferred issue's old copy becomes a stub pointing at its successor | One cycle; a deletion or transfer within 24 hours, usually one cycle | [ADR 0004](../adr/0004-canonical-model.md#issue), [ADR 0014](../adr/0014-destination-rules.md#issue), [ADR 0013](../adr/0013-source-deletions.md#issues-a-stub) |
| SCOPE-15 | Comment | Body, minimized state, reactions, with attribution | One cycle; a deletion within 24 hours | [ADR 0014](../adr/0014-destination-rules.md#comment), [ADR 0008](../adr/0008-change-detection.md#issues-and-comments) |
| SCOPE-16 | Label | Name, colour, description | Creation and deletion: one cycle. Edit: one cycle up to 100 labels in a repository, the collection-listing cadence (1 hour) beyond, one cycle when an issue read reveals it | [ADR 0014](../adr/0014-destination-rules.md#label), [ADR 0008](../adr/0008-change-detection.md#labels-milestones-and-releases) |
| SCOPE-17 | Milestone | Title, description, state, due date | One cycle, a closing on GitLab once the issues waiting for it are written; a deletion within 24 hours | [ADR 0014](../adr/0014-destination-rules.md#milestone), [ADR 0008](../adr/0008-change-detection.md#labels-milestones-and-releases) |
| SCOPE-18 | Release and asset | Published releases only, after their tag; asset bytes copied; a release turned back into a draft is removed | One cycle up to 100 releases in a repository, the collection-listing cadence beyond; a deletion within 24 hours | [ADR 0004](../adr/0004-canonical-model.md#release), [ADR 0014](../adr/0014-destination-rules.md#release), [ADR 0008](../adr/0008-change-detection.md#labels-milestones-and-releases) |
| SCOPE-19 | Relation | Parent, blocks, relates to, duplicate of, as text in the header block on both destinations | The relation-probe cadence, 1 hour by default; one cycle when either issue is read | [ADR 0014](../adr/0014-destination-rules.md#relations), [ADR 0008](../adr/0008-change-detection.md#relations) |
| SCOPE-20 | Attachment | Bytes copied to the destination's upload store, links rewritten; a failed download, or a GitLab below 17.1 (SCOPE-11), keeps the source link, degraded | With the object that embeds it | [ADR 0004](../adr/0004-canonical-model.md#attachment), [ADR 0007](../adr/0007-rendering-text-on-replicas.md#attachments) |
| SCOPE-21 | Reactions | Counts per emoji, rendered | None: they refresh with the object's next other change | [ADR 0004](../adr/0004-canonical-model.md#reactions), [ADR 0008](../adr/0008-change-detection.md#bounds) |
| SCOPE-22 | Attribution | A renamed or ghosted Actor re-rendered on every object crediting it | Detected within 15 minutes; re-rendered within 1 hour from a shared budget of about 500 objects an hour | [ADR 0005](../adr/0005-attribution-as-text.md#attribution), [ADR 0008](../adr/0008-change-detection.md#bounds) |

- **SCOPE-23.** Not synced in the milestone: pull requests (rollout step 2), organization metadata ([ADR 0004](../adr/0004-canonical-model.md#organization)), timeline events and system notes ([ADR 0004](../adr/0004-canonical-model.md#comment)), branch protections ([ADR 0004](../adr/0004-canonical-model.md#branch-and-tag)), members and roles ([ADR 0002](../adr/0002-destinations-are-replicas.md#protecting-the-replicas-strait-creates)), GitHub's issue `status` ([ADR 0014](../adr/0014-destination-rules.md#amendments-to-earlier-adrs)), and drafts ([ADR 0004](../adr/0004-canonical-model.md#release)).
- **SCOPE-24.** The README opens with the demo decided in the README demo prototype (private): `docker compose up` against a local Forgejo copying a static `strait-demo` organization, then `strait plan` on the reader's own organization or personal account. It promises only what the ADRs decide.

## Known limits

The milestone ships with these.

- **Replica settings are set once.** Strait turns off CI, Pages, packages, the registry, the wiki, merge and pull requests and forking, and sets GitLab's `allow_force_push`, at provisioning (ADR 0009), and doesn't check them again. A person with Maintainer on the destination can turn them back on: with CI on, the replica runs the source's pipelines on the next push. The docs tell the self-hoster to keep Maintainer on replicas to Strait's account. Re-checking them: [Replica settings drift](https://github.com/strait-sync/strait/issues/3), after the milestone.
- **A Forgejo release's date comes from its tag.** On a Forgejo replica, a release's date and its place in the release list are its tag's (tagger date, or committer date for a lightweight tag), not the source's `published_at`, and a later push of the tag, a force-move included, changes them. A release created right after its tag push may read 1970 and sort last, for an untested time. The attribution header carries the source date (ADR 0004, ADR 0005). Confirming the race: [Test: Forgejo release date](https://github.com/strait-sync/strait/issues/2), after the milestone.
- **GitHub.com is the only source.** GitHub Enterprise Server isn't supported in the milestone.
- **GitLab release assets over 100 MiB aren't copied.** GitLab's project uploads cap a file at 100 MiB, so larger assets are degraded per object, which will be common for binaries (ADR 0014, ADR 0009).
- **A token can't download a release asset from a private GitLab replica.** GitLab's upload URLs don't accept tokens; a person signed in who can view the project can. Inferred from the docs; the kit checks it (ADR 0014).
- **A GitHub label containing `::` doesn't filter as a scope on GitLab.** Strait writes it with a zero-width space so Premium never makes it exclusive, so filtering by `priority::high` on a replica finds nothing (ADR 0014).
- **A personal destination's owner isn't bound by the protections.** The owner can push to replicas, comment on locked issues and turn CI back on; their edits are drift, corrected and logged (ADR 0017).
- **Every copy in a personal destination is posted as its owner,** and shows in their heatmap and public activity, credited to its author by the header. The docs and `plan` recommend Forgejo's "Hide activity from profile page"; Strait never changes account settings (ADR 0017).
- **A personal Forgejo destination needs a whole-account token** (`write:user`), which the connector uses only on its closed route list (FJ-41) (ADR 0017).
- **A fine-grained PAT's resource owner can't be read.** A user's PAT whose resource owner is one of their organizations sees only the user's public repositories; `plan` shows how many private ones it sees (ADR 0017).
- **Leaving GitHub isn't automated.** Removing the sync from the file before deleting the account keeps the replicas as they are; issues are unlocked and signposting cleared by hand until `cut over` (ADR 0017).

## After the milestone

Found while designing the milestone; nothing in its code waits on them.

- [Test: prerequisites for the README demo](https://github.com/strait-sync/strait/issues/1): the token and Docker Compose bootstrap for the README's one-minute demo. Needed before the README ships, not before coding.
- [Test: Forgejo release date when the release is created right after its tag push](https://github.com/strait-sync/strait/issues/2): confirms or narrows the known limit. If a 1970 date lasts, the Forgejo connector waits for the tag to be recorded before creating the release.
- [Replica settings drift: CI and other features turned back on](https://github.com/strait-sync/strait/issues/3): whether Strait re-checks and restores replica settings, and at what budget.
- The user-extension point (custom mapping rules, filters, transforms). ADR 0011 places it in the engine, between a source read and a destination write, outside the connector protocol; ADR 0004 reserves `namespaced_fields` for it and ADR 0012 keeps objects open. The milestone builds no extension.
- `strait run --once` running the reconciliation pass when it isn't due, so a demo or a test can show deletions without waiting a day (README demo prototype, private). ADR 0010 runs it only when due.
- [Test: can a GitLab Maintainer delete the issues it authored?](https://github.com/strait-sync/strait/issues/4): corrects a reason in ADR 0005's considered options, and checks on GitLab.com four facts ADR 0013 took from code reading. ADR 0013 never deletes an issue on a destination.
- A confidential issue tightening on a GitLab replica (GitLab as a source, H2): its stub leaves the text readable through GitLab's description versions (ADR 0005). A GitLab destination could map confidential to confidential instead.
- Native GitLab `blocks` on Premium (ADR 0014): the only native relation tied to a tier, held back because a tier change would rewrite relations between native links and text. Needs the capability-scope mechanism proven first.
- Native GitLab `relates_to` (ADR 0014): GitLab Free has the link, held back because a relation with one end not copied can only be text, so native links would mix forms and move a relation between forms as its ends are copied or removed. Forgejo has no equivalent.
- GitHub's issue `status` (public preview): a minor model version admits it as `status: { name, category }` once GitHub makes it generally available (ADR 0014, ADR 0012).
- A metrics endpoint (ADR 0016): a free-edition feature, decided; `status --json` and its exit code are the milestone's integration surface. A listener amends ADR 0010's "nothing listens on TCP in H1".
- GitHub Enterprise Server as a source: which versions, and what differs (API and uploads paths), and whether its versions have sub-issues, issue dependencies and their events (ADR 0008's relation probe).
- [`cut over` for a namespace leaving its source](https://github.com/strait-sync/strait/issues/69): unlock every copy, clear signposting and forget the sync, for a person leaving GitHub (ADR 0017).
- A per-destination prefix for the repositories of several syncs sharing one namespace, if clashes turn out common (ADR 0017).

## Out of scope

- Pull requests to merge requests (rollout step 2).
- Two-way and N-to-N sync (H2), beyond keeping its doors open.
- Gitea and other forges; GitLab and Forgejo as sources, GitLab.com as a source included.
- The SaaS offer and the free/SaaS boundary, except that a self-hoster's metrics are free (ADR 0016).
- CI and CI translation.
- User interviews: a separate effort, run in parallel.
- Redirecting native issues on a replica to the source (comment and close): a later opt-in, beyond the milestone.
- What `cut over` writes in detail: belongs to gradual migration; the milestone only models the state.
- An F3 export (backups, ForgeFed): H3. ADR 0004 aligns field names with F3 so the export stays cheap.
- Building account links and the redaction command: designed in ADR 0005, built after the milestone.

