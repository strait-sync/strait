# Configuration

Strait reads one TOML file: `--config <path>`, else `$STRAIT_CONFIG`, else `$XDG_CONFIG_HOME/strait/strait.toml`. Strait reads it when it starts: a `--once` run takes an edit on its next run, and the daemon once restarted.

`strait init` writes a starter file there, for you to fill in, and never over a file that exists already.

The file is checked before anything runs. A key Strait doesn't know is refused, with the line it is on, and so is an inline `token`: secrets stay in files or environment variables. A key left out takes its default. [Checking the file](#checking-the-file) says how to find a problem before a run does.

Durations are a whole number and a unit, `s`, `m`, `h` or `d`, such as `"30s"`, `"5m"`, `"1h"` or `"90d"`; `"0"` alone means none.

This page lists **every key the preview reads, and only those**. A test in Strait's CI compares the tables below with the keys the binary parses, and fails when they differ. Some keys are parsed but not acted on yet: their row says so.

## A complete file

```toml
# strait.toml
[instances.github]
kind = "github"
url = "https://github.com"

[instances.forgejo]
kind = "forgejo"
url = "https://forgejo.example"

[credentials.github-acme]
instance = "github"
kind = "github-pat"
token_file = "/etc/strait/secrets/github-acme"

[credentials.forgejo]
instance = "forgejo"
kind = "token"
token_env = "STRAIT_FORGEJO_TOKEN"

[syncs.acme]
source = { credential = "github-acme", org = "acme" }

[syncs.acme.destinations.forgejo]
credential = "forgejo"
org = "acme-replicas"
keep_rewritten_tips = "30d"

[syncs.acme.destinations.forgejo.protections]
lock_issues = false
```

The names in brackets are yours to choose: an instance id (`github`), a credential name (`github-acme`), a sync name (`acme`) and a destination name (`forgejo`). Choose all but the credentials' before the first run: Strait then [holds you to them](#names-strait-recorded).

## Checking the file

```sh
strait config check
```

says what a run would refuse of the file, all at once, without a run: it changes neither the file, nor what Strait recorded, nor anything on a forge. It takes `--config` and `--data-dir` as `strait run` does, and works while the daemon runs. It checks:

- the file itself, stopping at the first problem there: an unknown key, a value of the wrong form, an inline token, a Codeberg destination without `ceiling = "public"`;
- the [names Strait recorded](#names-strait-recorded) in the data directory;
- each source and destination, by asking its forge: that the credential works and is still [the account Strait knows](credentials.md#when-a-credential-becomes-another-accounts), that the namespace exists and is of the kind the file says, that a personal one is reached with its own user's credential, and that the account's role is enough, such as Owner of a GitLab group for a `ceiling` above `"private"`.

It doesn't look at the replicas, so it can't say that Strait's account lacks a right on one of them: a run does.

Each problem is a line on standard error, and the command exits `1`. With none, it exits `0`. A forge that asked Strait to wait more than a minute isn't asked: the line then says that the namespace wasn't probed.

It also warns, without failing, when the data directory is on a network filesystem such as NFS or SMB, where Strait's state can be corrupted. Every command that uses the data directory logs the same warning.

**In an editor.** Strait publishes a [JSON Schema of the file](strait.schema.json), with which an editor completes the keys, describes them and underlines most mistakes; `strait config check` finds the rest. The file `strait init` writes names its release's schema on its first line, for the editors that read it there, such as those that use Taplo:

```toml
#:schema https://raw.githubusercontent.com/strait-sync/strait/v<version>/docs/guide/src/strait.schema.json
```

## Names Strait recorded

What Strait copied is recorded under the file's names. Once a run has reached a source or a destination, Strait refuses a file that would lose track of what it copied there:

| In the file | What you can do | What is refused |
| --- | --- | --- |
| An instance | Change its `url`, when the forge moves to another address. | Renaming or removing it. |
| A sync | Remove it: its replicas stay as they are, and what Strait knows of them is kept. Put back, it resumes. | Giving it another source namespace, or renaming it once it has reached a destination. |
| A destination | Remove it, with the same effect. | Giving it another namespace, or renaming it. |

A file that renames something, or moves it to another instance, stops every command. Where only the `org` or the `user` changed, Strait asks the forge first: a namespace you renamed there is still the same one, and the file follows its new name ([the limits](limits.md#the-limits)). Another namespace gets nothing, and the run counts a failure.

To copy to another namespace, add a destination with a name of its own. Credentials can be renamed.

## Top level

Each duration here is longer than `0` and at most `"3650d"`: another is refused.

| Key | Default | Meaning |
| --- | --- | --- |
| `cycle` | `"5m"` | How often `strait run` sweeps every source. Never below `"1m"`: `"30s"` is refused. Strait starts no read the cycle's share of the rate limits can't hold: it waits for the next cycle ([Running Strait](running.md#the-cycle)). |
| `attribution_bound` | `"1h"` | How long a renamed or deleted GitHub account may still show under its old login on replicas. Strait checks the accounts it credits at a quarter of it ([When an account is renamed or deleted](replicas.md#when-an-account-is-renamed-or-deleted)). |
| `relation_probe_interval` | `"1h"`, or `cycle` when longer | How often each sync asks its source's repositories for relations between issues added or removed with no other change to either issue ([Relations](replicas.md#relations-between-issues)). Refused below `cycle`. |
| `collection_listing_interval` | `"1h"` | How often each sync lists its source's labels, milestones and releases in full. A change to one beyond the first 100 is seen only then. |
| `rejected_retry_interval` | `"24h"` | How long Strait waits before it tries again an object that [made the destination fail](replicas.md#what-forgejo-refuses), or a branch or tag one of its protections refused ([What Forgejo refuses](replicas.md#what-forgejo-refuses)). |
| `stale_after` | 3 × `cycle` | Parsed; the preview doesn't act on it yet. |
| `escalate_after` | `"24h"` | Parsed; the preview doesn't act on it yet. |
| `expiry_warning` | `"30d"` | How long before a GitHub or a GitLab token expires Strait warns of it in the log ([When a token expires](credentials.md#when-a-token-expires)). |
| `log_retention` | `"90d"` | Parsed; the preview doesn't act on it yet. |
| `log_content_retention` | `"30d"` | Parsed; the preview doesn't act on it yet. |
| `log_format` | `"text"` | `"text"` or `"json"`. Parsed; the preview doesn't act on it yet. |
| `git_cache_dir` | `<data dir>/git` | Where Strait keeps a bare Git cache of each source repository. |
| `control_socket` | `<data dir>/control.sock` | Parsed; the preview doesn't act on it yet. |

## Instances

`[instances.<id>]`: a forge Strait talks to. `kind` and `url` are required.

| Key | Default | Meaning |
| --- | --- | --- |
| `instances.<id>.kind` | required | `"github"`, `"forgejo"` or `"gitlab"`. A GitLab is a destination only. |
| `instances.<id>.url` | required | The instance's root URL, such as `"https://github.com"` or `"https://forgejo.example"`. |
| `instances.<id>.origins` | see meaning | The origins Strait presents this instance's credentials to, such as `["git.example", "api.example"]`. By default `github.com`, `api.github.com` and `uploads.github.com` for `https://github.com`, and the origin of `url` otherwise. A token never goes anywhere else. With a `"github-app"` credential, they must include the API's own, `api.github.com` for `https://github.com`. |
| `instances.<id>.reserve` | `0.2` | The share of each rate-limit window Strait never spends, left for you and your other tools. From `0` up to, not including, `1`. |
| `instances.<id>.budgets.<bucket>.windows[].limit` | per bucket | A budget window's number of requests. |
| `instances.<id>.budgets.<bucket>.windows[].period` | per bucket | A budget window's length, a duration. |
| `instances.<id>.budgets.<bucket>.serial` | per bucket | `true` to send one request of this bucket at a time. |
| `instances.<id>.backoff.initial` | `"30s"` | How long Strait waits before retrying an origin that failed or asked it to slow down. The wait doubles on each failure… |
| `instances.<id>.backoff.max` | `"30m"` | …up to this. |
| `instances.<id>.repeated_listings` | see meaning | Whether a source instance tolerates a full listing of each repository's issues every day, which finds [the deletions the cycles missed](replicas.md#when-an-issue-is-deleted-or-transferred). By default `false` for `https://gitlab.com` and `https://codeberg.org`, `true` otherwise. It changes nothing for GitHub, the only source of the preview: GitHub lists issues without their content, and Strait lists them every day whatever this says. |
| `instances.<id>.scratch_namespace` | none | On a destination's instance, an organization or a GitLab group's path, where Strait may write [samples that prove how texts are written there](replicas.md#proving-it-on-your-forge). Refused when a sync names it as a source or a destination, or a group above it. |
| `instances.<id>.settings.<key>` | none | A connector's own setting. None of the three connectors reads one. |

**Budgets.** Strait paces itself under each forge's rate limits. GitHub states them in its responses, for the buckets `rest`, `graphql` and `search`; its `git` bucket, Git over HTTPS, gets 15 requests a second. Forgejo states none: its `api` bucket gets 5,000 requests an hour, one at a time, and its `git` bucket no limit. GitLab states some of its limits, which Strait reads for its buckets `api`, `git` and `uploads` (which the preview doesn't use yet). For `https://gitlab.com` it adds those of the Free plan: 100 requests a minute and 5,000 an hour on `api`, and 300 a minute on `uploads`. A bucket's `budgets` key replaces its windows, its `serial` flag, or both, for an instance whose limits are known to differ:

```toml
[instances.forgejo]
kind = "forgejo"
url = "https://forgejo.example"
budgets.api = { windows = [{ limit = 2000, period = "1h" }, { limit = 5, period = "1s" }], serial = true }
```

## Credentials

`[credentials.<name>]`: a token or a GitHub App's private key, by reference. A token sets exactly one of `token_file` and `token_env`; a GitHub App sets `app_id`, `installation_id` and `private_key_file`, and neither of those. [Credentials](credentials.md) says how to create each.

| Key | Default | Meaning |
| --- | --- | --- |
| `credentials.<name>.instance` | required | The instance id it belongs to. |
| `credentials.<name>.kind` | required | On a GitHub instance, `"github-app"`, a GitHub App you register, or `"github-pat"`, a fine-grained personal access token; `"token"` on a Forgejo or a GitLab instance, an access token. |
| `credentials.<name>.token_file` | none | A file holding the token. Its trailing newline isn't part of it. A relative path is read from the directory Strait runs in. |
| `credentials.<name>.token_env` | none | An environment variable holding the token. |
| `credentials.<name>.app_id` | required for `"github-app"` | The GitHub App's id, a number. |
| `credentials.<name>.installation_id` | required for `"github-app"` | The id of the App's installation on the source's account, a number. |
| `credentials.<name>.private_key_file` | required for `"github-app"` | The file GitHub gave when you generated the App's private key. A relative path is read from the directory Strait runs in. |

## Syncs

`[syncs.<name>]`: one source namespace and the destinations it is copied to. A sync's source and each of its destinations name **exactly one** of `org` and `user`:

- `org` is an organization. Its repositories are those it owns.
- `user` is a personal namespace, which Strait reaches only with that user's own credential. As a source, Strait copies the repositories the user owns, not those they collaborate on or their organizations'. As a destination, every copy is posted as that user, who can still edit the replicas ([A GitHub user to a personal Forgejo namespace](quick-start/personal.md)).

Strait checks each namespace's kind: a `user` that is an organization, or the reverse, is refused.

| Key | Default | Meaning |
| --- | --- | --- |
| `syncs.<name>.source.credential` | required | The credential that reads the source. |
| `syncs.<name>.source.org` | none | The source organization's login. |
| `syncs.<name>.source.user` | none | The source user's login. |
| `syncs.<name>.lfs_allowance` | `"5GiB"` | How many bytes of Git LFS objects Strait may download from the source namespace in a calendar month (UTC), counted from the sizes the LFS pointer files state, before downloading. Two syncs of one namespace share its count, each held to its own allowance. GitHub bills LFS downloads to the namespace that owns the repository, whoever downloads them, and its developers' clones draw on the same quota: past it, GitHub Free turns LFS off for the namespace until the next month. Once the allowance is spent, the branches and tags that need LFS objects Strait hasn't copied yet wait for the next month, and everything else keeps syncing ([Replicas](replicas.md#git-lfs)). A number and a binary unit, `B`, `KiB`, `MiB`, `GiB` or `TiB`; `"0"` downloads none. |

### Destinations

`[syncs.<name>.destinations.<name>]`: a namespace on another instance that receives a replica of each source repository.

| Key | Default | Meaning |
| --- | --- | --- |
| `syncs.<name>.destinations.<name>.credential` | required | The credential that writes the destination. |
| `syncs.<name>.destinations.<name>.org` | none | The destination organization's login. On GitLab, a group's full path, such as `"acme/replicas"`. |
| `syncs.<name>.destinations.<name>.user` | none | The destination user's login. Not on GitLab, where a destination is a group. |
| `syncs.<name>.destinations.<name>.ceiling` | `"private"` | The loosest visibility a replica takes: `"private"`, `"internal"` or `"public"`. A replica takes its source repository's visibility, lowered to this ceiling; Strait never opens a replica past it ([Replicas](replicas.md#visibility)). A Codeberg destination must set it, to `"public"`: Strait refuses to load one that doesn't. A GitLab group takes `"internal"` and `"public"` only from an Owner ([Credentials](credentials.md#a-gitlab-group)). |
| `syncs.<name>.destinations.<name>.auto_join` | `true` | Provision a repository that appears in the source after the destination's first cycle, when the selection matches it. Off, such a repository waits, and is provisioned once `auto_join` is on. |
| `syncs.<name>.destinations.<name>.include[].name` | none | An `include` rule's glob on the repository's name, case ignored: `*` stands for any run of characters, `?` for one. |
| `syncs.<name>.destinations.<name>.include[].visibility` | none | The source repository's visibility: `"private"`, `"internal"` or `"public"`. |
| `syncs.<name>.destinations.<name>.include[].fork` | none | Whether the repository is a fork. |
| `syncs.<name>.destinations.<name>.include[].archived` | none | Whether the repository is archived. |
| `syncs.<name>.destinations.<name>.include[].template` | none | Whether the repository is a template. |
| `syncs.<name>.destinations.<name>.include[].topics` | none | Topics the repository has, every one of them, case ignored. |
| `syncs.<name>.destinations.<name>.exclude[].name` | none | The same fields for an `exclude` rule. |
| `syncs.<name>.destinations.<name>.exclude[].visibility` | none | |
| `syncs.<name>.destinations.<name>.exclude[].fork` | none | |
| `syncs.<name>.destinations.<name>.exclude[].archived` | none | |
| `syncs.<name>.destinations.<name>.exclude[].template` | none | |
| `syncs.<name>.destinations.<name>.exclude[].topics` | none | |
| `syncs.<name>.destinations.<name>.paths.<repository>` | none | The name a repository's replica takes, in place of the one Strait would choose. The repository is named by its full name on the source, case ignored, such as `"acme/widgets"`, or by `"id:"` and its id there. An override always wins: a replica already elsewhere is renamed to it ([Replicas](replicas.md#paths)). |
| `syncs.<name>.destinations.<name>.keep_overwritten_tips` | `"90d"` | How long a commit that Strait overwrote on a replica, when it put a branch or tag back to the source's, stays reachable there, under `refs/strait/overwritten/`. A duration, `true` for 90 days, or `0` or `false` for none. |
| `syncs.<name>.destinations.<name>.keep_rewritten_tips` | none | The same for a commit the source itself dropped, by a force push or a deleted branch, under `refs/strait/rewritten/`. |
| `syncs.<name>.destinations.<name>.lfs` | `true` | Copy each repository's Git LFS objects to its replica, before the branches and tags that need them. Off, Strait copies none, turns LFS off on the replica where the destination has a switch for it, and pushes the pointer files as plain files, logged as a degradation. A replica keeps the value it was created with. A destination whose instance runs no LFS server, such as a Forgejo with `LFS_START_SERVER` off, gets no replica of a repository with LFS objects unless this is off ([Replicas](replicas.md#git-lfs)). |
| `syncs.<name>.destinations.<name>.archive_orphaned` | `false` | Archive a replica when its source repository is deleted or transferred out of the source namespace. Off, the replica is left as it was ([Replicas](replicas.md#when-the-source-repository-goes)). |
| `syncs.<name>.destinations.<name>.protections.signposting` | `true` | Set the replica's website field to the source repository's URL; on GitLab, which has no such field, link the source's issues as the replica's issue tracker. |
| `syncs.<name>.destinations.<name>.protections.features_off` | `true` | Turn the replica's Actions, packages, wiki and pull requests off; on GitLab, its CI/CD, Pages, packages, container registry, wiki and merge requests. |
| `syncs.<name>.destinations.<name>.protections.forking_off` | `true` | On GitLab, turn forking off on the replica. Changes nothing on Forgejo. |
| `syncs.<name>.destinations.<name>.protections.branch_protection` | `true` | On GitLab, keep the replica's default branch protected, and open that protection to Strait's force pushes. Off, Strait leaves GitLab's own protection as it is, which refuses a force push ([Replicas](replicas.md#on-gitlab)). Changes nothing on Forgejo. |
| `syncs.<name>.destinations.<name>.protections.lock_issues` | `true` | Lock every copied issue, so that discussion happens on the source. Off, a copy is locked only when its source is. |
| `syncs.<name>.destinations.<name>.protections.create_private` | `true`, `false` on Codeberg | Create each replica private, and open it to its visibility only once everything is copied. Off, a replica is created at its final visibility, and its signposting is set before anything is pushed to it. |

#### Selection

A destination replicates the source repositories its rules select. `include` and `exclude` are lists of rules; a rule matches a repository when every field it names matches, and a repository is selected when it matches an `include` rule and no `exclude` rule. Strait applies them on every cycle, so a repository that changes, or a rule you change, joins or leaves the selection on the next one.

By default `include` holds one rule that matches every repository, on Codeberg every public one, and `exclude` one that matches forks. Private, archived, empty and template repositories are included. Setting a list replaces only that list's default: this destination takes the public repositories whose name doesn't start with `tmp-`, forks included.

```toml
[syncs.acme]
source = { credential = "github-acme", org = "acme" }

[syncs.acme.destinations.forgejo]
credential = "forgejo"
org = "acme-replicas"
ceiling = "public"
include = [{ visibility = "public" }]
exclude = [{ name = "tmp-*" }]
```

A fork that is included becomes a plain repository: the replica doesn't record what it was forked from. A repository that leaves the selection keeps its replica, which Strait stops updating: see [Replicas](replicas.md#leaving-the-selection).

`strait refs purge` deletes kept tips before they expire: see [Running Strait](running.md#removing-a-commit-from-the-replicas).
