# CLI and configuration

The deployment, its configuration file, the commands, the data directory, the status output, the logs and packaging. ADR 0010 decides how Strait runs, ADR 0016 what it shows. ADR 0010's TOML shape is illustrative and the schema is the contract [ADR 0010](../adr/0010-running-strait.md#shape), so this file names every key the ADRs only describe; each such name is on the README's list of names the spec gives. Plugin keys are PROTO-15 to PROTO-17. The control messages that carry these commands follow PROTO-6: their own versioned surface, JSON-RPC 2.0 framed as newline-delimited JSON over the control socket.

## Deployment

- **CLI-1.** A deployment is one long-running process, one TOML configuration file and one data directory, holding one or more syncs. The file is the only declarative input; no command edits it [ADR 0010](../adr/0010-running-strait.md#deployment) [ADR 0010](../adr/0010-running-strait.md#format).
- **CLI-2.** The file is found with `--config <path>`, else `$STRAIT_CONFIG`, else `$XDG_CONFIG_HOME/strait/strait.toml`, and `/etc/strait/strait.toml` in the container image. The data directory is `--data-dir`, `$XDG_STATE_HOME/strait` by default, `/var/lib/strait` in the image [ADR 0010](../adr/0010-running-strait.md#data-directory).
- **CLI-3.** A JSON Schema is generated from the engine's types and published, with plugins' fragments slotted in (PROTO-5); `strait init` writes a starter file and refuses to overwrite one; `strait config check` validates a file against the schema and against the keys the state knows, and changes nothing [ADR 0010](../adr/0010-running-strait.md#format) [ADR 0012](../adr/0012-schema-and-model-evolution.md#one-schema-three-versioned-surfaces).

## Configuration keys

- **CLI-4.** Durations are written as a number and a unit (`30s`, `5m`, `1h`, `90d`), sizes as a number and a binary unit (`5GiB`). A key left out takes its default. Keys the ADRs already name are cited to them; every other name below is the spec's.
- **CLI-5. Deployment keys,** at the top level of the file:

  | Key | Default | Set by |
  | --- | --- | --- |
  | `cycle` | `5m`, never below `1m` | ENG-9 [ADR 0008](../adr/0008-change-detection.md#work-and-priority) |
  | `attribution_bound` | `1h`; Actor checks run at a quarter of it | ENG-10 [ADR 0008](../adr/0008-change-detection.md#actors) |
  | `relation_probe_interval` | `1h`, never below `cycle` | ENG-10 [ADR 0008](../adr/0008-change-detection.md#relations) |
  | `collection_listing_interval` | `1h` | ENG-10 [ADR 0008](../adr/0008-change-detection.md#labels-milestones-and-releases) |
  | `rejected_retry_interval` | `24h` | ENG-14 [ADR 0015](../adr/0015-rejected-objects.md#retry-triggers) |
  | `stale_after` | 3 × `cycle` | [ADR 0016](../adr/0016-observability.md#liveness) |
  | `escalate_after` | `24h` | [ADR 0016](../adr/0016-observability.md#escalation) |
  | `expiry_warning` | `30d` | [ADR 0010](../adr/0010-running-strait.md#expiry) |
  | `log_retention` | `90d` | ST-28 [ADR 0002](../adr/0002-destinations-are-replicas.md#sync-log) |
  | `log_content_retention` | `30d` | ST-28 [ADR 0005](../adr/0005-attribution-as-text.md#sync-log-purge-amends-adr-0002) |
  | `log_format` | `"text"`, or `"json"` | [ADR 0016](../adr/0016-observability.md#format-and-output) |
  | `git_cache_dir` | `<data dir>/git` | GIT-4 [ADR 0010](../adr/0010-running-strait.md#data-directory) |
  | `control_socket` | `<data dir>/control.sock` | [ADR 0010](../adr/0010-running-strait.md#reaching-the-daemon) |

  `stale_after`, `escalate_after`, `log_format`, `git_cache_dir` and `control_socket` are ADR names; the others are the spec's.
- **CLI-6. Instance keys,** in `[instances.<id>]`, the id being the instance id (CLI-12):

  | Key | Default | Set by |
  | --- | --- | --- |
  | `kind` | required: `github`, `gitlab`, `forgejo`, or a plugin id (PROTO-16) | [ADR 0010](../adr/0010-running-strait.md#shape) |
  | `url` | required: the base URL | [ADR 0010](../adr/0010-running-strait.md#shape) |
  | `origins` | for `https://github.com`: `github.com`, `api.github.com`, `uploads.github.com`; otherwise the origin of `url` | [ADR 0011](../adr/0011-connector-protocol.md#credentials) |
  | `repeated_listings` | `false` when `url`'s host is `gitlab.com` or `codeberg.org`, `true` otherwise | ENG-11 [ADR 0008](../adr/0008-change-detection.md#the-reconciliation-pass) |
  | `reserve` | `0.2` of every window | ENG-3 [ADR 0008](../adr/0008-change-detection.md#budgets) |
  | `[instances.<id>.budgets.<bucket>]`: `windows = [{ limit, period }]`, `serial` | read from the forge's headers; Forgejo's `api`: `[{ limit = 5000, period = "1h" }]`, `serial = true`; Forgejo's `git`: no limit; GitHub's `git`: `[{ limit = 15, period = "1s" }]` | ENG-2, FJ-4, GIT-7 [ADR 0008](../adr/0008-change-detection.md#budgets) |
  | `[instances.<id>.backoff]`: `initial`, `max` | `30s`, `30m` | ENG-13 [ADR 0015](../adr/0015-rejected-objects.md#transient-failures) |
  | `scratch_namespace` | none: no scratch proofs. Refused in or under a namespace a sync names on the instance | NEU-19 [ADR 0011](../adr/0011-connector-protocol.md#proving-neutralisation) |
  | `[instances.<id>.settings]` | a plugin's own settings (PROTO-16) | [ADR 0012](../adr/0012-schema-and-model-evolution.md#one-schema-three-versioned-surfaces) |

  `kind` and `url` are ADR names; the others are the spec's.
- **CLI-7. Credential keys,** in `[credentials.<key>]`: `instance` and `kind` (required); exactly one of `token_file` and `token_env` for a token; for `kind = "github-app"`, `app_id`, `installation_id` and `private_key_file` (required, a file always). Kinds: `github-pat` (fine-grained), `github-app`, and `token` for GitLab and Forgejo, whatever kind of GitLab token it is; a plugin's kinds come from its manifest (PROTO-16). `instance`, `kind`, `github-pat`, `token`, `token_file` and `token_env` are ADR names; `github-app`, `app_id`, `installation_id` and `private_key_file` are the spec's [ADR 0010](../adr/0010-running-strait.md#shape) [ADR 0010](../adr/0010-running-strait.md#secrets) [ADR 0010](../adr/0010-running-strait.md#what-each-forge-supports-in-the-milestone) [ADR 0011](../adr/0011-connector-protocol.md#credentials).
- **CLI-8. Sync keys,** in `[syncs.<key>]`: `source = { credential, org }` or `source = { credential, user }`, exactly one of `org` and `user` (ADR names), and `lfs_allowance`, the LFS allowance of the source namespace per billing month, `5GiB` by default (GIT-22) [ADR 0010](../adr/0010-running-strait.md#shape) [ADR 0010](../adr/0010-running-strait.md#git-lfs) [ADR 0017](../adr/0017-personal-namespaces.md#namespaces).
- **CLI-9. Destination keys,** in `[syncs.<key>.destinations.<key>]`:

  | Key | Default | Set by |
  | --- | --- | --- |
  | `credential`, and exactly one of `org` and `user` | required; `org` is the GitLab group path or the Forgejo organization, `user` a Forgejo user's personal namespace | [ADR 0010](../adr/0010-running-strait.md#shape) [ADR 0017](../adr/0017-personal-namespaces.md#namespaces) |
  | `ceiling` | `"private"`; a Codeberg destination must set it, to `"public"` | ENG-60, SCOPE-2 [ADR 0009](../adr/0009-organization-lifecycle.md#the-ceiling) |
  | `include`, `exclude` | rules matching `name` (a glob), `visibility`, `fork`, `archived`, `template`, `topics`; by default every repository but forks; on Codeberg, public repositories only | ENG-58 [ADR 0009](../adr/0009-organization-lifecycle.md#selection) |
  | `auto_join` | `true` | [ADR 0009](../adr/0009-organization-lifecycle.md#selection) |
  | `paths` | a table from a repository (full name or `id:<n>`) to its path; none | [ADR 0009](../adr/0009-organization-lifecycle.md#paths) |
  | `lfs` | `true` | GIT-24 [ADR 0010](../adr/0010-running-strait.md#git-lfs) |
  | `keep_overwritten_tips` | `90d`; `0` turns it off | GIT-16 [ADR 0009](../adr/0009-organization-lifecycle.md#kept-tips) |
  | `keep_rewritten_tips` | `false`; `true` means `90d`, or a duration | GIT-17 [ADR 0009](../adr/0009-organization-lifecycle.md#kept-tips) |
  | `archive_orphaned` | `false` | ENG-63 [ADR 0009](../adr/0009-organization-lifecycle.md#orphaned) |
  | `[…protections]`: `lock_issues`, `signposting`, `features_off`, `forking_off` (GitLab), `branch_protection` (GitLab), `create_private` | each `true`, except `create_private`, `false` on Codeberg; whenever `create_private` is `false`, the replica is created at its final visibility and signposting is set before any content is pushed (GIT-30) | ENG-67, ENG-68 [ADR 0002](../adr/0002-destinations-are-replicas.md#protecting-the-replicas-strait-creates) [ADR 0009](../adr/0009-organization-lifecycle.md#what-strait-sets-on-the-repositories-it-creates) |

  `credential`, `org`, `user`, `ceiling` and `auto_join` are ADR names; the others are the spec's. A rule matches when every field it names matches; a repository is selected when it matches an `include` rule and no `exclude` rule. Setting `include` or `exclude` replaces that list's default.
- **CLI-10.** A destination is on Codeberg when its instance's `url` host is `codeberg.org`; a GitLab.com instance is one whose `url` host is `gitlab.com`. Those are the only hosts the defaults above single out [ADR 0009](../adr/0009-organization-lifecycle.md#the-ceiling) [ADR 0008](../adr/0008-change-detection.md#the-reconciliation-pass).

## Validation and reload

- **CLI-11.** `config check`, and every load, refuse a file with: an inline token (any credential with a secret value instead of `token_file` or `token_env`); a GitLab destination whose account is Maintainer without Owner and whose `ceiling` is looser than `"private"`; a Codeberg destination without an explicit `ceiling = "public"`; a plugin case of PROTO-17; a source or destination with both or neither of `org` and `user`, or whose probed namespace is of the other kind; a `user` on a GitLab destination, until the test of SCOPE-25 lands; a `user` source whose credential isn't that user's own (GH-9); a personal Forgejo destination whose token isn't its owner's (FJ-6). They warn when the data directory sits on a network filesystem [ADR 0010](../adr/0010-running-strait.md#secrets) [ADR 0010](../adr/0010-running-strait.md#gitlab-destinations-without-owner) [ADR 0009](../adr/0009-organization-lifecycle.md#the-ceiling) [ADR 0010](../adr/0010-running-strait.md#data-directory) [ADR 0017](../adr/0017-personal-namespaces.md#namespaces).
- **CLI-12.** Keys the state knows: an instance's key is its instance id, and renaming or removing a known one is refused, while changing its `url` is allowed; a known destination key can't be renamed or point at another namespace; a known sync key can't change its source namespace. A namespace is the one its recorded id names: editing its login is allowed when the new login resolves to that id (ENG-91). Removing a destination or a sync puts its replicas in `stopped` and keeps their state (ENG-59); `strait forget-sync <key>` drops it [ADR 0010](../adr/0010-running-strait.md#keys-the-state-knows) [ADR 0017](../adr/0017-personal-namespaces.md#identity-of-a-namespace).
- **CLI-13.** `strait reload`, or SIGHUP, re-reads the file; nothing watches it. A file that fails validation is rejected whole: the running configuration stays, and the status output shows the rejection and why. Everything else applies live: selection, ceiling (lowering narrows first), opt-ins, budgets, base URLs, new syncs and destinations [ADR 0010](../adr/0010-running-strait.md#reload).
- **CLI-14.** A credential that now resolves to another account stops `run` and `reload` until `strait credential accept <key>` [ADR 0010](../adr/0010-running-strait.md#the-account-behind-a-credential).

## Running and reaching the daemon

- **CLI-15.** `strait run` is the daemon. `strait run --once` sweeps every scope once, runs the reconciliation pass only where it is due, drains the write queues and exits; next-due times are in the sync state (ST-18), and it carries no latency guarantee [ADR 0010](../adr/0010-running-strait.md#process-model).
- **CLI-16.** The daemon listens on `control.sock`, mode 0600, and nowhere else. The CLI is a client: with no daemon, it takes the writer lock and runs the same command in process, through the same code. `status` and `log` never take the lock (CLI-24) [ADR 0010](../adr/0010-running-strait.md#reaching-the-daemon) [ADR 0016](../adr/0016-observability.md#reaching-the-state-amends-adr-0010).
- **CLI-17.** `reconcile --adopt` and `resync` run as jobs in the daemon, recorded in the sync state so a restart resumes them. The CLI follows a job's progress and can `--detach`; `strait jobs` lists them and `strait jobs follow <id>` reattaches [ADR 0010](../adr/0010-running-strait.md#jobs).
- **CLI-18.** Every request carries the User-Agent `strait/<version> (+https://github.com/strait-sync/strait)`, which identifies no deployment [ADR 0010](../adr/0010-running-strait.md#user-agent).

## Commands

- **CLI-19.** The commands are ADR 0010's table, with ADR 0016's `status` and `log` and ADR 0015's `retry`: `init`, `config check`, `run [--once]`, `reload`, `status`, `log`, `log show`, `plan`, `resume`, `resync`, `retry`, `replica keep|delete`, `refs purge`, `log purge`, `reconcile --adopt [--since <T>]`, `state backup`, `state restored`, `credential accept`, `forget-sync`, `jobs`, and PROTO-21's `connector serve` [ADR 0010](../adr/0010-running-strait.md#commands) [ADR 0015](../adr/0015-rejected-objects.md#strait-retry-amends-adr-0010) [ADR 0016](../adr/0016-observability.md#strait-log-amends-adr-0010).
- **CLI-20.** `verify` and `redact` are reserved: each prints that it isn't built in this release and exits 1, doing nothing [ADR 0010](../adr/0010-running-strait.md#commands) [ADR 0010](../adr/0010-running-strait.md#jobs) [ADR 0005](../adr/0005-attribution-as-text.md#redaction).
- **CLI-21.** A command that deletes something (`replica delete`, `forget-sync`, `refs purge`, and `log purge`, which the spec adds to ADR 0010's list under the same rule) prints exactly what it will delete and runs only with `--yes` or an interactive confirmation; without a terminal and without `--yes`, it exits 1 having deleted nothing [ADR 0010](../adr/0010-running-strait.md#commands).
- **CLI-22.** A command that names a decision nobody waits for is refused, saying so: `replica keep|delete` on a replica that is neither `orphaned` nor held by a destination that can't hold it after narrowing; `resume` on a repository neither `halted` nor `missing`; and, as the spec's own additions under ADR 0010's rule, `credential accept` on a credential whose account hasn't changed and `forget-sync` on a key still in the file [ADR 0010](../adr/0010-running-strait.md#commands) [ADR 0009](../adr/0009-organization-lifecycle.md#leaving-halted-missing-and-orphaned).
- **CLI-23.** Addressing: a repository is named by its source full name, resolved against the state's last-known source name; an ambiguous name is refused with the candidates listed; `id:<n>` names a repository by its source id, unambiguous within a source instance; where two source instances share an id, it is refused with the candidates listed, and an instance-qualified form comes when a second source instance is supported, after the first milestone. A destination is named by its config key. An object, for `--object`, is named by its origin as `<instance>:<kind>:<key>`, the form `strait retry` prints; the ADRs leave the form open, and the spec sets it [ADR 0010](../adr/0010-running-strait.md#addressing).
- **CLI-24.** Usage errors exit 3 on every command, as ADR 0016 sets for `status`, so one exit-code table holds whatever command a monitoring check runs [ADR 0016](../adr/0016-observability.md#exit-code).

## Status and logs

- **CLI-25.** `strait status [<repo>] [--sync <s>] [--destination <d>] [--all] [--json]` shows conditions by tier, one summary line per destination and per sync, conditions grouped by tier then destination and kind, each line naming the command that resolves it. Informational conditions show with `--all`; global conditions are in every filtered view; per-kind listings (`--rejected`, `--not-provisioned`, `--capabilities`) drill down [ADR 0016](../adr/0016-observability.md#layout) [ADR 0016](../adr/0016-observability.md#filters-and-drill-down).
- **CLI-26.** `status` exits with the worst tier in its view: 0 informational at most, 1 degraded, 2 action needed (escalations included), 3 unknown (an unreadable state, a usage error, an internal error) [ADR 0016](../adr/0016-observability.md#exit-code).
- **CLI-27.** `status` and `log` never take the writer lock. With a daemon, they ask over the socket; with none, or a socket that doesn't answer within a short timeout, they open `state.sqlite` and `log.sqlite` read-only, mark what only a daemon knows as `unknown`, and say which mode they ran in [ADR 0016](../adr/0016-observability.md#reaching-the-state-amends-adr-0010) [ADR 0016](../adr/0016-observability.md#strait-log-amends-adr-0010).
- **CLI-28.** `status --json` is the control messages' status shape (PROTO-6): every condition unaggregated, with kind, tier, escalated flag, scope, since and its record, times in RFC 3339 UTC. Condition kinds are an open enum, each carrying its tier [ADR 0016](../adr/0016-observability.md#--json).
- **CLI-29.** A sync with no completed sweep within `stale_after` is stale. On start, if the last completed sweep is older than `stale_after`, the daemon writes one `gap` entry [ADR 0016](../adr/0016-observability.md#liveness).
- **CLI-30.** `strait log` lists entries (time, kind, scope or origin, copy, a one-line summary with no text from the object) with ADR 0016's filters; overwritten content is printed only by `log show <entry-id>`, one entry at a time, and `--json` follows the same rule; `log show` on expired or purged content says so; `--follow` streams from the daemon or polls `log.sqlite` read-only [ADR 0016](../adr/0016-observability.md#strait-log-amends-adr-0010).
- **CLI-31.** Process logs go to stderr through `tracing`, plain text or JSON lines (`log_format`), levels set with `RUST_LOG`, `info` by default. A line never carries a person's text or identity: no titles, bodies, comments, label or milestone names, file names, logins, emails or forge response bodies. Requests are logged by route template with ids as fields, URLs without their query string, and never a token. Protocol frames at `trace` show type, id and size, never payload [ADR 0016](../adr/0016-observability.md#content) [ADR 0016](../adr/0016-observability.md#levels) [ADR 0016](../adr/0016-observability.md#format-and-output).

## Data directory, backup and restore

- **CLI-32.** The data directory holds `state.sqlite`, `log.sqlite`, `git/` (relocatable with `git_cache_dir`), `lock` and `control.sock`, on a local filesystem only [ADR 0010](../adr/0010-running-strait.md#data-directory) [ADR 0010](../adr/0010-running-strait.md#the-sync-log-in-its-own-file).
- **CLI-33.** `strait state backup <path>` snapshots `state.sqlite` through SQLite's online backup API, consistent while the daemon runs, and stamps the copy as taken at T; the live file is never stamped. A stamped state writes nothing until `strait reconcile --adopt --since T` has run. `strait state restored <T>` stamps a state restored by other means [ADR 0010](../adr/0010-running-strait.md#backup-and-restore).
- **CLI-34.** `plan` is read-only: what a first run would provision, at which visibility, what wouldn't be provisioned and why, the estimated duration, and Git and LFS volume against the LFS allowance, including the LFS a lost cache would download again; each budget's estimated share for the first run and the steady state; the forks the selection excludes, with their sizes; for a personal source, how many private repositories the credential sees; path clashes with other syncs (ENG-89); a Codeberg destination whose selection exceeds 100 repositories; and, for a personal destination under a public ceiling, the recommendation to turn on Forgejo's "Hide activity from profile page" [ADR 0010](../adr/0010-running-strait.md#commands) [ADR 0010](../adr/0010-running-strait.md#the-git-cache) [ADR 0017](../adr/0017-personal-namespaces.md#budgets-and-the-lfs-allowance-amends-adr-0010) [ADR 0017](../adr/0017-personal-namespaces.md#activity-and-attribution).

## Packaging

- **CLI-35.** An OCI image with `git` 2.41 or later and `git-lfs` is the recommended way to run the daemon. Static Linux binaries (x86_64, aarch64) and macOS binaries are on GitHub Releases, and `cargo install strait` works. The docs carry an example systemd unit. Windows is not supported in the milestone [ADR 0010](../adr/0010-running-strait.md#packaging).

## Acceptance

Against the example connector, a fake clock, and fixture configuration files.

- **CLI-A1** (CLI-3, CLI-11). `config check` refuses an inline token; a GitLab destination whose probed account is Maintainer without Owner and whose `ceiling` is `"public"`, and accepts it with `"private"`; a Codeberg destination with no `ceiling` and one with `ceiling = "private"`, and accepts one with `ceiling = "public"`; it warns on a network filesystem; it never writes the file, and `init` refuses to overwrite one.
- **CLI-A2** (CLI-12). With a state that knows `instances.home`, `config check` refuses renaming it and accepts changing its `url`; it refuses renaming a known destination key, pointing it at another group, and changing a known sync's source organization; removing a destination puts its replicas in `stopped`.
- **CLI-A3** (CLI-13, CLI-14). A reload with an invalid file keeps the running configuration, which goes on syncing, and the status output shows "configuration rejected" with the reason; a valid reload lowering a ceiling narrows before other writes; SIGHUP does the same as `reload`; a credential resolving to a new account stops `run` until `credential accept`.
- **CLI-A4** (CLI-24, CLI-26). `status` exits 0 with only informational conditions, 1 with a degraded one, 2 with an action-needed or escalated one, and 3 for an unreadable state and for an unknown flag; `strait resume --bogus` exits 3.
- **CLI-A5** (CLI-16, CLI-27, CLI-29). With no daemon, `status` and `log` work from the files read-only, say so, show `unknown` for daemon-only figures, and never create or take `lock`, even while another process holds it; with a stale socket file, they fall back within the timeout; a daemon starting after a gap writes one `gap` entry.
- **CLI-A6** (CLI-23). With a repository recreated under the name of its orphaned predecessor, `status acme/api` is refused with both candidates listed, and `status id:<n>` reaches each; a name is resolved against the last-known source name after a rename.
- **CLI-A7** (CLI-1, CLI-2, CLI-4 to CLI-10). Every key in CLI-5 to CLI-9 left out takes the stated default, checked against the generated schema; a key set takes effect; `cycle = "30s"` is refused; Codeberg and GitLab.com are recognised by host; a selection with `include = [{ visibility = "public" }]` and `exclude = [{ name = "tmp-*" }]` selects as CLI-9 says; a Codeberg destination with no `create_private` creates a replica whose final visibility is public as public, with signposting before its first push, and the same destination with `protections.create_private = true` creates it private and widens it last.
- **CLI-A8** (CLI-15, CLI-17). `run --once` sweeps, drains and exits, and runs the reconciliation pass only when its next-due time has passed; a `reconcile --adopt` job survives a daemon restart, `--detach` returns at once and `jobs follow` reattaches.
- **CLI-A9** (CLI-19 to CLI-22). Every command in CLI-19 parses; `verify` and `redact` print that they aren't built and exit 1; `replica delete`, `forget-sync`, `refs purge` and `log purge` list what they would delete and do nothing without `--yes` or a confirmation; `replica keep` on a replicating repository and `resume` on a replicating one are refused, naming why.
- **CLI-A10** (CLI-25, CLI-28, CLI-30). The status layout groups by tier with resolving commands; `--json` validates against the control schema, with an unknown condition kind still carrying its tier; `log` never prints overwritten content, `log show` does, and on expired content says so; `--follow` streams new entries.
- **CLI-A11** (CLI-18, CLI-31). Over a recorded run at `trace`, no process-log line holds a title, body, login, file name, token, query string or concrete path with an id in it, and every request carries the User-Agent.
- **CLI-A12** (CLI-32 to CLI-34). `state backup` taken while the daemon writes restores to a consistent state stamped T, which writes nothing until `reconcile --adopt --since T`; `state restored` stamps a copied file; `plan` changes nothing on any forge or in the state.
- **CLI-A13** (CLI-35). The release pipeline builds the image, the static binaries and the macOS binaries; the image's `git --version` is 2.41 or later and `git lfs version` runs.
- **CLI-A14** (CLI-8, CLI-9, CLI-11, CLI-12, CLI-34). `config check` refuses a source with both `org` and `user` and one with neither, a `user` on a GitLab destination, and a `user` source probed as an organization; with a state that knows a namespace's id, it accepts a login edit resolving to that id and refuses one resolving to another; `plan` on a personal source and destination shows each budget's share, the excluded forks with their sizes, the private-repository count, a path clash with another sync, and the hide-activity recommendation under a public ceiling.
