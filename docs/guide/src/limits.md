# The preview's limits

The preview is a checkpoint before Strait's first milestone, published so people can try it. Read this page before pointing it at anything you care about.

## The nine limits

- **Experimental.** Expect bugs, and changes to the configuration and the data directory between previews.
- **Forgejo destinations only.** GitLab comes with the milestone.
- **`strait run --once` only: run it from cron for continuous sync.** There is no daemon yet; [Running on a schedule](running.md) shows a timer and a cron line.
- **No GitLab.** Neither as a destination nor as a source.
- **A rejected object may fail the run.** An issue, comment, label or milestone Forgejo refuses can make the run end with failures, and exit `1`, rather than be set aside and reported.
- **The destination must be reachable without an access proxy,** such as Cloudflare Access ([#60](https://github.com/strait-sync/strait/issues/60)). Strait sends no extra headers.
- **A personal Forgejo destination needs its owner's token with `write:user`,** which Strait uses only on its closed route list. See [the warning](credentials.md#a-personal-forgejo-namespace).
- **Renaming the GitHub or Forgejo account isn't handled yet** ([#65](https://github.com/strait-sync/strait/issues/65)): update the login in the file.
- **Two syncs into one Forgejo namespace must not share repository names yet** ([#66](https://github.com/strait-sync/strait/issues/66)).

## What isn't copied yet

- Pull requests, releases and their assets, issue attachments, Git LFS objects, and wikis.
- Deletions: an issue, comment, label or milestone deleted on GitHub stays on the replica, and a deleted or transferred repository's replica stays as it was.
- Renames of a repository on GitHub.
- Archiving: a repository archived on GitHub stays unarchived on its replica, and Strait keeps copying it.

## What isn't chosen yet

- **Every repository the source owns is copied,** forks and archived repositories included. Choosing repositories comes later.
- **Every replica is private.** A public replica, and a visibility ceiling to allow it, come later. Codeberg, whose rules are about public projects, isn't a destination for the preview.
- **Nothing checks a replica's settings after it is created:** someone with Admin on it can turn its Actions back on.

## What doesn't exist yet

- **The daemon,** `strait run`, and with it any latency guarantee.
- **`strait status`,** and the stale-sync check that comes with it. For now, watch the exit code and the time of the last run ([Logs and exit codes](running.md#logs-and-exit-codes)).
- **`strait plan`,** which will show what a run would do before it does it, and **`strait config check`**: a run checks the configuration first, and stops at the first problem.
- **A GitHub App as a credential,** and a warning before a token expires: note your tokens' expiry dates.

## The data directory

The data directory holds what Strait has copied and where. **Don't lose it, and don't put back an older copy:** Strait would no longer know about the copies it made since, and would try to make them again: duplicate issues and comments, or runs that fail where a replica already exists. A backup command and a way to restore safely come later. Keep it on a local disk, and let one deployment use it.
