# The preview's limits

The preview is a checkpoint before Strait's first milestone, published so people can try it. Read this page before pointing it at anything you care about.

## The limits

- **Experimental.** Expect bugs, and changes to the configuration and the data directory between previews.
- **Raw HTML can still mention someone on GitLab.** Strait never changes the address of a link written in raw HTML, and GitLab takes a link such as `<a href="@name">` for a mention of its own user `name`. A Markdown link, `[text](@name)`, mentions nobody.
- **GitLab isn't a source yet,** nor Forgejo: only GitHub is.
- **Strait is tested against Forgejo 17.0.** It takes another version too.
- **Strait was tried by hand on a live GitLab 19.6,** for repositories, branches, tags, Git LFS, issues and comments. Labels, milestones, attachments, releases and their assets there, and what is [deleted](replicas.md#when-something-else-is-deleted) there, are tested against simulated answers only. GitLab.com wasn't tried: how Strait reads a group's plan, and the limits it keeps to there, are tested against simulated answers only. It takes a version other than 19.6 too. On one before 17.2 it logs, as `capability` entries, what it can't do there with [release assets](replicas.md#on-gitlab), the uploads that hold them, and [attachments](replicas.md#on-gitlab).
- **A rejected object shows only in the logs.** An issue, comment, label, milestone or release the destination refuses is [set aside](replicas.md#what-forgejo-refuses) without failing the run. Until `strait status` comes, only a warning in the log, the `rejected` count and the sync log say so. The same goes for a release asset or an attachment it can't take, counted in `assets_degraded` and `attachments_degraded`.
- **Some references show as code on a replica,** or with a wide sign in an issue's title on Forgejo. `#123` that GitHub left as text, `@name@host`, or a line that starts with `/` on GitLab, is written so that the forge doesn't link it or run it. The ways that don't show are used only once they are proven on your forge's version, and this release ships no proven version: [a scratch namespace](replicas.md#proving-it-on-your-forge) proves them on yours.
- **The destination must be reachable without an access proxy,** such as Cloudflare Access ([#60](https://github.com/strait-sync/strait/issues/60)). Strait sends no extra headers.
- **A personal Forgejo destination needs its owner's token with `write:user`,** which Strait uses only on its closed route list. See [the warning](credentials.md#a-personal-forgejo-namespace).
- **Renaming the account, the organization or the group a sync names isn't handled yet** ([#65](https://github.com/strait-sync/strait/issues/65)): update its login in the file, and nothing else. Strait checks that it is still [the namespace it recorded](configuration.md#names-strait-recorded). On a destination, Strait finds each replica at its new address, by its id, the next time it pushes to it, and within a day at most. Until then, a new issue, comment, label or milestone on Forgejo goes to the old address ([#128](https://github.com/strait-sync/strait/issues/128)).
- **Two syncs into one Forgejo or GitLab namespace must not share repository names yet** ([#66](https://github.com/strait-sync/strait/issues/66)).

## What isn't copied yet

- Pull requests and wikis.
- An image written in an issue or a comment as raw HTML ([#115](https://github.com/strait-sync/strait/issues/115)), and what is attached to a release's text: both [keep leading to GitHub](replicas.md#attachments). So does a file attached in a private repository, unless it is an image or a video.
- The Git LFS objects of a replica created by 0.0.3 or an earlier preview, which holds their pointer files ([Git LFS](replicas.md#git-lfs)).
- A deleted or transferred repository's replica isn't deleted: it is [orphaned](replicas.md#when-the-source-repository-goes), and waits for your decision.

## What isn't chosen yet

- **Nothing checks a replica's settings after it is created:** someone with Admin on it can turn its Actions back on.
- **The LFS allowance counts Strait's own downloads,** not what GitHub billed the namespace this month: your developers' downloads draw on the same quota ([Git LFS](replicas.md#git-lfs)).
- **A halted repository stays halted** until a command to resume it comes ([#50](https://github.com/strait-sync/strait/issues/50)). A replica halts when it [can't be made private](replicas.md#visibility), when GitLab [ran a command](replicas.md#when-gitlab-runs-a-command) in a text, or when it refuses to give up a [release turned back into a draft](replicas.md#releases), which Strait can tell from a deleted one only with a token that can push.
- **A repository waiting under `auto_join = false`** can't be let in on its own: turning `auto_join` on lets in every one that waits.

## What doesn't exist yet

- **`strait status`,** and the stale-sync check that comes with it. For now, watch the daemon's `cycle done` lines, or a `--once` run's exit code and time ([Logs and exit codes](running.md#logs-and-exit-codes)).
- **`strait plan`,** which will show what a run would do before it does it. For now, [`strait config check`](configuration.md#checking-the-file) says what a run would refuse.

## The data directory

The data directory holds what Strait has copied and where. **Don't lose it, and don't put back an older copy:** Strait would no longer know about the copies it made since, and would try to make them again: duplicate issues and comments, or runs that fail where a replica already exists. A backup command and a way to restore safely come later. Keep it on a local disk, and let one deployment use it. Don't go back to an earlier release either: a release refuses a data directory a later one has used. 0.0.3, which came before that rule, still runs on one this release has used.
