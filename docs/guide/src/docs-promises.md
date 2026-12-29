# What the docs promise

Strait's ADRs and spec promise, in many places, that "the docs" will tell users something. This page collects every such promise, one line each with its source. A ticked line is kept in this guide, where the link points; an unticked one waits for the feature it describes, named by its ticket.

When an ADR or the spec gains a promise, it gets a line here in the same pull request, and a feature that lands ticks its lines. To find them all:

```sh
grep -rn -i -E "\b(the|our) docs\b|docs' setup|stated in the docs" docs/adr docs/spec CONTEXT.md
```

## Credentials and access

- [x] Don't share a credential, nor the account behind a personal token, across deployments or with other tools. [ADR 0010](https://github.com/strait-sync/strait/blob/main/docs/adr/0010-running-strait.md#credentials) → [Credentials](credentials.md)
- [x] Recommend a token used by Strait alone, with exactly the listed scopes, revoked when the sync ends. [ADR 0017](https://github.com/strait-sync/strait/blob/main/docs/adr/0017-personal-namespaces.md#the-credential) → [Credentials](credentials.md)
- [x] On GitHub, recommend an expiring fine-grained PAT. [ADR 0017](https://github.com/strait-sync/strait/blob/main/docs/adr/0017-personal-namespaces.md#the-credential) → [Credentials](credentials.md#a-github-organization). Strait's own warning 30 days before expiry → [When a token expires](credentials.md#when-a-token-expires).
- [x] Lead with a fine-grained PAT for a personal source. [ADR 0010](https://github.com/strait-sync/strait/blob/main/docs/adr/0010-running-strait.md#what-each-forge-supports-in-the-milestone), [ADR 0017](https://github.com/strait-sync/strait/blob/main/docs/adr/0017-personal-namespaces.md#budgets-and-the-lfs-allowance-amends-adr-0010) → [Credentials](credentials.md#a-github-user)
- [x] Lead with a GitHub App for organizations, and a PAT only to try Strait out. [ADR 0010](https://github.com/strait-sync/strait/blob/main/docs/adr/0010-running-strait.md#what-each-forge-supports-in-the-milestone), [ADR 0017](https://github.com/strait-sync/strait/blob/main/docs/adr/0017-personal-namespaces.md#budgets-and-the-lfs-allowance-amends-adr-0010) → [Credentials](credentials.md#a-github-organization)
- [x] Tell a personal source to choose the user, not an organization, as the PAT's resource owner. [ADR 0017](https://github.com/strait-sync/strait/blob/main/docs/adr/0017-personal-namespaces.md#a-personal-source) → [Credentials](credentials.md#a-github-user)
- [x] Forgejo: an access token of a dedicated user, Owner of a dedicated organization with no human members. [ADR 0010](https://github.com/strait-sync/strait/blob/main/docs/adr/0010-running-strait.md#forgejo-destinations), [spec SCOPE-3](https://github.com/strait-sync/strait/blob/main/docs/spec/README.md) → [Credentials](credentials.md#a-forgejo-organization), [Quick start](quick-start/organization.md#1-prepare-forgejo)
- [x] List the Forgejo token's scopes. [ADR 0010](https://github.com/strait-sync/strait/blob/main/docs/adr/0010-running-strait.md#forgejo-destinations), [FJ-6](https://github.com/strait-sync/strait/blob/main/docs/spec/forgejo-destination.md), [KIT-9](https://github.com/strait-sync/strait/blob/main/docs/spec/conformance-kit.md) → [Credentials](credentials.md#a-forgejo-organization), [and a personal namespace's](credentials.md#a-personal-forgejo-namespace)
- [x] Say plainly that `write:user` is a whole-account credential, and suggest a Forgejo organization the person owns instead. [ADR 0017](https://github.com/strait-sync/strait/blob/main/docs/adr/0017-personal-namespaces.md#the-credential) → [Credentials](credentials.md#a-personal-forgejo-namespace), [Quick start](quick-start/personal.md#before-you-choose-this-setup)
- [x] GitLab: lead with a service account holding Owner on GitLab.com, a group access token with Owner on self-managed. [ADR 0010](https://github.com/strait-sync/strait/blob/main/docs/adr/0010-running-strait.md#what-each-forge-supports-in-the-milestone), [KIT-7](https://github.com/strait-sync/strait/blob/main/docs/spec/conformance-kit.md) → [Credentials](credentials.md#a-gitlab-group)

## Configuration

- [x] Say what each namespace kind, `org` or `user`, implies. [ADR 0017](https://github.com/strait-sync/strait/blob/main/docs/adr/0017-personal-namespaces.md#namespaces) → [Configuration](configuration.md#syncs)

## Running

- [x] Carry an example systemd unit. [ADR 0010](https://github.com/strait-sync/strait/blob/main/docs/adr/0010-running-strait.md), [CLI-35](https://github.com/strait-sync/strait/blob/main/docs/spec/cli-and-configuration.md) → [Running Strait](running.md#a-systemd-unit)
- [x] `strait run --once` carries no latency guarantee. [ADR 0010](https://github.com/strait-sync/strait/blob/main/docs/adr/0010-running-strait.md#process-model) → [Running Strait](running.md)
- [x] Present no GitHub-hosted Actions deployment. [ADR 0010](https://github.com/strait-sync/strait/blob/main/docs/adr/0010-running-strait.md#process-model) → [Running Strait](running.md) says not to.
- [ ] Tell cron users to set `stale_after` above their cron interval. [ADR 0010](https://github.com/strait-sync/strait/blob/main/docs/adr/0010-running-strait.md#process-model), [ADR 0016](https://github.com/strait-sync/strait/blob/main/docs/adr/0016-observability.md#liveness). The key is parsed, but nothing acts on it yet; waits for [#47](https://github.com/strait-sync/strait/issues/47).
- [ ] Show `sudo -u strait strait status` for a monitoring check. [ADR 0010](https://github.com/strait-sync/strait/blob/main/docs/adr/0010-running-strait.md#reaching-the-daemon), [ADR 0016](https://github.com/strait-sync/strait/blob/main/docs/adr/0016-observability.md). Waits for [#47](https://github.com/strait-sync/strait/issues/47).
- [ ] Say a sync log entry records an attempt. [ADR 0010](https://github.com/strait-sync/strait/blob/main/docs/adr/0010-running-strait.md). Waits for `strait log`, [#48](https://github.com/strait-sync/strait/issues/48).
- [ ] Don't run `strait verify` from cron on GitLab.com. [ADR 0002](https://github.com/strait-sync/strait/blob/main/docs/adr/0002-destinations-are-replicas.md). Waits for `verify`.

## Backup and restore

- [x] A lost Git cache isn't free: every LFS object is downloaded again, against the source namespace's quota. [ADR 0010](https://github.com/strait-sync/strait/blob/main/docs/adr/0010-running-strait.md#the-git-cache), [GIT-5](https://github.com/strait-sync/strait/blob/main/docs/spec/git-transport.md) → [What a replica holds](replicas.md#git-lfs). `strait plan` saying so waits for `plan`.
- [ ] Point at `strait state backup`: a raw `cp` of a database in use isn't consistent. [ADR 0010](https://github.com/strait-sync/strait/blob/main/docs/adr/0010-running-strait.md#backup-and-restore). Waits for [#51](https://github.com/strait-sync/strait/issues/51); meanwhile [the limits](limits.md#the-data-directory) warn against restoring.
- [ ] Pick an earlier T when unsure: too early costs reads, too late creates duplicates. [ADR 0010](https://github.com/strait-sync/strait/blob/main/docs/adr/0010-running-strait.md#backup-and-restore). Waits for [#51](https://github.com/strait-sync/strait/issues/51).
- [ ] Describe continuous WAL replication, with `state restored` after a restore. [ADR 0010](https://github.com/strait-sync/strait/blob/main/docs/adr/0010-running-strait.md#backup-and-restore). Waits for [#51](https://github.com/strait-sync/strait/issues/51).
- [ ] State the condition for confirming a Forgejo repository's adoption safely: a dedicated organization with no human members. [ADR 0010](https://github.com/strait-sync/strait/blob/main/docs/adr/0010-running-strait.md). Waits for [#51](https://github.com/strait-sync/strait/issues/51).

## Replicas

- [x] Word as probable the cause of an object that made the destination fail, a full namespace's included. [ADR 0015](https://github.com/strait-sync/strait/blob/main/docs/adr/0015-rejected-objects.md#a-500-on-a-write-amendment) → [What Forgejo refuses](replicas.md#what-forgejo-refuses), [Repositories Forgejo can't host](replicas.md#repositories-forgejo-cant-host)
- [x] Keep humans read-only on Forgejo replicas. [ADR 0002](https://github.com/strait-sync/strait/blob/main/docs/adr/0002-destinations-are-replicas.md), [ADR 0017](https://github.com/strait-sync/strait/blob/main/docs/adr/0017-personal-namespaces.md#protections-dont-bind-the-owner-amends-adr-0002) → [What a replica holds](replicas.md#who-may-do-what). Reporter or below on GitLab → [On GitLab](replicas.md#on-gitlab)
- [x] Keep the replica's highest role to Strait's account, since a person who has it can turn CI back on. [Spec README](https://github.com/strait-sync/strait/blob/main/docs/spec/README.md), [#3](https://github.com/strait-sync/strait/issues/3) → [What a replica holds](replicas.md#the-settings-strait-sets) (Admin on Forgejo), [On GitLab](replicas.md#on-gitlab) (Maintainer).
- [x] A replica isn't its personal owner's to edit either. [ADR 0017](https://github.com/strait-sync/strait/blob/main/docs/adr/0017-personal-namespaces.md#protections-dont-bind-the-owner-amends-adr-0002) → [Quick start](quick-start/personal.md#before-you-choose-this-setup), [What a replica holds](replicas.md#who-may-do-what)
- [x] Warn against copying an origin marker into an object of one's own. [ADR 0017](https://github.com/strait-sync/strait/blob/main/docs/adr/0017-personal-namespaces.md) → [What a replica holds](replicas.md#edits-on-a-replica)
- [x] Recommend Forgejo's "Hide activity from profile page" for a personal destination under a public ceiling. [ADR 0017](https://github.com/strait-sync/strait/blob/main/docs/adr/0017-personal-namespaces.md#activity-and-attribution), [spec README](https://github.com/strait-sync/strait/blob/main/docs/spec/README.md) → [Quick start](quick-start/personal.md#before-you-choose-this-setup)
- [x] Reaction counts refresh only when something else on the object changes. [ADR 0004](https://github.com/strait-sync/strait/blob/main/docs/adr/0004-canonical-model.md) → [What a replica holds](replicas.md#how-a-copy-reads)
- [x] State the documented renderings, the text that stands for a field the destination can't hold. [ADR 0014](https://github.com/strait-sync/strait/blob/main/docs/adr/0014-destination-rules.md#outcomes), [CONTEXT.md](https://github.com/strait-sync/strait/blob/main/CONTEXT.md) → [What a replica holds](replicas.md#how-a-copy-reads), for the issues, comments and releases of Forgejo and GitLab.
- [ ] Carry ADR 0014's tables, each field's outcome per destination. [ADR 0014](https://github.com/strait-sync/strait/blob/main/docs/adr/0014-destination-rules.md#capabilities-at-a-finer-scope-amends-adr-0004-adr-0006-adr-0011). Open: the preview's page covers what Forgejo and GitLab hold of the kinds it copies; the tables follow as the milestone's kinds land.
- [x] On GitLab, filtering by `priority::high` on a replica finds nothing. [ADR 0014](https://github.com/strait-sync/strait/blob/main/docs/adr/0014-destination-rules.md#label) → [On GitLab](replicas.md#on-gitlab)
- [x] A token can't download a release asset from a private GitLab replica. [Spec README](https://github.com/strait-sync/strait/blob/main/docs/spec/README.md) → [On GitLab](replicas.md#on-gitlab)

## Attribution and removal

- [x] State attribution's limits: quotes and mentions by others, Git commits, edit history on replicas. [ADR 0005](https://github.com/strait-sync/strait/blob/main/docs/adr/0005-attribution-as-text.md) → [What a replica holds](replicas.md#what-attribution-cant-cover), for Forgejo and GitLab.
- [x] Tell the organization to clear edit history by hand where its forge allows it. [ADR 0005](https://github.com/strait-sync/strait/blob/main/docs/adr/0005-attribution-as-text.md) → [What a replica holds](replicas.md#what-attribution-cant-cover)
- [x] The same advice for a deleted issue's stub. [ADR 0013](https://github.com/strait-sync/strait/blob/main/docs/adr/0013-source-deletions.md) → [What a replica holds](replicas.md#when-an-issue-is-deleted-or-transferred)
- [x] Before GitLab 17.2, the bytes of a deleted release's assets, and of an attachment no text holds any more, stay on the replica. [ADR 0013](https://github.com/strait-sync/strait/blob/main/docs/adr/0013-source-deletions.md#comments-releases-and-attachments-deleted), [GL-33](https://github.com/strait-sync/strait/blob/main/docs/spec/gitlab-destination.md) → [On GitLab](replicas.md#on-gitlab)
- [ ] Give the organization running Strait a template notice to publish. [ADR 0005](https://github.com/strait-sync/strait/blob/main/docs/adr/0005-attribution-as-text.md). Open: not written yet.
- [x] Point to each forge's procedure for removing sensitive data after a purge. [ADR 0009](https://github.com/strait-sync/strait/blob/main/docs/adr/0009-organization-lifecycle.md) → [Running Strait](running.md#removing-a-commit-from-the-replicas), for Forgejo.

## Lifecycle

- [x] Describe leaving GitHub: remove the sync first, revoke the tokens, then unlock issues and clear signposting by hand. [ADR 0017](https://github.com/strait-sync/strait/blob/main/docs/adr/0017-personal-namespaces.md#leaving-github) → [Stopping a sync](stopping.md#leaving-github), and the replicas' `stopped` state in [What a replica holds](replicas.md#leaving-the-selection).
- [x] A repository rename breaks Forgejo SSH remotes. [ADR 0009](https://github.com/strait-sync/strait/blob/main/docs/adr/0009-organization-lifecycle.md#repository-events), [FJ-17](https://github.com/strait-sync/strait/blob/main/docs/spec/forgejo-destination.md) → [What a replica holds](replicas.md#paths)
- [x] Keeping the replica of a deleted repository is the operator's choice and responsibility. [ADR 0009](https://github.com/strait-sync/strait/blob/main/docs/adr/0009-organization-lifecycle.md) → [What a replica holds](replicas.md#when-the-source-repository-goes)
- [x] On Codeberg, advise a namespace with real activity. [Spec README](https://github.com/strait-sync/strait/blob/main/docs/spec/README.md) → [What a replica holds](replicas.md#on-codeberg)
