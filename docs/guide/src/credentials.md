# Credentials

Strait needs one credential per namespace it reads or writes: a GitHub token for each source, a Forgejo or GitLab token for each destination. This page gives the exact permissions of each. Give a token nothing more: Strait needs nothing more, and a token that leaks should reach as little as possible.

For every credential:

- **Use it for Strait alone.** Don't share a token, nor the account behind a personal token, with another deployment of Strait or another tool. GitHub counts a personal token's rate limit across all of its account's tokens, and Strait assumes its budget is its own. A token used elsewhere too can't be revoked without breaking that other use.
- **Revoke it when the sync ends.** [Stopping a sync](stopping.md) says when.
- **Keep it out of the configuration.** A credential names a `token_file` or a `token_env`; an inline `token` key is refused. A token file is read whole, without its trailing newline: keep it readable by Strait's user alone (`chmod 600`).

## A GitHub organization

A **fine-grained personal access token** of a GitHub user who is a member of the organization. Classic tokens aren't supported: their scopes reach every organization their user belongs to.

1. On GitHub, open *Settings → Developer settings → Personal access tokens → Fine-grained tokens*, and choose *Generate new token*.
2. **Token name:** something that says what it is for, such as `strait acme`.
3. **Resource owner:** the organization, `acme`. The organization appears only if it allows fine-grained tokens (*organization Settings → Personal access tokens*). If it requires approval, the token reads only public repositories until an organization owner approves it.
4. **Expiration:** a date. An expiring token is the safer choice; note the date, since the preview doesn't warn before it passes, and a run with an expired token fails.
5. **Repository access:** *All repositories*. Strait copies every repository the organization owns, and *All repositories* includes those created later.
6. **Permissions**, under *Repository permissions*, all **read-only**:
   - *Contents*: branches and tags, through Git, and releases with their assets;
   - *Issues*: issues, comments and their attachments, labels, milestones and reactions;
   - *Metadata*: the repositories themselves. GitHub adds it for you.

   Nothing under *Organization permissions* or *Account permissions*.
7. Generate the token and copy it once: GitHub doesn't show it again.

In the configuration, its kind is `github-pat`:

```toml
[credentials.github-acme]
instance = "github"
kind = "github-pat"
token_file = "/etc/strait/secrets/github-acme"
```

A token has one resource owner, so two GitHub organizations need two tokens, even of the same user. A GitHub App, whose rate limit is its own and larger and which doesn't belong to a person who may leave, will be the recommended credential for organizations once Strait supports it; the preview takes fine-grained tokens only.

## A GitHub user

A **fine-grained personal access token of that user**. Strait reads a personal namespace only with its own user's token: it refuses a token of anyone else.

Create it as for [an organization](#a-github-organization), with two differences:

- **Resource owner:** **yourself**, not one of your organizations. Strait can't see a token's resource owner: a token whose resource owner is one of your organizations passes its check, but reads only your public repositories.
- **Repository access:** *All repositories*. Strait copies only the repositories you own, never those you only collaborate on.

The permissions are the same: *Contents*, *Issues* and *Metadata*, read-only. Its kind is `github-pat`.

## A Forgejo organization

An **access token of the dedicated Forgejo user** that is Owner of the destination organization, as in [the quick start](quick-start/organization.md#1-prepare-forgejo). An account that isn't Owner but belongs to a team allowed to create repositories also works, since Forgejo makes it Admin of each repository it creates. The guide leads with Owner all the same: in an organization with no human members it gives nobody any access, and it is the only setup in which [`strait replica delete`](running.md#deciding-on-a-replica) can delete a replica.

1. Signed in as that user, open *Settings → Applications*, under *Manage access tokens*.
2. **Token name:** such as `strait`.
3. **Repository and organization access:** *All*.
4. **Permissions:**

   | Category | Access | What Strait does with it |
   | --- | --- | --- |
   | organization | Read and write | Create repositories in the organization |
   | repository | Read and write | Push branches and tags; releases and their assets; set each replica's settings; delete a replica with `strait replica delete` |
   | issue | Read and write | Issues, comments and their attachments, labels, milestones; lock issues |
   | user | Read | Read the token's own account |

   Everything else: *No access*.
5. Generate the token and copy it: Forgejo shows it once. Forgejo tokens don't expire, so revoke it when the sync ends.

Strait doesn't check a token's scopes up front. A missing one shows on the first request that needs it, and the log names it as Forgejo's scope list does: `refused: the token scope write:issue lacking`, or `refused: one of the token scopes write:organization, write:repository lacking` where any of them would do. When a write needs it, Strait stops writing that kind of object to the organization, logs `the capability issue is downgraded: refused, the token lacking write:issue`, and that run exits `1`; later runs leave those objects waiting without counting a failure again, and everything else keeps syncing. Create a new token with the permission the log names, put it in place of the old one, delete the old one, then run [`strait retry`](running.md#after-fixing-a-refusal): the next run writes what waited.

In the configuration, its kind is `token`:

```toml
[credentials.forgejo]
instance = "forgejo"
kind = "token"
token_file = "/etc/strait/secrets/forgejo"
```

## A personal Forgejo namespace

An **access token of the namespace's owner**: only they can create repositories in it. Strait refuses a token of any other account, a site administrator's included.

> **Warning: this token reaches your whole Forgejo account.** Creating a repository in a user namespace needs the `write:user` scope, and `write:user` also covers the account's settings, keys, emails and applications. Strait's Forgejo connector never calls those routes: under `/user` it calls `GET /user` and `POST /user/repos` and nothing else, by construction. But anyone who reads the token on the machine that runs Strait holds your account. If you don't want that, sync into a Forgejo organization you own instead, with [an organization's token](#a-forgejo-organization).

Create it as for [an organization](#a-forgejo-organization), signed in as yourself, with these permissions:

| Category | Access | What Strait does with it |
| --- | --- | --- |
| user | Read and write | Create repositories in your namespace; read your account |
| repository | Read and write | Push branches and tags; releases and their assets; set each replica's settings |
| issue | Read and write | Issues, comments and their attachments, labels, milestones; lock issues |

Everything else, *organization* included: *No access*. Strait recognises your namespace from the token's own account, so it needs nothing more. Its kind is `token`.

## A GitLab group

An **access token of an account that is Owner of the destination group**, used by Strait alone. GitLab has two ways to make one that belongs to no person:

- **On GitLab.com, a service account.** In the top-level group, open *Settings → Service accounts* and add one; then make it a member of the destination group with the role **Owner**. Only an Owner of the top-level group can add one, and GitLab asks them to verify their identity first. A service account takes none of the seats a private group on the Free plan has, which a regular user would. Create a personal access token for it from the same page.
- **On a self-managed GitLab, a group access token.** In the destination group, open *Settings → Access tokens* and add one with the role **Owner**. On GitLab.com these need a Premium or Ultimate plan.

A personal access token of a regular user dedicated to Strait, Owner of the group, works on both.

Whichever it is:

1. **Token name:** such as `strait`.
2. **Expiration:** a date, a year away at most unless the group or the instance allows more. Note it, since the preview doesn't warn before it passes, and Strait's writes to the group fail once it has.
3. **Scopes:** `api`, and nothing else. It covers projects and their settings, and Git and Git LFS over HTTPS too: GitLab needs no `write_repository` beside it.

Strait sends the token as GitLab's `PRIVATE-TOKEN` header, and as the password of Git over HTTPS, to the instance's own address only.

**The role decides what Strait can do.** It reads it on every cycle, inherited roles included.

- **An Owner** does everything.
- **A Maintainer** can create replicas and push to them, but GitLab lets only an Owner change a project's visibility, archive it or delete it. So Strait takes one only where every replica is private, under the default [`ceiling`](configuration.md#destinations): under `"internal"` or `"public"`, the destination is refused. The replicas don't follow their source's archiving, and `strait replica delete` is refused. Issues and comments don't keep their dates, nor issues their numbers: GitLab [sets both itself](replicas.md#on-gitlab).
- **Below Maintainer,** the destination is refused.

A refused destination [gets nothing more](replicas.md#who-may-do-what), and Strait goes on with the sync's others. The log names the role the account has. A custom role counts as the one it is based on.

**Don't take Owner back from the account while replicas are open.** Only an Owner can make one private again: when its source goes private, GitLab refuses the change and the repository is [halted](replicas.md#visibility), its replica still open.

In the configuration, its kind is `token`, and the destination's `org` is the group's full path:

```toml
[instances.gitlab]
kind = "gitlab"
url = "https://gitlab.com"

[credentials.gitlab]
instance = "gitlab"
kind = "token"
token_file = "/etc/strait/secrets/gitlab"

[credentials.github-acme]
instance = "github"
kind = "github-pat"
token_file = "/etc/strait/secrets/github-acme"

[instances.github]
kind = "github"
url = "https://github.com"

[syncs.acme]
source = { credential = "github-acme", org = "acme" }

[syncs.acme.destinations.gitlab]
credential = "gitlab"
org = "acme/replicas"
```

A sync can have a Forgejo and a GitLab destination at once, each a `[syncs.<name>.destinations.<name>]` of its own.
