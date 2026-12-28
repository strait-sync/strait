# A GitHub organization to a Forgejo organization

This walkthrough copies the GitHub organization `acme` to a Forgejo organization `acme-replicas` on `https://forgejo.example`. Replace the three with your own.

## 1. Prepare Forgejo

Strait writes with a **dedicated Forgejo user** that owns a **dedicated organization** with no human members. Owner there gives nobody else any access, and lets Strait do everything a replica needs.

1. Create a Forgejo user for Strait, such as `strait-bot`: register it, or have a site administrator create it under *Site administration → User accounts*. Use it for Strait alone.
2. Signed in as `strait-bot`, create the organization `acme-replicas` (*+ → New organization*). `strait-bot` is its Owner.
3. Add no one else to it. A person who wants to read the replicas gets read access to them, nothing more (see [What a replica holds](../replicas.md#who-may-do-what)).

## 2. Create the two tokens

Follow [Credentials](../credentials.md):

- [a GitHub fine-grained token for an organization](../credentials.md#with-a-personal-token-instead), with `acme` as its resource owner. It is the quickest way to try Strait out; for a sync you keep, [a GitHub App](../credentials.md#a-github-organization) is the better credential;
- [a Forgejo token for an organization](../credentials.md#a-forgejo-organization), created as `strait-bot`.

## 3. Save them

Make a working directory and store each token in a file only you can read. `read -s` keeps the token out of your shell history and off the screen:

```sh
mkdir -p ~/strait && cd ~/strait
umask 077
mkdir -p secrets
read -rsp 'GitHub token: ' token && printf '%s\n' "$token" > secrets/github-acme && unset token; echo
read -rsp 'Forgejo token: ' token && printf '%s\n' "$token" > secrets/forgejo && unset token; echo
```

## 4. Write the configuration

Save this as `~/strait/strait.toml` (`strait init --config ~/strait/strait.toml` writes a similar file to fill in):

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
token_file = "secrets/github-acme"

[credentials.forgejo]
instance = "forgejo"
kind = "token"
token_file = "secrets/forgejo"

[syncs.acme]
source = { credential = "github-acme", org = "acme" }

[syncs.acme.destinations.forgejo]
credential = "forgejo"
org = "acme-replicas"
```

A relative `token_file` is read from the directory you run `strait` in; on a server, give absolute paths. [Configuration](../configuration.md) lists every key.

## 5. Run it

```sh
cd ~/strait
strait config check --config strait.toml --data-dir data
strait run --once --config strait.toml --data-dir data
```

The first command changes nothing: it says what is wrong with the file, the tokens or the accounts' rights, all at once ([Checking the file](../configuration.md#checking-the-file)). Fix that before the run.

Strait checks each namespace and credential, lists `acme`'s repositories (`sweep started`), fetches each into its Git cache, creates a private replica of each but the forks in `acme-replicas`, pushes its branches and tags, then copies its labels, milestones, issues, comments and releases. It logs as it goes, and ends with a line such as:

```text
INFO run done repositories=12 provisioned=12 not_provisioned=0 refs_pushed=87 refs_deleted=0 refs_refused=0 corrections=0 tips_pruned=0 failures=0
```

A first run on a large organization takes a while. Fetching the repositories into the cache comes first, with a `fetching the source repository into the cache` line for each, and can take minutes before the first replica appears; later runs fetch only what changed, without that line. Strait also paces itself under GitHub's and Forgejo's rate limits. It exits `0` when everything went through, and `1` when something failed: the log above the last line says what. A second `strait` started while one runs exits at once and writes nothing.

## 6. Look at the replicas

On Forgejo, `acme-replicas` now holds one private repository per repository of `acme`, forks aside, with:

- the same branches and tags;
- the issues, created in the order of their GitHub numbers, each locked, with its comments; each issue and comment starts with a header naming its GitHub author and linking to the original. Forgejo numbers issues itself, so a number differs from GitHub's where a pull request took a number there;
- the images and videos attached to those issues and comments, and the other files too where the GitHub repository is public;
- the labels and milestones;
- the published releases, each with its assets;
- the repository's website field pointing at the GitHub repository, and its Actions, packages, wiki and pull requests turned off.

[What a replica holds](../replicas.md) explains each.

## 7. Run it again

Change something on GitHub: comment on an issue, add a label, push a branch. Then run the same command again. The run copies what changed and nothing else.

Next: [keep it running](../running.md).
