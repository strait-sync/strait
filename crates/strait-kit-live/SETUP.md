# Setting up GitHub.com and GitLab.com for the live kit

What a person makes once, for the job `hosted` of [`kit.yml`](../../.github/workflows/kit.yml) (KIT-6, KIT-7). The self-managed forges need none of it: a run starts its own ([README](README.md#on-the-self-managed-forges)).

Everything here is the kit's alone. **A run deletes every repository whose name starts with `strait-kit-` in the namespaces below, and every issue of `strait-scratch` in the scratch group.** Nothing you care about goes in them, and no account below is given access to anything else.

The names are examples, the ones of [`instances.example.toml`](instances.example.toml). Copy that file to `instances.toml` somewhere outside the repository, and fill it in as you go.

## GitHub.com

### Accounts

- [ ] **The test user**, `example-kit-user`: a new account, with two-factor authentication on. GitHub's terms allow a person one free machine account beside their own. It is a member of nothing but the organization below, and a collaborator on nothing but the shared repository below: one of its tokens reaches all that it does.
- [ ] In it, **one public repository** whose name doesn't start with `strait-kit-`, such as `keep`, with a README. It stays: the App's probe is refused where its installation reaches no repository, and the check below looks for it with the `HANDS` tokens.
- [ ] **The test organization**, `example-kit`: on the Free plan, made by the test user, who is its only owner.
- [ ] In the organization, *Settings > Member privileges > Allow members to delete issues for this organization*: **on**. It is off by default, and KIT-C2 deletes one.
- [ ] In the organization, one public repository to keep too, for the same reasons.
- [ ] **The shared repository**, `example-owner/shared`: public, with a README, owned by any other account, yours for instance. A collaborator may write to it, so nothing else goes in it. Invite the test user to it as a collaborator, and accept as the test user. KIT-C25 sees that it isn't taken for one of the test user's own.

The organization needs no second one beside it: `second`, which receives a repository transferred out, is the test user's account.

### The App

Signed in as the test user, *Settings > Developer settings > GitHub Apps > New GitHub App*:

- [ ] *Webhook > Active*: off.
- [ ] *Repository permissions*: **Contents: read-only**, **Issues: read-only**, **Metadata: read-only**. Nothing else, and nothing under *Organization permissions* or *Account permissions*.
- [ ] *Where can this GitHub App be installed?*: **Any account**. It is installed on two.
- [ ] Generate a private key: the secret `KIT_GITHUB_APP_KEY` is the whole `.pem` file. The App's id is `app_id`, in both credentials.
- [ ] Install it on the organization, on *All repositories*. The number that ends the installation's URL is the `installation_id` of `github-app`.
- [ ] Install it on the test user's account, on *All repositories*. That number is the `installation_id` of `github-user-app`.

### Tokens

All four are made signed in as the test user, under *Settings > Developer settings > Personal access tokens*. Give each an expiration date, a year away at most. A date is needed on the two that Strait reads with, `KIT_GITHUB_TOKEN` and `KIT_GITHUB_USER_TOKEN`: the kit checks that it is read (KIT-6).

| Secret | Kind | Resource owner | Repositories | Permissions |
|---|---|---|---|---|
| `KIT_GITHUB_TOKEN` | fine-grained | the organization | all | Contents, Issues and Metadata: read-only |
| `KIT_GITHUB_HANDS_TOKEN` | **classic** | none: all that the user reaches | | the scopes `repo` and `delete_repo` |
| `KIT_GITHUB_USER_TOKEN` | fine-grained | the test user | all | Contents, Issues and Metadata: read-only |
| `KIT_GITHUB_USER_HANDS_TOKEN` | fine-grained | the test user | all | Administration: read and write; Metadata: read-only |

- [ ] `KIT_GITHUB_TOKEN`, what Strait reads the organization with.
- [ ] `KIT_GITHUB_HANDS_TOKEN`, which makes the changes a person would in the organization: it creates, pushes to, edits, transfers and deletes repositories, and what is in them. It is classic because KIT-C4 transfers a repository, which GitHub's documentation lists for no fine-grained personal token.
- [ ] `KIT_GITHUB_USER_TOKEN`, what Strait reads the test user's account with.
- [ ] `KIT_GITHUB_USER_HANDS_TOKEN`, which creates, lists and deletes the test user's repositories, and changes nothing in them.

> **To decide before you make `KIT_GITHUB_HANDS_TOKEN`.** [ADR 0011](../../docs/adr/0011-connector-protocol.md#conformance-kit) has the kit's tokens scoped to the test organization only, and a classic token can't be: it reaches all that the test user does, which is the organization, the user's own account and the shared repository. Either the ADR is amended to allow this one, or it is a fine-grained token too: resource owner the organization, all repositories, Administration, Contents and Issues: read and write, Metadata: read-only. `second` is then left out of the file, and KIT-C4's transfer of a repository is skipped, unproven. GitHub's documentation doesn't say whether such a token may upload a release's asset, or transfer or delete an issue, which the cases do too: the first run would tell.

### Check it

With `github-app.pem` and `instances.toml` in the current folder, and the four tokens in the environment under the names above:

```sh
cargo run --manifest-path <the repository>/Cargo.toml -p strait-kit-live -- check --instances instances.toml --subject github
```

It changes nothing, and says of each credential whether it is as set up, or what isn't. Of the two `HANDS` tokens, it sees only that they answer and reach the repositories to keep: a permission they lack shows once a run needs it.

## GitLab.com

- [ ] **The test group**, `example-kit`: top-level, public, on the Free plan. GitLab limits a private one to five users. GitLab.com may ask its Owner to verify their identity before it lets them make a service account.
- [ ] **The scratch group**, `example-kit-scratch`: top-level and public too. It can't be a subgroup of the first: it is outside every destination (KIT-11). It is the `scratch_namespace` of the instance.
- [ ] In the test group, *Settings > Service accounts > Add service account*. It takes no seat.
- [ ] Add the service account to **both** groups as **Owner**: *Manage > Members > Invite members*. It is a member of neither until then.
- [ ] `KIT_GITLAB_COM_TOKEN`: on the service account's line, *Manage access tokens > Generate token*, with an **expiration date**, a year away at most, and the scope **`api`** alone.
- [ ] Check it as above, with `--subject gitlab-com`.

GitLab keeps a deleted project for days, and the kit names its own anew at each run (KIT-16): deleted ones pile up in the group until GitLab removes them.

## The repository

- [ ] The label `kit-live`, which has a pull request run the live kit.
- [ ] *Settings > Actions > Policies*: a policy whose *Restrict events* allows `pull_request_target` for `.github/workflows/kit-label.yml`, which takes that label off at each push. [GitHub blocks the event](https://docs.github.com/en/actions/reference/security/securely-using-pull_request_target) in public repositories by default, so that workflow ends in a startup failure. The rule lists all that is permitted: hold the policy to that file, or it stops the other workflows. Until then a pushed commit still runs nothing, since the kit runs only when the label is added, but the label has to be taken off by hand before it can be added again.
- [ ] The environment `kit-live`: *Deployment branches and tags > Selected branches and tags*, with two **branch** rules, `main` and `refs/pull/*/merge`. No required reviewer: each night would wait for one.
- [ ] In the environment, the variable `KIT_INSTANCES`: the whole of `instances.toml`, which holds no secret.
- [ ] In the environment, not in the repository, the six secrets: `KIT_GITHUB_APP_KEY`, `KIT_GITHUB_TOKEN`, `KIT_GITHUB_HANDS_TOKEN`, `KIT_GITHUB_USER_TOKEN`, `KIT_GITHUB_USER_HANDS_TOKEN` and `KIT_GITLAB_COM_TOKEN`.
- [ ] Add the label to a pull request, and read the job `hosted`: it starts with the same check, then runs the cases.
- [ ] Put the day the first token expires in a calendar. From then on, the check fails and names the credential.
