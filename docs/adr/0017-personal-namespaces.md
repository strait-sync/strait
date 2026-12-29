---
status: accepted
---

# Personal namespaces: a user account as a source or a destination

A source or a destination is a **namespace**: an organization, a GitLab group, or a user's personal namespace. The first milestone syncs a personal GitHub account to a personal Forgejo or Codeberg account. It also syncs a personal account to an organization, and an organization to a personal account. A personal source holds only the repositories that account owns, and Strait reads it only with that account's own credential. A personal Forgejo destination is written with its owner's own token, because nobody else can create repositories there. That token reaches the whole account, so the Forgejo connector calls a closed list of routes and never touches the account's settings, keys, emails or applications. Every namespace is identified by its numeric id, not its login: a rename stops the sync until the file says so, and a login reused by another account is refused. A repository that moves between two syncs of one deployment, the usual "I moved my project into my organization", is **handed over** when both syncs replicate it into the same destination namespace. Two syncs may share a destination namespace. Their repositories' names never displace each other, and a clash is resolved before anything is provisioned. A GitLab personal namespace waits for a test.

## Namespaces

- **A namespace** is what holds repositories on a forge: a GitHub organization or user, a GitLab group or user, a Forgejo organization or user. A source is one namespace; a destination is one namespace. ADR 0009's "organization" means a namespace wherever the rule doesn't depend on organization-only features.
- **Pairings in the milestone:** GitHub user to Forgejo user, GitHub user to Forgejo organization, GitHub organization to Forgejo user, alongside the organization-to-organization and organization-to-group pairs. Once the engine treats both kinds as one thing on each side, each pair costs little.
- **A GitLab personal namespace as a destination waits for a test**, kept out of the preview: which role a user holds on their own projects, whether it sets an issue's `iid` and `created_at` (ADR 0004's number parity), and how a token for it is scoped, since a service account can't own personal projects. Until the test lands, `config check` refuses a `user` on a GitLab destination. If the test finds real complications, the GitLab personal namespace moves after the milestone.
- **The configuration declares the kind.** A source and a destination take exactly one of `org = "…"` and `user = "…"`. `org` keeps its meaning, a GitLab group path included, so no existing file breaks. The probe checks that the namespace is of the declared kind. A mismatch is an error, not a guess, and `plan` and the docs can say what each kind implies.

## A personal source

- **Only the repositories the namespace owns.** GitHub lists a user's repositories by affiliation, and `repositories` defaults to `[OWNER, COLLABORATOR]` on users and organizations alike. The sweep asks for `ownerAffiliations: [OWNER]` on both kinds. A repository the user only collaborates on belongs to someone else: its deletion, its privacy and its legal owner aren't the user's. A repository of the user's organization is that organization's. Each of the user's organizations is its own sync, which may point at the same destination (Several syncs in one destination namespace, below). One sync spanning several owners would give "transferred out" and the LFS allowance (billed to each owner) no single meaning.
- **Forks stay excluded by default** (ADR 0009). Personal namespaces are full of contribution forks, so the default matters more there. `plan` lists the forks it excludes, with their sizes.
- **The source is the credential's own account.** A personal source is read by a fine-grained PAT of that user, or by a GitHub App installed on that user's account. The probe refuses any other: for a PAT, the `viewer`'s id must be the namespace's; for an App, the installation's account must be. Organizations keep ADR 0010's rule.
  - **Why: privacy.** A credential reading another person's namespace sees only its public repositories. Pointed at someone else's account, Strait would be a tool for copying a stranger's whole account, issues and comments included, with nothing in it the owner agreed to. And its access check couldn't tell a repository that went private from one that was deleted.
  - **A stated limit:** Strait can't read a fine-grained PAT's resource owner. A PAT of the user whose resource owner is one of their organizations passes the `viewer` check and sees only the user's public repositories. `plan` shows how many private repositories it found, and the docs say to choose the user as the resource owner.
- **No `internal` visibility.** GitHub offers it only to Enterprise Cloud organizations. ADR 0009's mapping is unchanged.

## A personal destination

### The credential

- **The owner's own token, and nothing else.** On Forgejo, only a namespace's owner or a site administrator can create a repository in a user namespace: `POST /user/repos` creates in the token's own namespace, and an Admin collaborator can't create there (Forgejo v17.0.3, `routers/api/v1/api.go`, `routers/api/v1/repo/repo.go`, `routers/api/v1/repo/migrate.go`). ADR 0010's dedicated user doesn't fit. The probe reads `GET /user` and refuses the destination unless that account's id is the destination namespace's. A site administrator creating through `POST /admin/users/{username}/repos` is not supported: a stronger credential still, and the administrator, not the owner, would auto-watch every replica.
- **The scopes** are `write:repository`, `write:issue`, and `write:user`, which creating a repository in a user namespace and deleting one there both need (`tokenRequiresRepoOwnerScope`), with `read:user` for the id check. The kit pins the list. The owner holds Owner on their replicas, so `strait replica delete` works.
- **`write:user` is a whole-account credential.** The docs say so plainly, and suggest a Forgejo organization the person owns (a GitHub user to a Forgejo organization) to anyone who doesn't want such a token on a server.

### The closed route list (amends ADR 0011)

- **The Forgejo connector builds requests from a closed list of route templates.** Under `/user`, the list holds exactly `GET /user` and `POST /user/repos`. Nothing else under `/user/` is ever called, with any credential: not `/user/settings`, `/user/keys`, `/user/gpg_keys`, `/user/emails`, `/user/applications`, `/user/hooks` or any route the list doesn't name. A test over every recorded and live run asserts it.
- **A guarantee, not a promise.** A user's token reaches their whole account, so "Strait never reads or writes your account's settings, keys, emails or applications" has to hold by construction. It sits next to ADR 0011's "a credential goes only to its instance's origins": the engine decides where a token goes, and the connector's route list decides what it can do there.
- **Strait never changes account settings,** so it never reads them either (Activity, below).
- **The docs recommend a token used by Strait alone,** with exactly the listed scopes, and revoked when the sync ends. Forgejo tokens can't expire (v17.0.3 has no expiry field; ADR 0010). On GitHub, the docs recommend an expiring fine-grained PAT, whose expiry Strait already reads and warns about 30 days ahead.

### Protections don't bind the owner (amends ADR 0002)

- **The owner can push to replicas, comment on locked issues and turn CI back on.** In an organization, the docs keep humans read-only (ADR 0002). In a personal namespace, the human is the owner, and no role is above them.
- **Protections still apply** (locks, signposting, features off) and stop everyone else.
- **The owner's edits are drift:** corrected and recorded in the sync log like anyone's (ADR 0002). The docs say a replica isn't the owner's to edit either.
- **A native object is told apart by its mapping and its origin marker, never by its author.** In a personal namespace, Strait's copies and the owner's own comments have the same author. The owner's objects carry no marker, so they are native, and never adopted or deleted.

### Adoption in a namespace Strait's account owns (amends ADR 0006)

- **Authorship proves nothing there.** ADR 0006 adopts an object only if it carries a marker and Strait's account created it. Strangers are still excluded by the author check, but the owner and Strait are the same account.
- **So adoption rests on the markers:** the origin marker on every object, and `refs/strait/replica` (ADR 0010) on every repository. A repository the owner created by hand has no repository marker, and is reported for a person to confirm, never adopted, even with a `create_repo` entry by Strait's account in the activity feed. An object the owner wrote carries no origin marker unless someone copies one there, which the docs warn against.

### Activity and attribution

- **Every copy is posted as the owner.** Thousands of issues and comments, other people's included, land in the owner's heatmap and public activity, credited to their original authors by the attribution header (ADR 0005).
- **Notifications are not a problem** (Forgejo v17.0.3, `models/activities/notification_list.go`, `models/activities/action.go`): Forgejo never notifies the doer, a new repository is auto-watched by its creator only, followers get no feed of a user's actions, and mentions are already neutralised (ADR 0007).
- **Strait never changes account settings.** Forgejo's "Hide activity from profile page" (`keep_activity_private`) hides the heatmap and removes the user's actions from every other viewer's feeds. `plan` and the docs recommend it for a personal destination under a public ceiling. Strait doesn't read it: `GET /user/settings` is outside the closed route list, and a recommendation that is always shown costs nothing.
- **The attribution header is the same for every author,** the owner's own text included ("by @pavel on GitHub"). Leaving it out for the owner's text would infer an account link, which Strait never does (ADR 0005), and would make that text look native.

## Identity of a namespace

- **Recorded by id, not by login.** At the first probe, Strait records each namespace's numeric id, and on GitHub its node id, beside the configured login (ADR 0010's keys the state knows). A user renames far more often than an organization, and a personal account controls both ends. The rule applies to both sides and both kinds.
- **A configured login that resolves to another id is refused,** as a credential's changed account is (ADR 0010). A deleted GitHub login becomes available to anyone after 90 days, and an old login can be claimed after a rename. The id check is what keeps a stranger's account from ever being read as the old source, or written as the old destination.
- **A configured login that no longer resolves to the recorded id is not followed.** Strait looks the namespace up by its recorded id: on GitHub, `nodes(ids:)` with the recorded node id, since `user(login:)` and `organization(login:)` don't follow renames. A Forgejo instance answers an old login with a redirect to the new one (`user_redirect`, kept until someone claims the old name), which the connector reports and never follows for a write.
  - **Renamed:** the namespace answers under a new login. Every replica of the sync, or of that destination, goes `disconnected` (ADR 0002), with an action-needed condition naming the new login, until the file names it. Following renames by itself would leave the file disagreeing with what runs.
  - **Deleted:** the source namespace doesn't answer by id. Every replica of the sync goes `orphaned`, reason "namespace deleted", and ADR 0009's window, narrowing and decision follow.
  - **Unresolved:** the lookup by id fails for another reason. The sync is `disconnected`, action needed. If the namespace is still unresolved after a grace period of 7 days, it is treated as deleted.
- **A login edit under a known key is allowed when it resolves to the recorded id** (amends ADR 0010, keys the state knows). Any other change of namespace under a known sync or destination key is still refused.
- **A deleted account keeps ADR 0009's 90-day window,** although GitHub can't restore a deleted account, and the window exists to match GitHub's repository restore window. One rule everywhere, and the window gives a person who forgot to stop the sync before deleting their account (Leaving GitHub, below) time to notice before anything is narrowed. Narrowing is the reversible default anyway.

## Several syncs in one destination namespace (amends ADR 0009)

A user with two organizations declares three syncs, often into one Codeberg account. Two sources can each have a `dotfiles`.

- **Allowed.** Syncs may share a destination namespace on one forge instance.
- **No name displaces another, and order never decides.** ADR 0009 keeps a derived path from taking the name of another repository of the same source. That rule now covers every repository selected by any sync into the same destination namespace.
- **A clash found before provisioning provisions neither.** When two syncs' selected repositories would take the same path in one destination namespace, and neither has a replica there yet, both are **not provisioned**, reason `path_clash`, naming the other sync, action needed, until a `paths` override names a path for one of them. `plan` shows clashes before a first run, from the latest sweeps.
- **A clash that appears later never moves an existing replica.** A new repository in one source whose name another sync already replicates there is not provisioned, reason `path_taken`, naming the sync, until an override names a path. An existing replica is never moved, renamed or overwritten.
- **A per-destination prefix** (`foo-dotfiles`) could resolve clashes in bulk. It is a configuration key, not a model change, and waits until someone asks.

## Handover between syncs (amends ADR 0009)

The most common lifecycle event of a personal account is moving a project into one of the user's organizations. GitHub keeps the repository's id and its issues' ids across a transfer (ADR 0009, measured). Without a handover, the user's sync orphans the replica, and the organization's sync creates a second one, which clashes with the first if both point at the same destination namespace.

- **ADR 0009's "an id Strait knows" covers the whole deployment.** A repository whose id another sync of the same deployment knows, and which leaves that sync (A) and appears in another (B), is a **handover**, not a creation, on each of B's destinations that is the same forge instance and the same namespace as one of A's.
- **On such a destination:** B takes over A's mapping and replica. Nothing is created and nothing is orphaned. The replica keeps its path, and the handover is a sync-log entry. B reads the repository in full once, since its cursor holds no position for it (ADR 0008's resync): an unchanged object writes nothing (ADR 0006's fingerprints), and objects changed in transit are caught.
- **Two conditions:**
  - **B's selection must include the repository.** If it doesn't, there is no handover: the repository stays `orphaned` in A, as ADR 0009 says.
  - **B's ceiling applies.** If it is stricter than A's, the replica is narrowed first (ADR 0009's priority 0), then handed over.
- **On A's other destinations,** the replica goes `orphaned` as today. **On B's other destinations,** the repository is a creation.
- **Moving a replica between destination namespaces** with the destination's own transfer is a later option: it brings in the destination's transfer rules (acceptance, redirects, permissions on both sides).

## A destination namespace that is full

- **Codeberg caps a user or an organization at 100 repositories,** raised on request. A Forgejo instance can set a per-user creation limit. No endpoint exposes either.
- **A new not-provisioned reason, `namespace_full`,** for any namespace kind, found from the create's outcome, a new one of the same name. Action needed, and rechecked every sweep, so a raised limit or a freed slot clears it (ADR 0009, ADR 0016). _Amended after the conformance kit's first live runs: Forgejo 17.0 refuses such a create with a `500` that says nothing, for an organization as for a user. A create that gets a `500` from an instance that answers a read right after is `namespace_full` too, worded as probable ([ADR 0015](0015-rejected-objects.md#a-500-on-a-write-amendment)). The repository may exist all the same: its pending row is resolved before the next create. The next cycle creates that repository after the others, and those waiting so each have their turn, the one tried longest ago first: however many Forgejo fails on for another cause, they never keep the others out for good._
- **`plan` warns** when a Codeberg destination's selection exceeds 100 repositories.

## Budgets and the LFS allowance (amends ADR 0010)

- **The docs lead with a fine-grained PAT for a personal source.** It takes one step. A GitHub App installed on a user account gets 5,000 requests an hour, plus 50 per repository above 20, and none of the per-user increase an organization installation gets: below 20 repositories it is the same size as a PAT, though not shared. The App stays supported. The docs still lead with the App for organizations.
- **A personal PAT's budget is shared** with everything its owner runs: `gh`, an IDE, scripts (ADR 0008's reserve, 20%, is unchanged). `plan` shows the estimated share of each budget a first run and the steady state would take, so a share that leaves the owner's own tools short is visible before it bites.
- **The LFS allowance is per source namespace,** with the same 5 GiB default. GitHub Free gives a personal account the same 10 GiB of LFS bandwidth a month as an organization, billed to the owner, and exceeding it disables LFS for the account until next month.

## Leaving GitHub

For a personal account, the likely end state is "I moved to Codeberg, now I delete my GitHub account". If the sync still runs then, ADR 0009 plays out: every replica goes `orphaned`, issues stay locked, signposting points at a GitHub that's gone, and after 90 days the replicas are narrowed to private.

- **No new mechanism in the milestone.** The docs describe leaving: remove the sync from the file before deleting the account (its replicas go `stopped` and are kept as they are, ADR 0010), revoke Strait's tokens, then unlock issues and clear signposting by hand.
- **`cut over` for this case comes after the milestone:** unlock every copy, clear signposting, forget the sync. ADR 0002's `cut over` is the state it needs, already modelled. Unlocking thousands of issues by hand is the real gap.

## Codeberg

Nothing changes from ADR 0009, for a personal namespace or an organization. A Codeberg destination still needs an explicit `ceiling = "public"`, its default selection is public repositories only, and its terms (§ 2 (1) 4, § 4 (2)) make no difference between personal accounts and organizations. A personal account with activity of its own is no worse than the organization with real activity ADR 0009 advises.

## Amendments to earlier ADRs

- **ADR 0002, protecting replicas.** In a personal namespace, protections bind everyone but the owner. The owner's edits are drift. Roles can't be recommended there.
- **ADR 0006, adoption.** In a namespace Strait's account owns, adoption rests on the origin marker and `refs/strait/replica`. A repository without the repository marker is reported, never adopted.
- **ADR 0008, the sweep.** It runs over `organization(login:)` or `user(login:)` by the declared kind, with `ownerAffiliations: [OWNER]`, reads the namespace's id each cycle, and looks a namespace that no longer resolves up by its node id.
- **ADR 0009, selection.** A source's repositories are those its namespace owns. Forks are still excluded by default.
- **ADR 0009, paths.** A derived path never takes the name of a repository selected by another sync into the same destination namespace. A clash before provisioning provisions neither (`path_clash`); a later one never moves an existing replica (`path_taken`).
- **ADR 0009, repository events.** A repository leaving one sync for another of the same deployment is handed over on a shared destination namespace. Elsewhere it is still orphaned in the first and created in the second.
- **ADR 0009, orphaned.** Also entered for every replica of a sync whose source namespace is deleted, after the namespace's id is confirmed gone.
- **ADR 0009, not provisioned.** A new reason: `namespace_full`.
- **ADR 0010, configuration.** `org` or `user` on a source and a destination. A login edit under a known key is allowed when it resolves to the recorded id.
- **ADR 0010, credentials.** A personal source is read only with its own account's credential. A personal Forgejo destination is written only with its owner's token. The docs lead with a fine-grained PAT for a personal source. `plan` shows each budget's estimated share. The LFS allowance is per source namespace.
- **ADR 0011, credentials.** The Forgejo connector calls a closed list of routes. Under `/user`, only `GET /user` and `POST /user/repos`.
- **ADR 0011, outcomes.** A new outcome, `namespace_full`, for a create the namespace's repository limit refuses. _Amended by [ADR 0015](0015-rejected-objects.md#a-500-on-a-write-amendment): or probably does, for one that fails alone._
- **ADR 0015, outcome classes.** `namespace_full` on provisioning is in the repository class: the repository isn't provisioned.
- **ADR 0016, conditions.** Action needed: a path clash between two syncs, a path another sync's replica holds, a full namespace, a namespace renamed or unresolved, and a configured login that resolves to another namespace's id.

## Considered options

- **A personal source spanning the user's collaborator and organization repositories:** several owners in one sync, so "transferred out", deletion, privacy and the LFS allowance would each have several meanings. Organizations are their own syncs.
- **Any personal namespace as a source, read with anyone's credential:** public repositories only, no way to tell "went private" from "deleted", and a tool for copying a stranger's account.
- **One `namespace` key with the kind detected:** a typo in the kind would pass silently, and `plan` couldn't say what the kind implies.
- **Following renames automatically:** the file would disagree with what runs, and a redirect can be taken over by whoever claims the old name.
- **`disconnected` forever for a namespace that no longer resolves:** third parties' text from a deleted account would stay on replicas indefinitely, against ADR 0009's reason for the window.
- **Narrowing at once on a confirmed account deletion:** no restore window to wait for, but it punishes a person who forgot to stop the sync, and two rules for one state.
- **Refusing personal destinations because protections can't bind the owner:** they never could, and it would rule out the main use case.
- **The site-administrator route on self-hosted Forgejo:** a stronger credential, and the administrator auto-watches every replica.
- **Turning on "Hide activity" for the owner:** Strait would change account settings, which it never does, and need a route outside the closed list.
- **Reading the setting to raise a condition:** the same route, for a recommendation that costs nothing to show always.
- **Dropping the attribution header on the owner's own text:** infers an account link and makes the owner's text look native.
- **Leading with the App for personal sources:** below 20 repositories it buys a budget of the same size, for an extra registration.
- **No handover, orphaned and created:** a duplicate replica, a clash in a shared namespace, and a 90-day wait for the commonest event a personal account has.
- **Moving the replica between destination namespaces at handover:** the destination's transfer rules, later.
- **First come, first served on a cross-sync name clash:** the result would depend on the order syncs happen to run in.
- **A minimal `cut over` in the milestone:** a mechanism for the end of a sync while the milestone is about running one. Documented leaving now, `cut over` after.
- **A rejection for a full namespace:** a repository a destination can't host is what "not provisioned" means, and the reason clears by itself.

## Horizon check

- **H2 (N-to-N, two-way):** kept open. A namespace is a namespace on either end. Handover is the same mapping moving between two links, which N-to-N needs anyway. Personal namespaces make two-way sync more likely (the owner writes on both ends), and nothing here assumes they won't.
- **H3 plugins:** kept open. The namespace kind is part of the destination's configuration and probe, and a plugin declares which kinds it holds. A closed route list is a core connector's discipline. The protocol can't enforce it on a plugin, as ADR 0011 says of everything but token secrecy and the request floor.
- **H3 interconnection:** kept open. Nothing here assumes one source per destination namespace; the clash rules assume several.

## Open questions

- **GitLab personal namespaces:** the test above.
- **A GitHub user rename over the REST API:** GitHub documents that API requests with an organization's old name answer `404` and says nothing for users. The lookup by node id doesn't depend on it.
- **Codeberg's API limits:** about 2,000 requests per 10 minutes observed on anonymous responses, nothing documented. Forgejo's default configured budget (5,000 an hour, serial, ADR 0008) stays below it.

## Not covered

- `cut over` for leaving a source: gradual migration, after the milestone.
- A prefix for repositories of several syncs in one namespace.
- Members and roles in personal namespaces: beyond the milestone, as for organizations.
