# A GitHub user to a personal Forgejo namespace

This walkthrough copies the repositories of the GitHub user `ada` to the Forgejo user `ada` on `https://forgejo.example`. Replace them with your own logins: they needn't match.

## Before you choose this setup

**Strait writes to your personal Forgejo namespace with your own token, and that token reaches your whole Forgejo account.** Only a namespace's owner can create repositories in it, so no dedicated user can do it for you, and creating a repository there needs Forgejo's `write:user` scope. With `write:user`, a token can change your account's settings, keys, emails and applications.

Strait itself never uses it for that: its Forgejo connector calls a closed list of routes, and under `/user` that list holds `GET /user` and `POST /user/repos` and nothing else. But the token sits on the machine that runs Strait, and anyone who reads it there holds your account.

If you don't want such a token on a server, sync into a **Forgejo organization you own** instead: create an organization, then follow [the organization walkthrough](organization.md) from step 2, with your own account in place of `strait-bot` and the source below in place of `acme`. That token needs no `write:user`.

Two more things change in a personal namespace:

- **Every copy is posted as you.** Each issue and comment Strait copies, other people's included, is created by your account, credited to its GitHub author by its header. By default every replica is private, so that activity shows only to you and to people you give access. If you set a [`ceiling`](../replicas.md#visibility) that lets replicas be public, turn on *Hide activity from profile page* in your Forgejo settings, under *Profile*, to keep it out of your public activity. Strait never changes account settings itself.
- **Replicas aren't yours to edit either.** You own them, so Forgejo lets you push, comment on locked issues or turn Actions back on, and nothing stops you. But Strait treats your edits like anyone's: it puts the source's version back the next time that branch or tag changes on GitHub, or Strait [next writes](../replicas.md#edits-on-a-replica) that issue or comment. Work on GitHub, the source.

## 1. Create the two tokens

Follow [Credentials](../credentials.md):

- [a GitHub fine-grained token for your user](../credentials.md#a-github-user), with **yourself** as its resource owner, not one of your organizations;
- [a Forgejo token for your personal namespace](../credentials.md#a-personal-forgejo-namespace), created signed in as yourself.

## 2. Save them

Make a working directory and store each token in a file only you can read:

```sh
mkdir -p ~/strait && cd ~/strait
umask 077
mkdir -p secrets
read -rsp 'GitHub token: ' token && printf '%s\n' "$token" > secrets/github-ada && unset token; echo
read -rsp 'Forgejo token: ' token && printf '%s\n' "$token" > secrets/forgejo-ada && unset token; echo
```

## 3. Write the configuration

Save this as `~/strait/strait.toml`. A personal namespace is named with `user`, an organization with `org`:

```toml
# strait.toml
[instances.github]
kind = "github"
url = "https://github.com"

[instances.forgejo]
kind = "forgejo"
url = "https://forgejo.example"

[credentials.github-ada]
instance = "github"
kind = "github-pat"
token_file = "secrets/github-ada"

[credentials.forgejo-ada]
instance = "forgejo"
kind = "token"
token_file = "secrets/forgejo-ada"

[syncs.ada]
source = { credential = "github-ada", user = "ada" }

[syncs.ada.destinations.forgejo]
credential = "forgejo-ada"
user = "ada"
```

## 4. Run it

```sh
cd ~/strait
strait config check --config strait.toml --data-dir data
strait run --once --config strait.toml --data-dir data
```

The first command changes nothing: it says what is wrong with the file, the tokens or the accounts' rights, all at once ([Checking the file](../configuration.md#checking-the-file)). Fix that before the run.

Both check that each token is the namespace's own: the GitHub token must belong to `ada`, and the Forgejo token to the Forgejo user `ada`. Any other account is refused, a Forgejo site administrator's included. A login that names an organization where the file says `user`, or the reverse, is refused too.

If either stops on the Forgejo destination with `wasn't probed: refused: the token scope read:organization lacking`, the Forgejo `user` in the file isn't the token's own account: Strait then looks the login up as an organization, which a token without the *organization* scope may not do. Check the login, and that you created the token signed in as that user.

The run then copies **the repositories `ada` owns**: not those `ada` only collaborates on, and not those of `ada`'s organizations. Each organization is a sync of its own, and several syncs may point at the same Forgejo namespace, as long as no two of their repositories share a name (see [the limits](../limits.md)).

The run ends with a `run done` line, as in [the organization walkthrough](organization.md#5-run-it), and exits `0` when everything went through.

If the run finds fewer private repositories than you expected, check the GitHub token's resource owner: a token whose resource owner is one of your organizations passes Strait's check, but reads only your public repositories.

## 5. Look at the replicas, then run again

Your Forgejo account now holds one private repository per repository you own on GitHub, forks aside, under the same name, with its branches, tags, releases, issues, comments, attachments, labels and milestones ([What a replica holds](../replicas.md)). Change something on GitHub, run the same command again, and the change is carried.

Next: [keep it running](../running.md). To stop syncing, or before deleting your GitHub account, read [Stopping a sync](../stopping.md).
