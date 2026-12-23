# Stopping a sync

To stop a sync, remove it from the configuration file, or remove one destination from it. From the next run on, Strait no longer reads that source or writes those replicas. The replicas stay as they are: Strait deletes nothing, their issues stay locked, and their website field, or their issue tracker link on GitLab, keeps pointing at GitHub.

Strait keeps what it knew about a removed sync in its data directory, and doesn't act on it: its replicas are `stopped`. Put the sync or the destination back in the file, and each stopped replica whose repository the selection still takes resumes, with what the source did meanwhile ([Leaving the selection](replicas.md#leaving-the-selection)). A replica that was `halted` or `missing` when you removed it stays so: a person resolves it.

Then:

1. **Revoke the tokens** the sync used, on GitHub and on the destination, unless another sync still uses them.
2. **If you keep the replicas as your own repositories,** turn their features back on, clear their website field, and unlock their issues, by hand on Forgejo. On GitLab, turn their features and forking back on, unlock their issues, turn off the *Custom issue tracker* integration, and turn off force pushes on the protected default branch. Strait's `refs/strait/` refs can go too: `git push <replica> --delete refs/strait/replica`, and the same for each kept tip.

## Leaving GitHub

When you move to Forgejo or GitLab for good and plan to delete your GitHub account, or an organization:

1. **Remove the sync from the file first,** and let a run go by. A sync still running when the source disappears fails each run, since it can no longer read the source.
2. Revoke Strait's tokens.
3. Unlock the issues and clear the signposting by hand, as above.
4. Then delete the GitHub account or organization.

A command that does steps 1 and 3 for you, `strait cut over`, comes after the first milestone.
