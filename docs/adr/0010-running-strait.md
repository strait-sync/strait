---
status: accepted
---

# Running Strait: one deployment, credentials by reference, commands through the daemon

A **deployment** is one long-running process, one TOML configuration file and one data directory, holding one or more **syncs**. The file is the only declarative input; the CLI never rewrites it. Forge instances, credentials, syncs and destinations are declared under keys that the sync state remembers, so a key the state knows can't be renamed or removed by an edit. Secrets are referenced, never inline. **Credentials** are declared once and referenced by syncs, and credentials on the same account share that account's budget. Strait records which account each one resolves to and refuses to run if it changes unasked. `strait run` holds the single-writer lock, and every other command reaches it through a Unix socket, or takes the lock itself when no daemon runs. The data directory holds the sync state, the sync log in its own file, and the Git cache. A backup of the state is stamped with its time, and a restored state writes nothing until `strait reconcile --adopt --since T` has found what Strait did after it. Git LFS downloads are held to an **LFS allowance** per source organization, so a first sync never disables someone's LFS or runs up their bill.

## Deployment

- **One process, one configuration file, one data directory,** holding one or more syncs. Each sync has exactly one source in H1 and any number of destinations.
- **Several syncs in one deployment share budgets.** Two organizations syncing to the same Codeberg account draw on one budget (ADR 0008), which two deployments couldn't do.
- **One writer per deployment** (ADR 0006). Several processes or workers need a different store.
- **A budget belongs to one deployment.** The 20% reserve (ADR 0008) assumes Strait is alone on a budget, apart from what a personal token's owner runs by hand. A personal token's limit is its account's, across all of that account's tokens, so the docs say not to share a credential, nor the account behind a personal token, across deployments or with other tools.

## Configuration

### Format

- **TOML, one file.** Native to Cargo and serde, no implicit typing. YAML's main Rust crate, `serde_yaml`, has been archived and marked deprecated since 2024, and YAML turns `no` into `false`.
- **A JSON Schema is generated from the Rust types** and published, so editors complete and check the file. _Amended by [ADR 0012](0012-schema-and-model-evolution.md): except fragments plugins own (credential kinds, per-instance settings), published in their manifests._
- **The file is the only declarative input.** Strait is configured by a file or the CLI: `strait init` writes a starter file and `strait config check` validates it. No command edits the file: a tool that rewrites a hand-edited file loses its comments and fights its owner's version control.

### Shape

```toml
[instances.github]
kind = "github"
url = "https://github.com"

[instances.home]
kind = "forgejo"
url = "https://git.example.org"

[credentials.acme-reader]
instance = "github"
kind = "github-pat"
token_file = "/run/secrets/github-acme"

[credentials.home-bot]
instance = "home"
kind = "token"
token_env = "STRAIT_HOME_TOKEN"

[syncs.acme]
source = { credential = "acme-reader", org = "acme" }

[syncs.acme.destinations.home]
credential = "home-bot"
org = "acme-replicas"
ceiling = "private"
```

Illustrative: the schema is the contract. _Amended by [ADR 0017](0017-personal-namespaces.md): a source and a destination take exactly one of `org` and `user`, the kind of their namespace, which the probe checks._ Selection, `auto_join`, opt-ins, retention, budget overrides and path overrides (ADR 0002, 0008, 0009) sit on the destination or the instance they configure.

### Keys the state knows

- **An instance's config key is its instance id.** ADR 0006's origin markers embed the instance id, and the glossary says a base URL can change. `config check` refuses renaming or removing an id the state knows, and allows changing its URL.
- **A destination's key follows the same rule.** Renaming it would turn every replica into a native repository blocking its own path. Changing the organization or group under a known destination key is refused as well.
- **A sync's key follows the same rule.** Changing a sync's source organization under a known key is refused: that is a new sync, under a new key.
- _Added by [ADR 0017](0017-personal-namespaces.md): each namespace's id is recorded beside its login. A login edit under a known key is allowed when it resolves to the recorded id; a renamed namespace stops its sync or destination until the file names the new login._
- **A base URL pointed at a different instance** is caught by the account check (Credentials, below): the account a credential resolves to isn't the one recorded.
- **Removing a destination or a whole sync** from the file puts its replicas in `stopped` and keeps their state, as leaving the selection does (ADR 0009). Dropping that state takes `strait forget-sync <key>`, never an edit.

### Secrets

- **Referenced, never inline.** `token_file` (systemd credentials, Docker and Kubernetes secrets) or `token_env`. A GitHub App's private key is always a file.
- **`config check` refuses an inline token,** so the file can live in Git.
- **Tokens are never logged.** The transport redacts them (the prototype already does).

### Reload

- **`strait reload`, or SIGHUP,** which does the same. No file watching: it reloads half-saved files.
- **A file that fails validation is rejected whole.** The running configuration stays, and the status output says the file was rejected and why.
- **Everything applies live,** within the rules above: selection, ceiling (lowering narrows first, ADR 0009), opt-ins, budgets, base URLs, new syncs and destinations.

### What the configuration does not hold

- **Redaction requests.** A Git-tracked file would keep the requester's identity in its history forever. A request is made by a command and lives in the sync state (amends ADR 0005). Redaction stays unbuilt in the milestone; the command name is reserved.

## Credentials

### Credentials and budgets

- **Declared once, referenced by syncs.** A fine-grained PAT has one resource owner, and an installation token covers one organization, so two source organizations on github.com need two credentials, possibly of the same user.
- **Budgets are per account, not per credential** (amends ADR 0008). The key becomes (instance, account or installation, bucket). GitHub limits personal tokens per user, across all of that user's tokens, so two fine-grained PATs of one user share one budget. An App installation has its own. Strait knows the account from the account check (below).

### What each forge supports in the milestone

| Forge | Supported | The docs lead with |
| --- | --- | --- |
| GitHub (source) | Fine-grained PAT; a GitHub App the self-hoster registers | The App, for organizations. A fine-grained PAT to try Strait out (`strait plan`) |
| GitLab (destination) | PAT of a dedicated user; PAT of a group service account; group access token | GitLab.com: a service account with Owner. Self-managed: a group access token with Owner |
| Forgejo (destination) | Access token of a dedicated user | The same |

- **Classic GitHub PATs are not supported.** Their scopes reach every organization the user belongs to.
- _Added by [ADR 0017](0017-personal-namespaces.md): a personal source is read only with that user's own fine-grained PAT or an App installed on their account, and the docs lead with the PAT there. A personal Forgejo destination is written only with its owner's own token, since nobody else can create repositories in a user namespace; the probe refuses any other account._
- **No OAuth flows in the milestone.** OAuth is how a hosted offer gets tokens, and GitLab's API Terms (1.3.2) forbid handing tokens to third parties (legal research note, private).
- **A GitHub App's installation tokens** last one hour. Strait mints them itself from the App's private key (an RS256 JWT, then `POST /app/installations/{id}/access_tokens`). _Amended by [ADR 0011](0011-connector-protocol.md): the engine signs the JWT with claims it sets, sends it only to the instance's origin, and never gives a connector the key or the token._
- **Why the App leads for organizations:** its budget is its own and larger (12,500 requests an hour for a 500-repository installation, against a PAT's 5,000, ADR 0008), and it doesn't belong to a person who may leave. An installation token can't call `GET /orgs/{org}/issues?filter=all` (`404`), but ADR 0008's sweep doesn't use it. It reads an issue's `body_html`, whose signed attachment URLs download without a token (ADR 0008). Measured on 2026-12-10.
- **Why service accounts on GitLab.com:** a regular dedicated user takes one of GitLab.com Free's five seats in a private top-level group. Service accounts (Free since 18.11) and group-token bots take none, and a service account's PAT can be made non-expiring by the group Owner. Group access tokens need Premium on GitLab.com (research note, private). Measured on 2026-12-10 on a Free group: the service account is offered Owner, and with it sets an issue's `iid` and `created_at`, narrows a project from public to private and widens it back, and archives and unarchives. It isn't listed on the group's Seats tab.

### The account behind a credential

- **Strait records which account each credential resolves to,** at first use.
- **A credential that now resolves to another account** (a rotated token belonging to someone else) stops `run` and `reload` until `strait credential accept <key>`. On a destination, the new account may be unable to edit the old one's comments. _Amended by [ADR 0015](0015-rejected-objects.md): this warning is dropped. The new account is probed like any credential, and a destination below the required role is refused; with that role, it can edit the old one's copies._ On a source, it may see fewer repositories, which ADR 0009's access check would otherwise have to tell apart from deletions.
- **The state keeps every account Strait has written as on each instance.** "Strait's account" in adoption and drift checks (ADR 0006) means any of them.
- **Old copies the new account can't edit** go through the path for writes a destination rejects, still unspecified (error handling, map fog). _Decided in [ADR 0015](0015-rejected-objects.md): no separate path. A missing role is a capability downgrade; a `refused` on one object while the probe reports the role present is a per-object rejection._

### Expiry

- **GitLab:** PATs expire within 365 days by default. Strait reads `expires_at` from `GET /personal_access_tokens/self`, which answers for a group access token too (GitLab CE 19.6.3).
- **GitHub:** fine-grained PATs expire within 366 days under an organization's default policy. Strait reads the `GitHub-Authentication-Token-Expiration` response header, which GitHub sends on every response to a fine-grained PAT (`2027-01-09 21:40:57 UTC`). An absent header means the PAT doesn't expire (not measured: only expiring PATs were tried). An installation token's `expires_at` comes in the response that mints it.
- **Forgejo:** access tokens never expire.
- **The status output warns 30 days ahead,** configurable, and again when a credential starts failing (ADR 0002's `disconnected`).

### GitLab destinations without Owner

Owner is the role that keeps GitLab's issue numbers and dates (ADR 0004, research note, private). Of the operations ADR 0009 needs, these require Owner on GitLab ([permissions](https://docs.gitlab.com/user/permissions/), [projects](https://docs.gitlab.com/user/project/working_with_projects/)):

| Operation | Role | Without Owner |
| --- | --- | --- |
| Change a project's visibility (narrowing) | Owner | Never needed under a `private` ceiling |
| Set an issue's `iid`, `created_at`, a note's `created_at` | Owner | Degraded: GitLab drops them silently, so the connector checks the role up front |
| Archive and unarchive | Owner | Degraded: replicas don't follow archiving; reported |
| Delete a project (`strait replica delete`) | Owner | Refused by the forge; reported, and a person deletes by hand |
| CI/CD settings | Maintainer | Unaffected: set off in the create request. A Maintainer can turn them back on later, and so can any other Maintainer |
| Rename, change the path | Maintainer | Unaffected |
| Branch protection, `allow_force_push` | Maintainer | Unaffected |

- **The rule:** a GitLab destination whose account is Maintainer but not Owner is accepted only with `ceiling = "private"`. Nothing then ever needs narrowing, and visibility is a fail-closed field. `config check` refuses a looser ceiling there.
- **Below Maintainer, a GitLab destination is refused.** _Amended by [ADR 0015](0015-rejected-objects.md): below Write on its replicas, a Forgejo destination is refused._ _Amended after [the milestone spec](../spec/README.md): and so is one whose account can't create repositories in the organization ([Forgejo destinations](#forgejo-destinations))._
- **Measured on GitLab CE 19.6.3:** a Maintainer creates a project with CI, Pages, packages, the container registry and the wiki off in the create request, they read back off, and a push containing `.gitlab-ci.yml` starts no pipeline. The same push to a project with CI left on, on the same instance with no runner, starts one (`pending`). A Maintainer is refused a visibility change and archiving (`403`). GitLab.com was not measured. The rule stands.
- **Settings someone turns back on** on a replica (CI first): [Replica settings drift](https://github.com/strait-sync/strait/issues/3).

### Forgejo destinations

_Added after [the milestone spec](../spec/README.md)._ ADR 0015 sets Write on the replicas as the Forgejo minimum. Write covers issues, comments, releases and the lock, but not the repository operations ADR 0009 needs. From Forgejo v17.0.3's code:

| Operation | Role | Below it |
| --- | --- | --- |
| Create a repository in the organization (`POST /orgs/{org}/repos`) | Organization Owner, or member of a team allowed to create repositories (`can_create_org_repo`) | Refused (`403`): no replica can be provisioned, so the probe refuses the destination |
| Settings and features, visibility, archive and unarchive, rename (`PATCH /repos/{owner}/{repo}`) | Admin on the repository | Refused (`403`) |
| Delete a repository (`strait replica delete`) | Organization Owner | Refused by the forge; reported, and a person deletes by hand |
| Lock an issue (`PUT /repos/{owner}/{repo}/issues/{index}/lock`) | Write on issues | Refused (`403`) |
| Git pushes, issues, comments, releases, labels, milestones | Write | Refused (`403`) |

- **A creator that isn't Owner becomes Admin.** When an account that isn't an organization Owner creates a repository through a team allowed to create repositories, Forgejo adds it as a collaborator with Admin on that repository ("Make creator repo admin if it wasn't assigned automatically"). So on the replicas Strait creates, that account can do everything in the table except delete them.
- **A team with Admin access to a repository can't delete it.** The delete route requires the owner access mode. On an organization's repository, a team's access mode is its own, so a team with Admin access gives Admin, and only the Owners team gives Owner. An Admin collaborator can't delete either.
- **Token scopes.** A Forgejo token carries scopes per route group: organization (create, delete), repository (settings, Git, releases) and issue (issues, comments, the lock), each at write. The docs list them, and the kit pins the full list, including what the activity feed `reconcile --adopt` reads needs. The probe doesn't check them: it never writes, so it can't test a write scope, and listing tokens doesn't tell the connector which one is its own, since it never sees the token (ADR 0011). A missing scope surfaces as a `403` on the first write that needs it, whose message names the required scope. That `403` is an outcome downgrade for its scope (ADR 0014), and the report names the missing token scope.
- **The docs lead with Owner:** a dedicated user who is Owner of the dedicated organization ADR 0009 recommends. That organization has no human members, so Owner there gives nobody any access, and it is the only setup in which `strait replica delete` works.
- **The probe reads** `GET /users/{username}/orgs/{org}/permissions` for the organization: `is_owner`, and `can_create_repository` for a team allowed to create repositories. On each existing replica it reads the `permissions` of `GET /repos/{owner}/{repo}`: `push` for Write (on code, which Git pushes need) and `admin` for Admin.
- **The probe refuses** a Forgejo destination whose account has neither `is_owner` nor `can_create_repository`, or has no `push` on a replica it already has (ADR 0015). **It degrades** two things, reported once per scope: deletion without `is_owner`, as on GitLab; and a replica without `admin`, whose settings and archiving are then not held for that repository. A narrowing such a replica can't take halts it (ADR 0009).
- **`FORCE_PRIVATE`.** An instance with this setting refuses a non-admin widening a repository to public (`422`) and silently creates a repository asked for as public as private. A `422` on widening, or a read-back that finds a replica still private, a public create on a Codeberg-like destination included, downgrades the widening capability for the instance: the replica stays private, which is fail-closed, and the loss is reported, never silent.
- **Read from code**, Forgejo v17.0.3: `routers/api/v1/api.go` (route guards: `reqAdmin()` on the repository `PATCH`, `reqOwner()` and `tokenRequiresRepoOwnerScope()` on its `DELETE`, `reqRepoWriter` on the lock, `reqBasicOrRevProxyAuth()` only on creating and deleting tokens), `routers/api/v1/repo/repo.go` (`CreateOrgRepo`, `CreateUserRepo`, `Edit`, `Delete`), `routers/api/v1/org/org.go` (`GetUserOrgsPermissions`), `routers/api/v1/permissions/token_requires_scopes.go`, `models/organization/org_user.go` (`CanCreateOrgRepo`, `IsOrganizationAdmin`), `modules/repository/create.go` (`CreateRepositoryByExample`), `modules/repository/delete.go` (`CanUserDelete`), `models/perm/access/repo_permission.go` (`GetUserRepoPermission`), `services/convert/repository.go`, `routers/api/v1/permissions/req_admin.go`, `routers/api/v1/permissions/req_owner.go`.

### User-Agent

`strait/<version> (+https://github.com/strait-sync/strait)` on every request, as GitLab's API Terms (1.3.3) ask. Nothing in it identifies the deployment.

## Process model

- **`strait run` is the product:** a long-running daemon. ADR 0008's bounds (changes in 5 minutes, deletions in 24 hours, Actors in 1 hour) and its write queues assume a scheduler that keeps running, and a first import can take a day on GitLab.com.
- **`strait run --once`** sweeps every scope once, runs the reconciliation pass if it is due, drains the write queues and exits. Next-due times live in the sync state, so runs from cron still honour the bounds roughly. It exists for the README demo, tests and a first look; the docs say it carries no latency guarantee. _Amended by [ADR 0016](0016-observability.md): a sync with no completed sweep within `stale_after`, a deployment setting (3 cycles by default), is stale; the docs tell cron users to set it above their cron interval._
- **No GitHub-hosted Actions deployment.** A whole-organization sync on GitHub-hosted runners is doubtful under GitHub's Actions terms (legal research note, private). The docs don't present one.

### Reaching the daemon

- **A Unix socket in the data directory,** `control.sock`, mode 0600. Being able to open the socket is the authorisation; nothing listens on TCP in H1. Unix socket paths are limited to about 108 bytes, so `control_socket` overrides the path.
- **The CLI is a client.** When no daemon runs, the CLI takes the lock and runs the same command in-process, through the same code. _Amended by [ADR 0016](0016-observability.md): `status` and `log` never take the lock; with no daemon, or a socket that doesn't answer, they read the state and the log read-only. The docs show `sudo -u strait strait status` for monitoring checks._
- **In a container,** `docker exec strait strait status` works without extra setup.
- **The control messages are a versioned schema,** Apache-2.0 under ADR 0001 ("everything a third party needs to talk to Strait"). The CLI embeds the engine for in-process runs, so the CLI is AGPL-3.0-or-later. A hosted dashboard or a network API carries the same messages over another transport. _Amended by [ADR 0012](0012-schema-and-model-evolution.md): schema-first, in the protocol's JSON Schema source, with their own version._

### Jobs

- **Long commands run as jobs inside the daemon:** `reconcile --adopt`, `verify`, `resync`. _Amended after [the milestone spec](../spec/README.md): `verify` is reserved, not built in the milestone, which ships without drift checks ([ADR 0002](0002-destinations-are-replicas.md))._
- **Jobs are recorded in the sync state,** so a daemon restart resumes an adopt instead of losing it.
- **The CLI follows a job's progress** and can detach (`--detach`). `strait jobs` lists them, and `strait jobs follow <id>` reattaches.

## Commands

| Command | What it does | Decided in |
| --- | --- | --- |
| `init` | Writes a starter configuration file | |
| `config check` | Validates the file against the schema and the state's known keys | |
| `run [--once]` | The daemon, or one cycle | |
| `reload` | Re-reads the file (as SIGHUP) | |
| `status [<repo>] [--sync <s>] [--destination <d>] [--all] [--json]` | The status output: conditions by tier, exit code 0 to 3 | ADR 0016 |
| `log [<repo>] [--kind <k>]… [--since <T>] [--follow] [--json]` | Lists sync-log entries, never their overwritten content | ADR 0016 |
| `log show <entry-id>` | Prints one entry, its overwritten content included | ADR 0016 |
| `plan` | Read-only: what a first run would provision, at which visibility, which repositories would not be provisioned and why, estimated duration, Git and LFS volume against the LFS allowance. _Amended by [ADR 0017](0017-personal-namespaces.md): and each budget's estimated share, the forks it excludes, cross-sync path clashes, and a Codeberg selection over 100 repositories_ | |
| `resume <repo> --destination <d>` | Leaves `halted` or `missing` | ADR 0006, ADR 0009 |
| `resync <repo> [--destination <d>]` | Reads a repository from its source again in full, and clears its rejection records | ADR 0008, ADR 0015 |
| `retry [<repo>] [--destination <d>] [--object <origin>]` | Deletes the rejection records in scope, so those copies are retried at the next drain; reads nothing by itself | ADR 0015 |
| `replica keep\|delete <repo> --destination <d>` | The decision ADR 0009 asks a person for: an `orphaned` replica, or one its destination can't hold after narrowing. `keep` moves an orphaned replica to `stopped`, and records that the operator keeps a replica its destination can't hold. `delete` deletes the replica and forgets its state | ADR 0009 |
| `refs purge <repo> (--ref <ref> \| --commit <sha>)` | Purge by ref: deletes matching `refs/strait/*` on destinations and in the cache, never `refs/strait/replica` | ADR 0009 |
| `log purge <object>…` | Sync-log purge by object: drops the overwritten content of every correction on them. Not redaction | ADR 0002, ADR 0005 |
| `verify [<repo>] [--destination <d>]` | An on-demand drift check. _Amended after [the milestone spec](../spec/README.md): `verify` is reserved, not built in the milestone, which ships without drift checks ([ADR 0002](0002-destinations-are-replicas.md))._ | ADR 0002 |
| `reconcile --adopt [--since <T>] [--destination <d>]` | Recovers a lost or restored state | ADR 0006, below |
| `state backup <path>` | A consistent, stamped snapshot of the sync state | Below |
| `state restored <T>` | Stamps a state restored by other means (Litestream, a disk snapshot) as being from T | Below |
| `credential accept <key>` | Accepts a credential's new account | Above |
| `forget-sync <key>` | Drops the state of a sync removed from the file | Above |
| `jobs [follow <id>]` | Lists or reattaches to jobs | Above |
| `redact` | Reserved, not built (ADR 0005) | |

- **A command that deletes something** (`replica delete`, `forget-sync`, `refs purge`) prints exactly what it will delete and requires `--yes` or an interactive confirmation.
- **A command that names a decision nobody is waiting for is refused:** `replica keep` on a replicating repository does nothing and says so.

### Addressing

- **A repository is named by its source full name,** resolved against the state's **last-known** source name at command time. An `orphaned` repository has no current source name, and a rename can't redirect a queued command.
- **An ambiguous name is refused,** with the candidates listed: a repository recreated under an old name (ADR 0009) shares that name with its orphaned predecessor.
- **`id:<n>`** names a repository by its source id, unambiguous within a source instance. Where two source instances share an id, it is refused with the candidates listed, like an ambiguous name; an instance-qualified form comes when a second source instance is supported, after the first milestone.
- **A destination is named by its config key.**

## Data directory

- **One `--data-dir`:** `$XDG_STATE_HOME/strait` by default, `/var/lib/strait` in the container image.
  - `state.sqlite`: the sync state. Precious.
  - `log.sqlite`: the sync log, in its own file (amends ADR 0006).
  - `git/`: the bare cache per source repository, with its LFS objects. Relocatable on its own (`git_cache_dir`) to a bigger or cheaper disk.
  - `lock`: the single-writer lock.
  - `control.sock`: the control socket.
- **A local filesystem only.** SQLite locking over NFS is unreliable; `config check` warns when it detects a network filesystem.

### The sync log in its own file

- **Why:** it holds other people's overwritten text under a 30-day retention, and a purge by object must reach it (ADR 0002, 0005). In its own file it can be left out of backups, so a backup can't stretch that retention or escape a purge.
- **Write order, since two SQLite files don't commit together:** for a write the sync log records, the entry is committed first, then the destination write, then the sync state. A crash leaves at worst an entry for a correction that didn't happen; the next pass re-reads, and either writes again, with a new entry, or finds nothing to do. The docs say an entry records an attempt.
- **Restoring without `log.sqlite`** loses the correction history and overwritten content. Sync is unaffected.

### The Git cache

- **Refetched from the source if lost,** except that it isn't free: every LFS object is downloaded again, against the source organization's LFS quota. `plan` and the restore docs say so.

## An expected rendering is never drift

- **If read before write finds a copy exactly as Strait would render it now from the source, it isn't drift,** whatever the written fingerprint says. The written fingerprint is refreshed, and nothing is logged (amends ADR 0002).
- **What it covers:** a crash between the destination write and the sync-state commit, and a state restored from before Strait's last writes.

## Backup and restore

- **`strait state backup <path>`** snapshots `state.sqlite` through SQLite's online backup API, consistent while the daemon runs, and stamps the copy as a backup taken at T. The live file never carries the stamp. The docs point at the command: a raw `cp` of a WAL database in use isn't consistent.
- **A stamped state writes nothing** until `strait reconcile --adopt --since T` has run. `strait state restored <T>` stamps a state restored by other means. The docs say to pick an earlier T when unsure: too early costs reads, too late creates duplicates.
- **Continuous WAL replication** (Litestream, for example) keeps T to seconds. The docs describe it, with `state restored` after a restore.

### What `reconcile --adopt --since T` does

It finds what Strait did on each destination after T, without reading every replica. ADR 0006's full adopt stays for a lost state.

| Kind | GitLab | Forgejo | Recognised by |
| --- | --- | --- | --- |
| Repository created after T | Group projects sorted by `created_at`, newest first, until older than T: one paginated listing per group | Organization repositories, filtered on `created_at`: one paginated listing per organization | `refs/strait/replica` (below), plus: GitLab's `creator_id` is one of Strait's accounts; Forgejo's activity feed has a `create_repo` by one of them |
| Issue created after T | Group issues with `author_id`, `updated_after`, `non_archived=false`, all states: one paginated listing. _Amended after [the milestone spec](../spec/README.md): not `created_after`, since with Owner Strait gives an issue its source's creation date_ | `/repos/issues/search` with `owner`, `created=true`, `since`, `state=all`; `since` is updated-since, so filter on `created_at`: one paginated listing | ADR 0006's origin marker |
| Comment created after T | The account's events, `action=commented`, `after` the day before T (day-granular, the day excluded): one paginated listing. _Amended after [the milestone spec](../spec/README.md): two days before, since the day is the instance's, then kept by the event's own date_ | The account's activity feed, newest first, paged back to T: one paginated listing | Origin marker |
| Release created after T | Group releases: one paginated listing per group | Releases of every repository: one call each | Origin marker and author |
| Label or milestone created after T | Labels and milestones of every project: two calls each | Labels and milestones of every repository: two calls each | Fields exactly match a source object with no copy in the state; a milestone must also be created after T. ADR 0006's rule for pending labels and milestones, not adoption of native objects |
| Copies Strait edited after T | Group issues with `updated_after`; notes of each such issue (one call per issue) | `/repos/issues/search` with `since`; comments per repository with `since` (one call per repository) | Below |

- **Refreshing edited copies.** A restored state holds stale written fingerprints, and read before write would report Strait's own edits as drift. For each copy updated after T, Strait re-reads the source and renders it. If the destination matches, the rule above applies: the written fingerprint is refreshed. If not, the copy is queued as behind and rewritten from the source, and the overwritten content is logged as a possible correction: Strait can't tell its own older write from drift.
- **Recognising repositories on Forgejo.** Org repositories there have no creator field, and anyone with write access can push the marker ref. The activity feed's `create_repo` entry is the authorship check. A candidate without one (feed cleanup on, or the entry gone) is reported for a person to confirm, never adopted on the marker alone. The docs state the condition for that confirmation to be safe: ADR 0009's dedicated organization with no human members.
- **Cost:** a handful of paginated listings per destination, plus calls per repository for the kinds no listing covers.
  - **GitLab:** two calls per project (labels, milestones), and one per issue updated after T (its notes).
  - **Forgejo:** about three calls per repository, for every repository (releases, labels, milestones), and one more for comments updated after T. The activity feed records publishing a release, but no edits and no labels or milestones, so the per-repository listings stay. For 500 repositories, about 2,000 calls, within Forgejo's default budget of 5,000 an hour (ADR 0008).
  - GitLab's events are kept 3 years; Forgejo's feed is kept unless an admin turns on its cleanup (365 days when on).
- **A crash between creating a repository and pushing its marker,** combined with a restore from before it, leaves an unmarked replica that blocks its own path. That is reported for a person to resolve.

## The repository marker

- **`refs/strait/replica`**: right after creating a replica, before its settings and any other ref, Strait pushes an empty orphan commit whose message carries the repository's origin marker, in ADR 0006's encoding (amends ADR 0009's provisioning order).
- **Both destinations keep it:** the prototype showed `refs/strait/*` survives gc on Forgejo and housekeeping on GitLab.com (prototype, private). A plain clone doesn't fetch it, and forges don't show it.
- **Purge by ref never touches it.**

## Git LFS

- **On by default.** Whole-organization backup is the promise.
- _Amended by [ADR 0017](0017-personal-namespaces.md): per source namespace, a personal account's included._ **An LFS allowance per source organization and billing month,** because GitHub bills LFS downloads to the repository's owner, whoever downloads them. Developers' clones draw on the same quota. On GitHub Free, going over without a payment method disables LFS for the organization until next month. The default is 5 GiB, half the Free quota, and can be configured.
- **Counted by Strait,** from the sizes in the pointer files, which it knows before downloading. Where the credential can read the organization's billing usage (the "Administration: read" permission), Strait also reads the actual figure and uses whichever leaves less. That is optional and stays out of the quick start.
- **When the allowance is spent,** a repository whose new refs need LFS objects not yet copied keeps those refs, and the releases on their tags, waiting until the next month, and this is reported. Its other forge objects keep syncing. Pushing pointer-only refs isn't an option: GitLab rejects a push whose LFS objects aren't uploaded.
- **A repository being provisioned doesn't wait whole** (amends ADR 0009's provisioning order, which puts LFS before refs and issues). Steps 3 to 6 go on: labels, milestones, issues with their comments and relations, attachments. Refs and releases wait, and so does the final widening of visibility, so the replica stays at its creation visibility and in `provisioning` until they land.
- **Copies already written keep receiving source changes** while refs and releases wait. Write queues derive from the sync state, not from the authority state, so a replica that stays in `provisioning` for a month doesn't freeze its issues. ADR 0009 says only that changes made during provisioning are caught "afterwards".
- **`lfs = false` on a destination** copies no LFS objects and turns LFS off on its replicas, so pointers are accepted as plain files. It is a degradation, reported, never silent. It is fixed when a replica is created; changing it takes a resync.
- **A Forgejo destination without an LFS server** (`LFS_START_SERVER` is off by default): a repository with LFS objects is not provisioned there, with that reason (amends ADR 0009), unless the destination has `lfs = false`. Then its pointers are pushed as plain files, a reported degradation.

## Packaging

- **An OCI image** with matching `git` (>= 2.41) and `git-lfs` is the recommended way to run the daemon.
- **Static Linux binaries** (x86_64, aarch64) and macOS binaries on GitHub Releases, and `cargo install strait`.
- **An example systemd unit** in the docs.
- **Windows is not supported in the milestone** (file locking, the `git` CLI path). A door left open, not closed.

## Amendments to earlier ADRs

- **ADR 0002, read before write.** A copy found exactly as Strait would render it now is never drift; the written fingerprint is refreshed.
- **ADR 0005, redaction.** "The request lives in the configuration" becomes: the request is made by a command and lives in the sync state. A Git-tracked configuration would keep the requester's identity in its history.
- **ADR 0006, storage.** The sync log moves from a table in the same store to its own file, `log.sqlite`, written before the destination write and the sync state.
- **ADR 0006, Strait's account.** "Strait's account" means any account the state has recorded for that credential's instance.
- **ADR 0006, lost state.** `strait reconcile --adopt --since T` adds a narrow adopt after a restore. Its labels and milestones complete by exact fields, the rule ADR 0006 gives pending ones, not by name.
- **ADR 0008, budget key.** (forge instance, credential, bucket) becomes (forge instance, account or installation, bucket): credentials on the same account share one budget. Its open question on installation tokens moves to the credential test ticket.
- **ADR 0009, provisioning order.** `refs/strait/replica` is pushed right after the repository is created.
- **ADR 0009, Owner on GitLab.** A Maintainer is accepted under a `private` ceiling (GitLab destinations without Owner, above).
- **ADR 0009, provisioning and LFS.** When the LFS allowance is spent, steps 3 to 6 go on; refs, releases and the final widening wait.
- **ADR 0009, not provisioned.** A new reason: a repository with LFS objects on a Forgejo destination without an LFS server, unless the destination has `lfs = false`.
- **ADR 0009, kept tips.** Purge by ref never touches `refs/strait/replica`.

## Considered options

- **One source organization per deployment:** puts "the source" at the top of the configuration, a shape N-to-N would have to break, and two deployments on one Codeberg account would each spend the whole budget.
- **One-shot runs as the primary mode:** ADR 0008's bounds and write queues need a scheduler that remembers.
- **YAML:** easier nesting, but its main Rust crate is deprecated, and implicit typing.
- **Commands that edit the configuration:** they fight hand edits and version control.
- **Inline secrets:** the file couldn't be committed.
- **A local HTTP admin API:** a listener to secure for no gain over a socket. **A request inbox in the data directory:** no answer for the CLI, no progress.
- **The sync log in the state file:** every state backup would carry other people's overwritten text past its retention.
- **Restore, then a full adopt:** reads every replica once, which is slow on a large organization and, on GitLab.com, close to the repeated export its terms ban.
- **A marker in the repository description or topics:** visible, and editable by any maintainer.
- **Deleting and recreating labels after a restore:** deleting a label on GitLab strips it from every issue. _Amended by [ADR 0013](0013-source-deletions.md): a label deleted at the source is deleted on a replica only when no native issue or merge or pull request carries it._
- **A marker in every label and milestone description:** visible noise, and forgeable.
- **LFS off by default, or on without an allowance:** the first breaks the whole-organization promise, the second can disable someone's LFS for a month.

## Horizon check

- **H2 (N-to-N, two-way):** kept open. A sync's shape (one source, its destinations) does assume one direction. H2 adds a direction per destination, or a new kind of sync, and an H1 file stays valid under either. A deployment already holds a list of syncs, and budgets are per account, so a link that reads and writes the same instance spends one budget.
- **H3 plugins:** kept open. A plugin connector declares its own credential kinds in the schema. The control schema is Apache, so third parties can build clients.
- **H3 interconnection:** kept open. Budgets are shared across syncs, and instances are first-class keys.
- **H3 ForgeFed:** not affected.
- **H3 point-in-time backups:** not affected. A state backup is a recovery aid, not a backup of anyone's content.
- **The hosted offer** (out of scope, not a horizon): not closed. The control messages can travel over a network transport, the store interface (ADR 0006) can take Postgres, and OAuth can become a credential kind.

## Open questions

- **GitLab's issue `updated_at` after a new note** is touched through a throttle, so `updated_after` may miss an issue whose only change after T is a note. The events listing covers created notes; edited notes are the gap.
- **Whether GitHub counts an LFS batch request without a download** as bandwidth.
- **Whether a new GitHub account's LFS budget defaults to $0.**
- **When GitHub's LFS billing month resets** (the calendar month, or the account's billing date), which sets when the LFS allowance renews.

## Not covered

- **What the status output shows and how:** observability (map fog). This ADR names what it must surface: a rejected file, expiring credentials, a changed account, the LFS allowance, waiting refs, jobs, decisions waiting for a person. _Decided in [ADR 0016](0016-observability.md)._
- **Writes a destination rejects,** including old copies a new account can't edit: error handling (map fog). _Decided in [ADR 0015](0015-rejected-objects.md)._
- **The connector protocol, and how a plugin declares credential kinds:** [ADR 0011](0011-connector-protocol.md). _Decided in [ADR 0011](0011-connector-protocol.md), which also declares plugins in the configuration by path or command, never downloaded, started with a cleared environment._
- **The SaaS offer:** out of scope.
