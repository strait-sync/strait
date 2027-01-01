# Strait

Strait is a continuous synchronisation engine between Git forges. It keeps code and forge objects consistent across several platforms, so that they behave as one coherent whole.

## Language

### Platforms

**Forge**:
A hosted or self-hosted Git platform that holds repositories and forge objects (GitHub, GitLab, Forgejo, Gitea, Bitbucket).
_Avoid_: Platform, provider, host

**Forge instance**:
One running forge service (github.com, a GitHub Enterprise Server, gitlab.com, a self-managed GitLab, Codeberg). Strait gives each one its own id; its base URL is an attribute that can change.
_Avoid_: Host, server, site

**Connector**:
The only component that talks to one kind of forge; it translates that forge's objects to and from the canonical model.
_Avoid_: Adapter, driver, integration

**Canonical model**:
The forge-independent representation of repositories and forge objects that every connector translates to and from.
_Avoid_: Common model, internal model, schema

**Core connector**:
A connector shipped and maintained by the Strait project itself, as opposed to a plugin.
_Avoid_: Built-in connector, official connector

**Plugin**:
A connector written and distributed by a third party, run by the engine as a separate process, without changing its core.
_Avoid_: Extension (reserved for user extensions), add-on

**Connector protocol**:
The versioned messages a connector and the engine exchange, the same whether the connector runs inside the engine or as a separate process.
_Avoid_: API, plugin interface

**Manifest**:
What a connector declares it can ever do: its roles, the object kinds and credential kinds it handles, the versions it speaks, the field namespaces it owns (see Namespaced field).
_Avoid_: Capabilities (those are what the engine plans on), descriptor

**Probe**:
What a connector finds actually available on one forge instance with one credential: the account, the role, the forge's version, which fields it can read and write there, the destination's limits. Run again when any of these may have changed.
_Avoid_: Health check, discovery

**User extension**:
A user-supplied rule that alters how objects are mapped, filtered or transformed during sync. Not designed yet (H3).
_Avoid_: Plugin, hook

### Sync

**Deployment**:
One running Strait: one configuration, one data directory and one process, holding one or more syncs. Its sync state has a single writer.
_Avoid_: Instance (reserved for forge instances), installation, server

**Sync**:
One source and its destinations, declared in a deployment's configuration.
_Avoid_: Link (reserved for account links), pipeline, job

**Credential**:
What Strait authenticates with on one forge instance, as one account or one app installation. Declared once in a deployment and referenced by its syncs.
_Avoid_: Token (one kind of credential), connection, auth

**Namespace**:
What holds repositories on a forge: an organization, a GitLab group, or a user's personal namespace. Strait identifies one by its id; its login is an attribute that can change, and a deleted one can be claimed by another account. Not a field namespace (see Namespaced field).
_Avoid_: Owner (kept out of the glossary, see Origin), account (an Actor, or the account behind a credential), org (one kind of namespace)

**Personal namespace**:
The namespace of one user account, as opposed to an organization or group. Its owner is a person, who can't be kept out of the replicas in it.
_Avoid_: User account (that is an Actor), personal org

**Source**:
The namespace on a forge that Strait reads repositories and forge objects from: an organization, or a personal namespace read with its own account's credential. Only the repositories the namespace owns. In H1 a sync has exactly one source.
_Avoid_: Upstream, primary, origin (reserved for objects)

**Destination**:
A namespace on a forge (an organization, a group or a personal namespace) where Strait keeps replicas of a source's repositories. Several syncs may share one.
_Avoid_: Target, downstream, mirror

**Replica**:
The copy of one repository and its forge objects on a destination, owned by the source. Changes made directly on a replica are not supported.
_Avoid_: Mirror (reserved for forges' native mirrors), clone, backup

**Replica object**:
A forge object as Strait writes it to one destination: its text already rendered for that destination, and policy values where the replica differs from the source.
_Avoid_: Copy (any object on a destination), rendered object

**Selection**:
The rules that choose which of a source's repositories one destination replicates, matched on repository attributes. A repository that stops matching leaves the destination's sync; one that starts matching joins it.
_Avoid_: Filter (reserved for user extensions), scope, allowlist

**Visibility ceiling**:
The loosest visibility a destination's replicas may have, set by the person who configures it. A replica takes its source's visibility, mapped onto the destination and narrowed to the ceiling; Strait never widens past it.
_Avoid_: Default visibility, maximum visibility

**Origin**:
The home of one object: the forge instance it belongs to and its native key there. Every synced object carries one. In H1 it is always on the source.
_Avoid_: Owner, source (a source is a namespace, an origin belongs to one object)

**Authority state**:
Who holds authority over one repository on one destination, and how far its replica has progressed, at a given moment.
_Avoid_: Sync status, mode

**Orphaned**:
The authority state of a replica whose source repository is gone from its source namespace, deleted or transferred out, or whose source namespace itself was deleted. The replica is kept until the source returns or a person decides its fate.
_Avoid_: Source gone, abandoned, stale

**Not provisioned**:
Said of a selected repository that a destination can't host yet (its object format, its size, its path, a full namespace). It has no authority state on that destination until the reason clears.
_Avoid_: Skipped, excluded (exclusion is the selection's doing), failed

**Handover**:
A repository that leaves one sync of a deployment for another, such as a project its owner moved into their organization, and keeps its replica on each destination namespace both syncs share.
_Avoid_: Transfer (the forge's own move of a repository), migration, recovery (the same id coming back into the same sync)

**Drift**:
A difference between a replica and what Strait last wrote to it, caused by something other than Strait.
_Avoid_: Divergence, conflict (reserved for concurrent changes in two-way sync)

**Degraded**:
Said of a field or object that a destination can't hold exactly, so Strait writes an approximation or nothing, and reports it: once per capability scope when the destination's capabilities cause it, per object when the object's value does. Never silent.
_Avoid_: Lossy, dropped, skipped

**Not held**:
Said of a field that a destination has no home for and no rendering of, so nothing is written. A capability loss, recorded once per capability scope.
_Avoid_: Unsupported (a source connector's word for a field it can't read), dropped (a value carried elsewhere)

**Documented rendering**:
Text in one of Strait's blocks that stands in for a field a destination doesn't hold natively, such as assignees, an issue type or a relation. Stated in the docs, never reported per object. ADR 0014's tables abbreviate it as "rendered".
_Avoid_: Fallback, degradation

**Capability scope**:
The container a capability varies at: a forge instance, a namespace (an organization, a top-level group or a personal namespace), or a repository. A capability is learned, downgraded and recorded per scope.
_Avoid_: Probe scope, tier

**Strait block**:
A marked part of a replica body that Strait renders and owns: the header block at the top, the reactions footer at the end, and the collapse around a minimized comment. Found by its position, never by searching the text. Never part of the source text.
_Avoid_: Header (only one of them), signature, footer (only one of them)

**Incomplete**:
Said of an object a connector couldn't read in full (permissions, interrupted pagination, an API error). An incomplete object is never propagated.
_Avoid_: Partial, empty (an empty value is a value; an incomplete one is unknown)

**Rejected**:
Said of a copy that a destination refused to create, update or delete, and that Strait has set aside on that destination alone. It is tried again when the source object, Strait's rendering, the connector, the destination's capabilities or its configuration change, or a person asks. It never stops the rest of the repository.
_Avoid_: Failed, skipped, blocked (a copy waiting for its parent or its tag)

**Fail-closed field**:
A field that restricts who can see an object, such as a confidential flag, an internal note, a repository's visibility or a draft release. A destination holds it exactly or more strictly, never more loosely; otherwise the object is not synced.
_Avoid_: Sensitive field, private field

**Relation**:
A link between two forge objects (parent, duplicate of, blocks, relates to), held as an object of its own rather than on either end.
_Avoid_: Link (too generic), dependency (one kind of relation)

**Namespaced field**:
A typed field owned by one party (a forge or a plugin) and carried outside the core canonical model.
_Avoid_: Extension (reserved for user extensions), custom field

**Tombstone**:
What remains of an origin that no longer exists at its forge: either deleted, or moved, in which case it names its successor's origin.
_Avoid_: Deleted object, redirect

**Stub**:
The copy of an issue whose origin is gone or redacted, or that the destination rejected, kept on the replica with its number and none of its content.
_Avoid_: Placeholder, empty issue

**Sync state**:
What Strait keeps so that a sync can continue: which object on each destination replicates which origin, what Strait last wrote there, and how far it has read each source. It holds nobody's text for objects that sync one way.
_Avoid_: Database, cache, metadata

**Fingerprint**:
A hash of an object as Strait last read it from the source, or as a destination returned it after Strait's last write. It tells Strait whether either side changed, without keeping the object's content.
_Avoid_: Checksum, version

**Field mask**:
The fields one write sets on a destination. A field outside it is left alone; a field in it with no value is cleared.
_Avoid_: Patch, field set

**Base snapshot**:
The last synced state of an object that syncs two ways, kept as the base for merging concurrent changes. An object that syncs one way has none.
_Avoid_: Shadow copy, cached copy

**Sync log**:
The append-only record of what Strait did to replicas beyond replicating the source: corrections and the content they overwrote, native objects found, degradations, rejections, redactions, and the degraded or action-needed conditions that began and cleared. Kept apart from the sync state.
_Avoid_: Audit log, history

**Condition**:
A fact about a part of a deployment (the deployment itself, a sync, a destination, a repository on a destination, a credential, a forge instance or one of its origins, a capability scope, a connector, a job) that holds now and clears when its cause clears, such as a halted repository, a rejected copy or a missed bound. Each has a tier: action needed, degraded or informational. What the status output shows; events are in the sync log.
_Avoid_: Issue (a forge object), alert, incident

**Cursor**:
How far Strait has read one kind of object from one source scope, owned by that source's connector; the engine only stores it. Each sync has its own over its source namespace, for what changed there. It holds positions only, never anyone's text.
_Avoid_: Checkpoint (one moment a cursor is saved), offset, bookmark

**Hint**:
A signal, such as a webhook, that a scope should be polled before its turn. It shortens latency; correctness never depends on it.
_Avoid_: Event, trigger, notification

**Repository event**:
A change to a source repository itself that its sweep reports: created, renamed, archived, unarchived, a visibility change, or vanished. Each reaches its replicas within one cycle.
_Avoid_: Event alone (a hint is not one), webhook

**Write batch**:
What one drain writes to one replica, with the choreography it needs around it: an archived replica is unarchived once, written to, and archived again. A replayed batch converges on its end state.
_Avoid_: Transaction (a batch isn't atomic)

**Reconciliation pass**:
A periodic listing of the keys that exist on a source, without their content, compared with the sync state to find what its sweeps missed: deletions above all.
_Avoid_: Full sync, rescan, crawl

**Resync**:
Reading every object of a repository from its source again in full. Never scheduled.
_Avoid_: Full sync, reimport, refresh

**Budget**:
What Strait may spend against one bucket (a set of rate-limit windows) of one forge instance as one account or app installation, less a reserve it never spends. Credentials on the same account share it.
_Avoid_: Quota (the forge's limit, not Strait's share of it), rate limit

**LFS allowance**:
How many bytes of Git LFS objects Strait may download from one source namespace in one billing month, kept below the forge's quota, which the namespace's own developers also draw on.
_Avoid_: Budget (reserved for rate limits), quota (the forge's limit)

**Overwritten tip**:
The commit a branch or tag pointed to on a replica before Strait corrected drift there, kept on the replica for a limited time.
_Avoid_: Backup ref, old ref

**Rewritten tip**:
The commit a branch or tag pointed to before the source force-pushed or deleted it. Kept on a replica only where the destination opts in, because a rewrite is often how someone removes a leaked secret.
_Avoid_: Overwritten tip (that one comes from drift on the replica), history, backup

**Native object**:
An object that someone other than Strait created on a replica. Strait never edits, deletes or adopts it.
_Avoid_: Local object, foreign object

**Neutralise**:
To write copied text so that a destination doesn't turn it into a link, a mention or a command that the source didn't.
_Avoid_: Escape (one way to neutralise), sanitise

### People

**Actor**:
One account on one forge instance, identified by the most stable id that instance offers (a numeric id on GitHub, GitLab and Forgejo, an IRI on ForgeFed). Its login is a display attribute that can change or be reused.
_Avoid_: User, author, identity (reserved for objects' origins)

**Attribution**:
The text Strait renders on a destination to credit the Actor behind a copied object.
_Avoid_: Signature, byline

**Account link**:
A set of Actors, at most one per forge instance, that the people running a sync state belong to the same person. Strait never infers one, not even between a personal source and a personal destination.
_Avoid_: Identity mapping, person, identity

### Roadmap

**Horizon**:
One of three stages of the project's ambition (H1 one-way sync, H2 N-to-N and two-way, H3 interconnection and beyond) against which every founding decision is checked.
_Avoid_: Phase, milestone (a milestone is a release target, not a horizon)

**Rollout step**:
One of the five planned stages of Strait's reach, in order: (1) GitHub to GitLab and Forgejo at once, across a whole organization or personal namespace: repository lifecycle, Git, releases, and issues with their comments, labels and milestones, the first milestone; (2) the same direction, pull requests to merge requests; (3) Gitea and other forges, and GitLab and Forgejo as sources; (4) N-to-N, including two-way sync; (5) several forges interconnected as a single whole. Steps 1 to 3 are H1, step 4 is H2, step 5 is H3.
_Avoid_: Phase, milestone (a milestone is a release target within a step)
