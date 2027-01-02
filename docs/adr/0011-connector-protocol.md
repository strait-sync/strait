---
status: accepted
---

# Connector protocol: core connectors in process, plugins over the wire, the engine makes every request

Core connectors are crates of the Strait workspace, compiled into the engine. Plugins run as separate processes and speak the same **connector protocol** over stdio. Both implement the one trait the SDK defines, so a core connector can use nothing a plugin can't. The engine makes every HTTP request and runs every Git command. A connector builds requests and reads responses, but never holds a token. Connectors read and write whole objects through a small, fixed set of operations that are generic over object kinds. A destination write states an end state, and the connector picks the calls that reach it. What the engine plans on is what a connector's **manifest** declares, intersected with what its **probe** finds on one forge instance with one credential, intersected with the configuration. A live conformance kit proves each connector against real forges, and a destination probe proves neutralisation without ever writing to the destination. The schema the protocol is written in, and how it evolves, are ADR 0012. Research behind both: research note (private).

## How connectors run

- **Core connectors run in process,** linked into the engine at compile time. Only crates of the Strait workspace may run in process.
- **No dynamic loading of any kind:** no `dlopen`, no `abi_stable`, no WASM. A third-party Rust plugin loaded into the AGPL engine would reopen the combined-work risk that ADR 0001 avoided.
- **Plugins run as subprocesses** the engine starts, speaking the protocol over stdio (wire format in ADR 0012).
- **One trait.** Core connectors implement the trait the SDK gives plugins, not an engine-internal one. Every argument and result is a generated schema type: no callbacks, no borrowed engine state, nothing a message couldn't carry. The compiler enforces that a core connector uses only what a plugin can.
- **Any core connector can run over the wire.** `strait connector serve <name>` runs it behind the SDK's server harness, the one Rust plugins use. It costs a few dozen lines, because the harness and the engine's client adapter exist for plugins anyway.
- **CI keeps the wire path honest.** Every pull request runs the fake-forge example connector (ADR 0001) over the wire. The nightly kit runs the core connectors in process and over the wire on alternate nights, so the test org's rate limits aren't spent twice and a regression that shows only on the wire is found within two days.

## Running plugins

- **Declared in the configuration** by its id (a reverse domain name, ADR 0012) and the path of an executable or a command with arguments. Strait never downloads, installs or updates a plugin.
- **One process per plugin per deployment,** started with the deployment, serving every instance and sync that uses it.
- **A cleared environment,** plus only the variables the configuration lists for that plugin. Secrets referenced from environment variables (ADR 0010) never reach it.
- **stdout carries only the protocol;** stderr goes to the engine's log, tagged with the plugin.
- **Every call has a deadline.** A call past it counts as a crash.
- **On a crash or a timeout,** the syncs using the plugin pause and are reported. The engine restarts it with backoff, then handshakes and probes again. In-flight batches replay and converge (Writes, below). Cursors move only on results the engine recorded, so nothing is lost.
- **The configuration keys** belong to the spec.

## Transport: the engine makes every request

- **A connector builds requests; the engine sends them.** In process, through the shared tower `Service` of ADR 0003. Out of process, through an `http.request` call back to the engine.
- **Every request carries a bucket.** The manifest names the buckets of each credential kind (`rest`, `graphql`, `search`…). The probe reports each bucket's limits for one instance and account or installation, so GitLab.com Free shows its 5,000 requests an hour.
- **The engine checks the budget, sends and counts.** Its own count of requests per bucket is a floor no connector can lower. It handles `429` and `Retry-After` itself, because they are standard HTTP. It logs `Deprecation` and `Sunset` headers, redacts tokens and sets the User-Agent (ADR 0010).
- **The connector reports what the response says about cost:** points spent, remaining, reset, a secondary-limit hit. That knowledge is the forge's: GitHub's GraphQL cost is in the response body (ADR 0008 trusts each response's own figures), and its secondary limits come back as a `403` with a particular message. A rate-limit scheme declared in the manifest would need JSON paths into bodies and conditions on messages, the low-code kit the research rejected. _Added after [the milestone spec](../spec/README.md): over the wire this is `http.cost`, a notification naming the response it is about. The engine's capabilities say whether it takes one._
- **Estimates stay with the connector** (ADR 0008). After a pass, the actual cost is the engine's count plus the connector's observations. The connector still reports how far its cursor got.

### Credentials

- **Tokens never reach a connector.** A connector declares, per credential kind, a **presentation scheme** from a closed set, and the engine fills the secret in:
  - a bearer header;
  - basic auth with a fixed username (GitHub's `x-access-token` for Git over HTTPS);
  - a named header (GitLab's `PRIVATE-TOKEN`);
  - a token exchange (below).

  A new scheme is a minor protocol version. _Amended by [ADR 0003](0003-rust-for-engine-and-core-connectors.md): a forge instance can have more than one origin, such as its API and its uploads origin. The engine presents a credential only to the origins of that credential's instance. The list comes from the configuration, with defaults for github.com (`github.com`, `api.github.com`, `uploads.github.com`), never from a connector. On GitHub Enterprise Server the API, uploads and Git share the instance's host. A connector that chose the origins would choose where tokens go: the same oracle the token exchange avoids._
- **Token exchange** covers GitHub App installation tokens (ADR 0010). The engine builds and signs the JWT itself: `iss` from the configuration, `iat` and `exp` set by the engine. It sends the JWT only to the API origin of the configured forge instance. The connector supplies the path, and the names of the token and expiry fields in the response, nothing else. The engine stores the token and renews it before it expires. A connector that chose the URL or the claims would make the engine a signing oracle: an App JWT mints installation tokens for every installation of the App for ten minutes.
- **The engine strips `Authorization` on any redirect to another origin.** GitHub's release assets redirect to signed storage URLs.
- _Added by [ADR 0017](0017-personal-namespaces.md): the Forgejo connector builds requests from a closed list of route templates. Under `/user` it holds exactly `GET /user` and `POST /user/repos`, so a personal destination's whole-account token never reaches the account's settings, keys, emails or applications. A test over every recorded and live run asserts it._
- **The protocol is not a sandbox.** Its only guarantees are token secrecy and the engine's request floor. Budgets are per account or installation (ADR 0010), so a plugin that misreports costs can starve a core connector using the same account.

### Git and blobs

- **The engine runs `git` and `git-lfs`** (ADR 0003). A connector's `git_remote(repository, side)` returns the remote URL and a presentation scheme; the engine fills in the credential.
- **Blob bytes never cross the protocol.** For an attachment or a release asset, the source connector returns a request descriptor. The engine streams the bytes into a blob handle it owns, counting them against the budget. The destination connector builds the upload request around that handle, and the engine streams the body.

## Operations

| Role | Operation | What it does |
|---|---|---|
| Session | `handshake` | Exchanges the connector's manifest and the engine's own capabilities; settles versions (ADR 0012) |
| Session | `probe(instance, credential)` | What is actually available there (Capabilities, below) |
| Destination | `probe_techniques(version, replica, scratch namespace)` | The neutralisation technique in use per syntax, and how each was proven (Proving neutralisation, below). _Added after [the milestone spec](../spec/README.md): the part of the probe that takes a replica to render in, and the one part that may write, in the scratch namespace alone._ |
| Source | `read(kind, origin)` | One object, or an outcome. _Amended after [#119](https://github.com/strait-sync/strait/issues/119): an issue comes with its comments where the engine asks for them_ |
| Source | `list(kind, scope, cursor)` | Objects changed since the cursor, and the new cursor; no cursor means a full read |
| Source | `cursor_now(kind, scope)` | A cursor at the present, before a provisioning read (ADR 0009) |
| Source | `detect(organization, cursor, known)` | The (repository, kind) pairs that changed, repository events (moved, archived, visibility), facts outside the model (`pushedAt`, size), the new cursor |
| Source | `actors(ids)` | For each id: the Actor, deleted, or unchanged. _Amended after [the milestone spec](../spec/README.md): it takes a cursor and answers the next batch of the ids, saying whether more are left and whether the connector takes a request for each_ |
| Source | `estimate(pass)` | Cost per bucket before a pass (ADR 0008) |
| Both | `keys(kind, scope)` | Keys and update stamps, never content: the reconciliation pass, resuming from `halted`, native objects. _Amended after [#119](https://github.com/strait-sync/strait/issues/119): and, for the reconciliation pass, each issue's number_ |
| Destination | `read(kind, key)` | One object as stored, or an outcome; read before write (ADR 0002) |
| Destination | `write(batch)` | Writes below |
| Destination | `find(kind, scope, filter)` | Candidates under a closed set of filters: `created_by_self_since(T)`, `origin_marker(m)`, `activity_since(T)`, `path(p)`. _Amended after [the milestone spec](../spec/README.md): each candidate names its replica, its copy and the origin its marker holds, checked exactly by the connector, or for a label or a milestone its fields as stored; a repository that may be a replica and that nothing proves Strait created comes apart, for a person to confirm. The scope is the namespace, or one replica of it, and the engine passes the accounts Strait has written as_ |
| Destination | `carriers(kind, replica, copy)` | The issues and merge or pull requests that carry a label or a milestone, in every state. _Added after [the milestone spec](../spec/README.md): the listing [ADR 0013](0013-source-deletions.md#labels-and-milestones-deleted-unless-a-native-object-uses-them) calls for before a label or a milestone is deleted. The connector says what carries it; the engine tells Strait's copies from native objects._ |
| Destination | `derive_path(name)` | A valid path for a source name, or why none can be hosted (ADR 0009) |
| Dialect | `parse(text, context)` | Reference spans of a source text, in bodies and titles (ADR 0007). _Amended by [ADR 0014](0014-destination-rules.md): and whether the text is closed, with nothing open at its end and no unmatched `</details>`._ |
| Dialect | `compose(text, resolved spans)` | Destination text: references formatted, destination-only syntax neutralised, quick actions escaped |
| Dialect | `url_of(origin)` | The source URL of an object, for link forms and the attribution header |
| Git and blobs | `git_remote`, `blob_source`, `blob_upload` | Above. _Amended after [the milestone spec](../spec/README.md): a `blob_upload` whose answer never came is sent again with when it was first sent, and the copies the engine already holds where it goes: the connector completes it on what it finds there by file name and size ([ADR 0015](0015-rejected-objects.md#uploads-amends-adr-0006))_ |

- **No escape hatch.** A need that fits none of these becomes a new named operation in a minor protocol version, never a `call(name, json)` that would let each connector make the protocol its own.
- _Added after [the milestone spec](../spec/README.md)._ **A call names its connection:** the instance, its URL, the key of its credential in the configuration and that credential's kind, never the secret. One process serves every instance and sync (Running plugins, above), and every call says which one it is for. `probe`, `keys` and `read` take two shapes of arguments each, such as a source's `read` and a destination's, and tag the arguments and the answer with which.
- **The engine passes the sync state in, never the reverse.** `detect` takes `known`, what the engine knows of the organization (counts per repository and kind, for GitHub's issue-count fast path). _Amended after [the milestone spec](../spec/README.md): and `collections_due`, whether the collection-listing cadence ([ADR 0008](0008-change-detection.md#labels-milestones-and-releases)) is due, so that GitHub's listing past the first 100 labels and releases runs at the engine's cadence. The engine keeps when that listing last ran; the connector reads only the flag._ A connector never reads the sync state.
- **GitHub's sweep, collection listings and fast path stay inside the GitHub connector** behind `detect`. The engine sees which scopes changed and schedules the reads.
- **A repository transfer is seen only on the source:** `detect` reports the event, and `read` returns `moved` with the new location, or `no_access`. A destination never transfers a replica; ADR 0009 makes it `orphaned`. A transferred issue is a tombstone with a successor: the engine renders the stub and the connector writes it.
- **Purging an object** (ADR 0005) needs no operation. The engine purges the sync state and the sync log, and the replica gets a redaction stub (an update) or a delete.
- **The dialect calls are batched per object.** A render makes one `parse` and one `compose` per object, not one per span.

### Outcomes

Each `read`, `write` item and `find` returns a result or one outcome from a closed set:

- `not_found`, `no_access`: kept apart. Where a forge answers `404` for both (GitLab), the connector checks access to the parent repository before saying `not_found` (ADR 0002).
- `moved` (successor origin or new location), `deleted`, `incomplete` (fields and reason, ADR 0004).
- `validation` (field when known): includes Forgejo's `403` on an out-of-range date, which is not lost access. _Amended after the conformance kit's first live runs: no longer. Forgejo answers that `403` only for an `updated_at` out of range, which Strait doesn't write ([ADR 0014](0014-destination-rules.md#milestone)), and takes any due date, so a `403` always means lost access._
- `rate_limited` (retry after), `cursor_unusable` (a resync per ADR 0008, which waits for confirmation where repeated listings are forbidden).
- `path_taken` (what holds the path), `refused` (the role it lacks, such as Owner to delete a replica).
- _Added by [ADR 0017](0017-personal-namespaces.md#a-destination-namespace-that-is-full):_ `namespace_full`, a repository create refused because the namespace holds as many repositories as it may. _Amended by [ADR 0015](0015-rejected-objects.md#a-500-on-a-write-amendment): or that failed alone, which is probably that._
- `protocol_error`, which only the engine assigns: a message the schema accepts but the generated types can't read (ADR 0012). _Amended below (Unreadable responses): never for a forge response a connector can't read._
- _Added by [ADR 0015](0015-rejected-objects.md):_ `unavailable`, which only the engine assigns: every `5xx`, timeout and network error. A connector may reclassify a `5xx` as `validation` only where the kit pins that the forge answers it for a refused body. The engine sorts every outcome into a class (transient, rejected, capability, repository).
- _Added by [ADR 0015](0015-rejected-objects.md#a-500-on-a-write-amendment):_ `failed_alone`, a write that got a `500` from an instance that answered a read right after: the object is probably at fault. The connector names that read with every write it builds, a `GET` on its route list. In process, the shared `Service` makes it; over the wire the engine does, as part of the same `http.request`, whose failure is then `failed_alone` rather than no reason. The engine saw both answers: a connector that says `failed_alone` where no request of the call failed so gets `protocol_error`. An outcome a connector makes of it is its own: a repository create that fails alone is `namespace_full` (ADR 0017).
- _Added after [the milestone spec](../spec/README.md)._ **`unanswered` is what a connector over the wire says instead of `unavailable`,** for a call or an item that needed an answer the forge never gave: it is a kind of failure, not an outcome, so that no message holds `unavailable` in either direction. The engine sent every request of the call, so it checks: `unanswered` where each request got its answer is a `protocol_error`. Any other outcome, whatever it is, becomes `unavailable` where more requests met no answer or an unpinned `5xx` than items say `unanswered`: the engine knows the call a request is for and not the item, and an outage must never read as a deletion. An outcome a connector stands by after the failure of a request it could do without, such as a cleanup, is so recorded one attempt later.

Any 2xx is success (Forgejo answers some `PATCH`es with `201`).

### Unreadable responses (amendment)

- **A forge response a connector can't read is not a `protocol_error`.** `protocol_error` stays about the protocol: a message between the engine and a connector that the generated types can't read. A body that doesn't decode into the forge's types, a field the connector needs that is missing, or a status it gives no meaning comes from the forge: an upgrade the connector doesn't know, a proxy's error page. It says nothing about the object being read or written.
- **The connector returns `unreadable_response`,** typed: where decoding stopped, the missing field, or the status. Never the forge's text (ADR 0016).
- **The engine records it as `unavailable`:** transient, the instance origin backs off (ADR 0015), and no cursor moves past it. Not a rejection: the next object would fail the same way, and a rejection record per copy would bury one forge-wide cause under hundreds of records.
- **A persistent one is a condition.** The engine keeps, per instance, when its current run of unreadable responses started, and an operation on that instance that succeeds ends the run. A run that has lasted one cycle is a degraded `status` condition naming the instance and its connector, escalating like a backoff (ADR 0016). It usually needs a new connector version, not more waiting, so it isn't folded into the backoff condition.
- **A minor protocol version,** like `unavailable`: no connector on an older minor sends it.

## Writes

- **A write carries replica objects.** A **replica object** is the canonical kind as Strait writes it to one destination: text already rendered for that destination, attribution in the body (ADR 0005), no Actor fields, and policy values where the replica's differ from the source's (`locked`, `homepage`).
- **Replica administration is an object kind,** `replica_settings`, written only to destinations: features turned off (CI, Pages, packages, wiki, merge requests), forking off, signposts, branch protection with `allow_force_push`, LFS off. The engine computes it from policy (ADRs 0002, 0009, 0010).
- **Each item names its action** (`create`, `update` or `delete`) and its **field mask**: the fields to set. A field outside the mask is left alone, and a field in the mask with no value is cleared. The engine computes the mask from capabilities, configuration, and the fields the source connector declares readable (ADR 0004). How it is stored is ADR 0012.
- **The engine states the end state; the connector picks the calls.** Locking every issue, GitLab's unlock-reopen-lock, Forgejo's separate lock call with its required reason, asking GitLab for the source number and taking the next free one on `409`, and re-reading after a create all happen inside `write`.
- **Writes to one repository go as a batch,** drawn from the destination's write queue (ADR 0008), with the choreography around the batch: an archived replica is unarchived once, written, then archived again. Around each object it would cost three calls per write.
- **A write or a batch replayed after a crash converges on the stated end state.** A crash after the unarchive leaves the replica unarchived; the replay archives it.
- **What a write returns, per item:** the destination key and number, the **written fingerprint** normalised from a re-read (create responses can't be trusted for dates: Forgejo returned the Unix epoch), fields the destination dropped or changed (GitLab drops `iid` without Owner), and any failed escape seen in the response (`commands_changes`, or returned text that differs). The engine reports drops as degraded and acts on a failed escape as ADR 0007 says. _Amended by [ADR 0014](0014-destination-rules.md): a dropped or changed field downgrades the capability for its scope, recorded once per scope; only a drop that depends on the value is degraded per object._
- **Read before write stays an engine step** (ADR 0002): the engine reads, compares with the written fingerprint, then writes. One-way objects have no base snapshot (ADR 0006).

## Capabilities

- **The manifest** is static: roles, object kinds, operations, credential kinds with their presentation schemes and buckets, the versions of each schema surface it speaks (ADR 0012), and the namespaces it owns.
- **The probe** runs per (forge instance, credential) at start, when the instance's version changes, when the account changes (ADR 0010), and daily. It returns:
  - the account (ADR 0010), token expiry, role, instance version and tier, and bucket limits;
  - per object kind, the fields the connector can read and write there;
  - which values of each fail-closed field the destination can hold, exactly or more strictly, and **its visibility values in order** (ADR 0009);
  - limits: object format, repository, asset and push sizes, whether an LFS server exists (ADR 0009);
  - whether keys-only listing and drift checking are possible;
  - neutralisation techniques per syntax, for bodies and titles, each with how it was proven (below);
  - the replica protections available and the autolink forms of the dialect.
- **The engine plans on manifest ∩ probe ∩ configuration.** Some switches are per-instance settings, not probes: tolerance for repeated listings (ADR 0008), and drift checking, which follows it (ADR 0002 as amended by 0008).
- **A write's outcome can downgrade a capability** for that instance and credential until the next probe, and the downgrade is reported. Forgejo's `403` on `updated_at` turns off writing it. _Amended by [ADR 0014](0014-destination-rules.md): for the capability's scope (instance, organization or repository), which the manifest states; a container probe reads finer scopes when a container joins and at each probe trigger; upgrades come only from a probe._ _Amended by [ADR 0016](0016-observability.md): a downgrade is kept in the sync state and lifted only by a probe whose result hash differs from the one recorded with it, or by `strait retry`; otherwise a restart would probe, write, be refused and downgrade again._
- **The engine declares its own capabilities** in the handshake, Terraform's `ClientCapabilities`, so H2 features reach connectors as optional flags rather than breaking changes.
- **`strait plan`** (ADR 0010) shows the probe result.

## Proving neutralisation

A probe never writes to a destination. Proof comes in three layers.

1. **Bodies and comments, through a read-only render endpoint.** The probe renders each declared technique through the destination's render endpoint: Forgejo's repository-scoped `POST /repos/{owner}/{repo}/markdown` in `comment` mode, GitLab's `POST /api/v4/markdown` with `gfm` and `project`. This holds only on a **release line** (a Forgejo major, a GitLab major.minor) where the kit has proven that the endpoint renders like the storage pipeline. On Forgejo 17.0.3 they matched for 42 strings and the endpoint created no notification; GitLab's equivalence is read from source. The top-level Forgejo `/markdown` has no repository context and proves nothing.
2. **A table of proven versions** ships with each connector release: the versions the kit proved each technique on, titles and quick actions included, which no render endpoint can prove. On a version in the table, its technique is used. _Amended after [the milestone spec](../spec/README.md): unless the render endpoint, on a line where it proves bodies (layer 1), shows the technique failing on the instance: what the instance does now wins over what the kit saw._ Otherwise each syntax takes a fallback that works by construction, whatever the parser, and is recorded as degraded:
   - **bodies on an unproven line:** inline code (ADR 0007);
   - **titles on GitLab:** inline code, as ADR 0007 already uses there: GitLab's title pipeline converts code spans before its reference filters run, and those filters skip code;
   - **titles on Forgejo:** a fullwidth sigil (`＃`, `！`, `＠`), which is no longer the character Forgejo links;
   - **GitLab quick actions:** no line of copied text starts with `/`; such a line is written as inline code. Detecting a failed escape afterwards is not enough: `/move` and `/clone` can't be undone, and `commands_changes` exists only on notes, while issue descriptions run quick actions too.
3. **An optional scratch namespace** on the instance, outside every destination, named by the person who configures it. The probe may write there to prove titles, quick actions, and render ≡ storage on an unproven line.

Detection on the write response (ADR 0007) stays, as the last line of defence, not as proof.

## Conformance kit

- **Connector-agnostic and live.** It runs against real forge instances, because specs aren't trustworthy: Forgejo's swagger marks the lock reason optional and the server requires it, and GitHub enforced its issue-search change on a day nobody announced.
- **What it checks**, per connector:
  - round trips, and that a replayed write or batch converges;
  - any 2xx is success; the status each forge uses for each error is pinned (Forgejo's validation `403`; _amended above, Outcomes: Forgejo has none_);
  - dates and fingerprints come from the re-read after a create;
  - `Deprecation` and `Sunset` headers reach the log;
  - an attribution header survives a write and a read back unchanged, `<!-- strait:attribution -->` and `<!-- /strait -->` markers included (ADR 0005); _amended by [ADR 0014](0014-destination-rules.md): every Strait block does, the footer and collapse hold after a source text that isn't closed, a source body with forged markers moves no block, and GitLab accepts and doesn't scope a converted `::` label;_
  - each declared neutralisation technique, and render ≡ storage per release line;
  - the path derivation rule (ADR 0009) and GitHub's `due_on` conversion (ADR 0004);
  - _added by [ADR 0015](0015-rejected-objects.md):_ each forge's `5xx` answers that mean `validation`, GitLab's acceptance of an explicit `iid` below the current highest, and its project uploads listing (version and role).
  It produces the table of proven versions.
- **The fake-forge example connector is the reference fixture** (ADR 0001), and lets the engine's tests run with no network.
- **CI and secrets:**
  - Pull requests from forks run the example connector over the wire and each connector's offline tests, with no secrets.
  - The live kit runs nightly on `main`, and on a pull request only after a maintainer adds a label. It runs in a protected environment holding the test org's tokens, and the label is dropped on each new push.
  - The kit's tokens are scoped to the test org only; _amended after [the milestone spec](../spec/README.md): but for one, a classic PAT of the kit's test user on GitHub, which makes the changes to the test org that a person would. The kit transfers a repository out of it, which GitHub documents for no fine-grained PAT. A classic one reaches all that its user does, so that user belongs to no other org, and collaborates on one repository alone, which holds nothing. It is no credential of Strait's: a connector still reads the test org with an App or a fine-grained PAT (ADR 0010)._
  - Third-party plugins run the kit themselves against their own instances. Strait's CI never runs plugins.

## Amendments to earlier ADRs

- **ADR 0001, horizon check.** The out-of-process condition holds, strengthened: no dynamic loading of any kind, and only workspace crates run in process.
- **ADR 0002, drift check.** A drift check needs the connector to report it possible in the probe, and the instance's repeated-listing setting (ADR 0008) to allow it.
- **ADR 0003, transport.** The engine's transport makes plugins' requests too, and holds every token. Git remotes come from connectors; the engine fills in the credential.
- **ADR 0004, reactions.** The engine renders reactions as text, as it does attribution.
- **ADR 0005, "defused".** The login in the header is defused by the destination connector's neutralisation, like any other text in the body, not by a separate step.
- **ADR 0006, cursors.** Cursors cross the protocol as opaque blobs in `list`, `detect` and `actors` results, and go back in as arguments.
- **ADR 0007, techniques.** On Forgejo 17.0.3:
  - inline code stops references in titles, so the fullwidth fallback is needed there only on unproven versions;
  - `#<!-- -->1` neutralises a reference in a body and displays exactly as `#1`. It must never create or break a `<!-- strait:` marker, so it is never applied inside Strait's header block (_[ADR 0014](0014-destination-rules.md): inside any of Strait's blocks_) and never yields the text `<!-- strait:`. It is removed exactly on read back (H2's return path);
  - a backslash and an HTML entity (`&#35;1`) fail, in bodies and titles.

  Proof comes in the three layers above. GitLab quick actions on an unproven version use the fallback by construction. Source URLs come from the source connector's `url_of`.
- **ADR 0008, actual cost.** "After the pass it reports what it actually spent" becomes: the engine counts requests, and the connector reports the costs it reads in responses. **Writes** go in batches per repository, with archive and lock choreography around the batch.
- **ADR 0009, declarations.** Path derivation is the operation `derive_path`; each destination's visibility order comes from its probe. Both join the declarations listed in the horizon check.
- **ADR 0010, credentials.** A connector declares a presentation scheme per credential kind and never sees a token. The GitHub App JWT is signed by the engine with claims it sets, and sent only to the forge instance's origin.
- **ADR 0010, configuration.** Plugins are declared by path or command, never downloaded, and start with a cleared environment.

## Considered options

- **WASM components in process** (Zed's model): sandboxed, and the engine supplies HTTP. Rejected: an in-process plugin is the combined-work risk ADR 0001 avoided.
- **Every connector out of process, core ones included:** proves the plugin path completely, but adds process supervision, per-call overhead and a second kind of artifact to the H1 release. Running core connectors over the wire nightly buys the proof without the cost.
- **Connectors doing their own HTTP and reporting costs:** tokens in every plugin, budgets on trust, retries reimplemented per plugin.
- **A rate-limit scheme declared in the manifest:** costs live in response bodies and error messages, so it grows into a low-code language.
- **Typed operations per kind** (`get_issue`, `create_comment`…): every new kind changes the protocol, which grows with the model.
- **The engine sequencing a write's calls:** moves each forge's choreography into the engine.
- **Choreography around each object:** three calls per write, and a crash leaves a replica unarchived.
- **Proving neutralisation by writing to the destination:** writes to someone's production organization. **Detecting failed quick actions after the fact only:** some can't be undone, and descriptions report nothing.
- **A token exchange whose URL and claims the connector supplies:** a signing oracle.

## Horizon check

- **H2 (N-to-N, two-way):** kept open. Roles are declared, so one connector can be source and destination on the same instance. The engine's capabilities reach connectors as flags. Field masks work per field, as a three-way merge does. A destination connector already parses its own dialect (`parse`), which the return path needs. Replayed writes converge.
- **H3 plugins:** kept open; this ADR is that door. Plugins run out of process (ADR 0001's condition), implement the trait core connectors implement, speak a protocol defined schema-first (ADR 0003's condition, ADR 0012), get budgets, scheduling and credentials from the engine, and prove themselves with the same kit.
- **H3 interconnection:** kept open. Budgets are per account across syncs, and probes are per instance.
- **H3 ForgeFed:** kept open. A ForgeFed connector would need HTTP signatures, a new presentation scheme in a minor version.
- **H3 point-in-time backups, CI translation:** not affected.
- **User extensions:** kept open. They would sit in the engine, between a source read and a destination write, on canonical and replica objects and on `namespaced_fields` (ADR 0004). The protocol doesn't need to know about them.

## Open questions

- **Render ≡ storage on GitLab** is read from source, not run, and on Forgejo it is verified for 17.0.3 only. The kit settles each release line.
- **Downloading attachments from GitHub's storage** through the engine's transport (ADR 0008, unverified).

## Not covered

- **The schema format, validation, versions and model evolution:** ADR 0012.
- **Detecting relation changes, and the sweep fields ADR 0009 relies on:** [ADR 0008](0008-change-detection.md). _Decided in [ADR 0008](0008-change-detection.md): the sweep reads the fields, 25 repositories a page; relations are found by an hourly probe of each repository's issue events listing._
- **Writes a destination rejects:** error handling (map fog). _Decided in [ADR 0015](0015-rejected-objects.md)._
- **What the status output shows:** observability (map fog). This ADR adds: downgraded capabilities, techniques used as fallbacks and why, a connector refused at handshake, the scratch namespace's last proof. _Decided in [ADR 0016](0016-observability.md)._
- **Where the user-extension point sits:** map fog.
- **The test org, its tokens and the nightly runner:** the spec.
