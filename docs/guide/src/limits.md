# The preview's limits

The preview is a checkpoint before Strait's first milestone, published so people can try it. Read this page before pointing it at anything you care about.

## The limits

- **Experimental.** Expect bugs, and changes to the configuration and the data directory between previews.
- **Raw HTML can still mention someone on GitLab.** Strait never changes the address of a link written in raw HTML, and GitLab takes a link such as `<a href="@name">` for a mention of its own user `name`. A Markdown link, `[text](@name)`, mentions nobody.
- **GitLab isn't a source yet,** nor Forgejo: only GitHub is.
- **Strait is tested against Forgejo 17.0.** On another version it logs once, as a `capability` entry, that how it keeps mentions and references from notifying anyone is unproven there (`the capability neutralisation is degraded: unproven version`), and goes on as on 17.0.
- **Strait was tried by hand on a live GitLab 19.6,** for repositories, branches, tags, Git LFS, issues and comments. Labels, milestones, attachments, releases and their assets there are tested against simulated answers only. GitLab.com wasn't tried: how Strait reads a group's plan, and the limits it keeps to there, are tested against simulated answers only. On a version other than 19.6 it logs the same entry, and goes on as on 19.6. On one before 17.2 it logs others, for [release assets](replicas.md#on-gitlab) and the uploads that hold them, and for [attachments](replicas.md#on-gitlab).
- **A rejected object shows only in the logs.** An issue, comment, label, milestone or release the destination refuses is [set aside](replicas.md#what-forgejo-refuses) without failing the run. Until `strait status` comes, only a warning in the log, the `rejected` count and the sync log say so. The same goes for a release asset or an attachment it can't take, counted in `assets_degraded` and `attachments_degraded`.
- **The destination must be reachable without an access proxy,** such as Cloudflare Access ([#60](https://github.com/strait-sync/strait/issues/60)). Strait sends no extra headers.
- **A personal Forgejo destination needs its owner's token with `write:user`,** which Strait uses only on its closed route list. See [the warning](credentials.md#a-personal-forgejo-namespace).
- **Renaming the GitHub or Forgejo account isn't handled yet** ([#65](https://github.com/strait-sync/strait/issues/65)): update the login in the file.
- **Two syncs into one Forgejo or GitLab namespace must not share repository names yet** ([#66](https://github.com/strait-sync/strait/issues/66)).

## What isn't copied yet

- Pull requests and wikis.
- An image written in an issue or a comment as raw HTML ([#115](https://github.com/strait-sync/strait/issues/115)), and what is attached to a release's text: both [keep leading to GitHub](replicas.md#attachments). So does a file attached in a private repository, unless it is an image or a video.
- The Git LFS objects of a replica created by 0.0.3 or an earlier preview, which holds their pointer files ([Git LFS](replicas.md#git-lfs)).
- Deletions, apart from [an issue's](replicas.md#when-an-issue-is-deleted-or-transferred): a comment, label, milestone or release deleted on GitHub stays on the replica. **So does a release turned back into a draft,** which Strait's read-only token can't tell from a deleted one: its text and its assets stay readable on the replica until you [delete it there](replicas.md#releases). So does an attachment taken out of an issue or a comment, or that went with a deleted one: its file stays, for whoever has its address and may see the replica. A release made on the tag of a deleted one [waits](replicas.md#releases) until then too. A deleted or transferred repository's replica is [orphaned](replicas.md#when-the-source-repository-goes), and waits for your decision.
- A deleted issue that GitHub's count doesn't show. Strait [finds one](replicas.md#when-an-issue-is-deleted-or-transferred) once GitHub counts fewer issues in a repository than Strait copied, so one that it can't read there may hide one deleted. A daily check of every issue comes with [#40](https://github.com/strait-sync/strait/issues/40).
- A [relation](replicas.md#relations-between-issues) changed while no destination selected its repository, or while the repository was orphaned, until the issue that says so on GitHub changes for another reason.

## What isn't chosen yet

- **Nothing checks a replica's settings after it is created:** someone with Admin on it can turn its Actions back on.
- **The LFS allowance counts Strait's own downloads,** not what GitHub billed the namespace this month: your developers' downloads draw on the same quota ([Git LFS](replicas.md#git-lfs)).
- **A halted repository stays halted** until a command to resume it comes ([#50](https://github.com/strait-sync/strait/issues/50)). A replica halts when it [can't be made private](replicas.md#visibility), or when GitLab [ran a command](replicas.md#when-gitlab-runs-a-command) in a text.
- **A repository waiting under `auto_join = false`** can't be let in on its own: turning `auto_join` on lets in every one that waits.

## What doesn't exist yet

- **`strait status`,** and the stale-sync check that comes with it. For now, watch the daemon's `cycle done` lines, or a `--once` run's exit code and time ([Logs and exit codes](running.md#logs-and-exit-codes)).
- **`strait plan`,** which will show what a run would do before it does it, and **`strait config check`**: a run checks the configuration first, and stops at the first problem.
- **A GitHub App as a credential,** and a warning before a token expires: note your tokens' expiry dates.

## The data directory

The data directory holds what Strait has copied and where. **Don't lose it, and don't put back an older copy:** Strait would no longer know about the copies it made since, and would try to make them again: duplicate issues and comments, or runs that fail where a replica already exists. A backup command and a way to restore safely come later. Keep it on a local disk, and let one deployment use it. Don't go back to an earlier release either: a release refuses a data directory a later one has used. 0.0.3, which came before that rule, still runs on one this release has used.
