# The preview's limits

The preview is a checkpoint before Strait's first milestone, published so people can try it. Read this page before pointing it at anything you care about.

## The limits

- **Experimental.** Expect bugs, and changes to the configuration and the data directory between previews.
- **A GitLab replica holds no labels or milestones yet.** Its issues go without their labels, and name their milestone in their header ([On GitLab](replicas.md#on-gitlab)).
- **Some text can link to the wrong object on GitLab.** GitLab has short forms GitHub doesn't: `~bug` for a label, `%"v1"` for a milestone, `&12` for an epic, `$12` for a snippet, `GL-12` or `[issue:12]` for an issue. Strait doesn't neutralise them yet ([#32](https://github.com/strait-sync/strait/issues/32)): one that names something of the replica or its group becomes a link to it.
- **GitLab isn't a source yet,** nor Forgejo: only GitHub is.
- **Strait is tested against Forgejo 17.0.** On another version it logs once, as a `capability` entry, that how it keeps mentions and references from notifying anyone is unproven there (`the capability neutralisation is degraded: unproven version`), and goes on as on 17.0.
- **Strait was tried by hand on a live GitLab 19.6,** for repositories, branches, tags, Git LFS, issues and comments. GitLab.com wasn't tried: how Strait reads a group's plan, and the limits it keeps to there, are tested against simulated answers only. On a version other than 19.6 it logs the same entry, and goes on as on 19.6. On one before 17.2 it logs others, for release assets, attachments and the uploads that hold them, which change no replica yet: Strait copies no release or attachment.
- **A rejected object shows only in the logs.** An issue, comment, label or milestone the destination refuses is [set aside](replicas.md#what-forgejo-refuses) without failing the run. Until `strait status` comes, only a warning in the log, the `rejected` count and the sync log say so.
- **The destination must be reachable without an access proxy,** such as Cloudflare Access ([#60](https://github.com/strait-sync/strait/issues/60)). Strait sends no extra headers.
- **A personal Forgejo destination needs its owner's token with `write:user`,** which Strait uses only on its closed route list. See [the warning](credentials.md#a-personal-forgejo-namespace).
- **Renaming the GitHub or Forgejo account isn't handled yet** ([#65](https://github.com/strait-sync/strait/issues/65)): update the login in the file.
- **Two syncs into one Forgejo or GitLab namespace must not share repository names yet** ([#66](https://github.com/strait-sync/strait/issues/66)).

## What isn't copied yet

- Pull requests, releases and their assets, issue attachments, and wikis.
- The Git LFS objects of a replica created by 0.0.3 or an earlier preview, which holds their pointer files ([Git LFS](replicas.md#git-lfs)).
- Deletions: an issue, comment, label or milestone deleted on GitHub stays on the replica. A deleted or transferred repository's replica is [orphaned](replicas.md#when-the-source-repository-goes), and waits for your decision.
- A repository's new URL in what was copied before its rename: an issue's or comment's header keeps the old GitHub URL, which GitHub redirects, until the issue or comment next changes ([#34](https://github.com/strait-sync/strait/issues/34)).

## What isn't chosen yet

- **Nothing checks a replica's settings after it is created:** someone with Admin on it can turn its Actions back on.
- **The LFS allowance counts Strait's own downloads,** not what GitHub billed the namespace this month: your developers' downloads draw on the same quota ([Git LFS](replicas.md#git-lfs)).
- **A halted repository stays halted** until a command to resume it comes ([#50](https://github.com/strait-sync/strait/issues/50)). See [Visibility](replicas.md#visibility).
- **A repository waiting under `auto_join = false`** can't be let in on its own: turning `auto_join` on lets in every one that waits.

## What doesn't exist yet

- **`strait status`,** and the stale-sync check that comes with it. For now, watch the daemon's `cycle done` lines, or a `--once` run's exit code and time ([Logs and exit codes](running.md#logs-and-exit-codes)).
- **`strait plan`,** which will show what a run would do before it does it, and **`strait config check`**: a run checks the configuration first, and stops at the first problem.
- **A GitHub App as a credential,** and a warning before a token expires: note your tokens' expiry dates.

## The data directory

The data directory holds what Strait has copied and where. **Don't lose it, and don't put back an older copy:** Strait would no longer know about the copies it made since, and would try to make them again: duplicate issues and comments, or runs that fail where a replica already exists. A backup command and a way to restore safely come later. Keep it on a local disk, and let one deployment use it. Don't go back to an earlier release either: a release refuses a data directory a later one has used. 0.0.3, which came before that rule, still runs on one this release has used.
