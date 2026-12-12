---
status: accepted
---

# Attribution as text; account links supplied, never inferred

Strait writes to every destination as its own account. Neither GitLab nor Forgejo lets anyone but an instance admin set an object's author, and customers aren't admins on GitLab.com or Codeberg. So the first milestone credits authors with **attribution**: text that the engine renders on each issue, comment and release it writes. An **Actor** is keyed on the most stable id its forge instance offers. Its login is only displayed, and it is re-rendered from the source. Strait never works out on its own that two Actors are the same person. An **account link**, which the organization states, is defined now and built later. The milestone renders every Actor as text and never pings anyone. Purging one person's data is designed but not shipped: a **redaction** request in the configuration, resolved to object origins in the sync state when it is made. _Amended by [ADR 0010](0010-running-strait.md): the request is made by a command and lives in the sync state._ The sync log's overwritten content is purged by object, because no forge can say who made an edit (amends ADR 0002).

## Actors

- **An Actor is `{ instance, id, login, url, kind }`** (ADR 0004), keyed on (forge instance, id), where `id` is the most stable identifier the instance offers, as for origins in ADR 0004: the numeric user id on GitHub, GitLab and Forgejo, never the login; an actor's IRI on ForgeFed. A login can change, and GitHub frees it for anyone to claim: right away after a rename, 90 days after a deletion.
- **No inference.** Strait doesn't match emails, look up profiles or compare logins across forges to decide who is who. GitHub's Acceptable Use Policy (section 8) and GDPR data minimisation weigh against it, and in a SaaS a cross-customer identity graph would make the operator a controller (legal research note, private).

## Attribution

- **Destination-side rendering.** The engine renders attribution; a connector only escapes the result for its forge's dialect. Attribution isn't part of the canonical snapshot. Drift is detected against the *expected rendering*, and H2's merge base keeps the raw source body.
- **Every issue, comment and release Strait writes gets a header** at the top of its body. Objects imported by a provisioning bootstrap (Forgejo's `POST /repos/migrate`) get it from their first reconciliation onwards. One rendering rule everywhere is worth a credit that appears twice in Forgejo's web UI.
- **First line:**
  - the author's login, defused, as plain text; _Amended by [ADR 0011](0011-connector-protocol.md): defused by the destination connector's neutralisation, like the rest of the body, not by a separate step._
  - the source forge's name;
  - a link to the source object;
  - the source creation date, on every destination, whether or not it can backdate. _Amended after [ADR 0004](0004-canonical-model.md): for a release, its `published_at` (ADR 0004). A draft, on a destination that can hold one, gets no date until it is published._
- **No profile link in the header.** The login comes from the Actor and can be stale (below). A renamed login can be claimed at once, so a stale profile link could point to a stranger. GitHub always shows the current login on the source object it links to.
- **Second line, only when it isn't empty:** assignees and `closed_by` for an issue, as text. _Amended by [ADR 0014](0014-destination-rules.md): with `closed_at` after `closed_by`; a third line carries fields the destination doesn't hold, and relations come fourth (ADR 0007)._
- **Special Actors:**
  - `ghost`: "a deleted user". Every deleted GitHub account shares one ghost Actor (id 10137), so it can never be redacted or put in an account link;
  - `bot`: the login as the source shows it;
  - a redacted Actor: "a removed user" (below).
- **Marker.** The header sits between `<!-- strait:attribution -->` and `<!-- /strait -->`, so H2's return path and drift comparison can find it and remove it. _Amended by [ADR 0014](0014-destination-rules.md): it is one of Strait's blocks, with the reactions footer and the collapse around a minimized comment; drift comparison and the return path cover all three._
- **`@mentions` in source text never ping.** Each one is defused and linked to the source profile by login. That is what GitHub itself does with the same text, at view time.
- **Assignees and `closed_by` as text are the documented rendering**, not a degradation, so they aren't logged as degraded on every issue. Each assignment change rewrites the body, and adds a version to the replica's body history (GitLab description versions, Forgejo content history).
- **Re-rendered from current source state on every write.** A rename or a ghosting must reach every replica within the **same bound as propagating deletions**. [ADR 0008](0008-change-detection.md) sets that bound and budgets the detection ([input](0008-change-detection.md#actors)). In one test on GitHub, a rename showed the new login at once, and a deleted account's issues and comments were re-attributed to `ghost` within minutes. In that test, neither changed those objects' `updated_at` or added a timeline event. Only the Actor's own record reveals them ([results](0008-change-detection.md#actors)). _Amended by [ADR 0008](0008-change-detection.md): attribution has its own bound, tighter than deletions: detection within the Actor-check cadence; every object crediting a renamed or ghosted Actor re-rendered within 1 hour, from a shared budget of about 500 objects an hour across all such Actors; beyond that, at the pace of the tightest destination budget._

## Account links

An **account link** is a set of Actors, at most one per forge instance, that the organization states belong to the same person. The milestone defines the concept and doesn't build it.

- **Stated, never inferred.** Only the organization running Strait creates a link.
- **At most one Actor per forge instance.** A link is a set, not a pairwise mapping, so N-to-N raises no transitivity question.
- **Scoped to one deployment.** A SaaS never shares links across customers.
- **Revocable.** Removing a link takes effect at the next render.
- **What a link will unlock:** real assignees on destinations, mentions that notify the linked account, sudo authorship on instances where Strait is admin, and attribution on H2's way back.
- **Left to whoever builds it:** the file format and any consent flow (GitLab asks a reassigned user to accept).

## Redaction

How one person's data gets purged from every destination, when they object (GDPR Art. 21 leading to Art. 17(1)(c)) or ask the organization directly. **The milestone doesn't ship the command**, but nothing in it may block one.

- **The request lives in the configuration:** the Actor id, and nothing else. _Amended by [ADR 0010](0010-running-strait.md): the request is made by a command and lives in the sync state, since a Git-tracked configuration would keep the requester's identity in its history._
- **The resolved origins live in the sync state.** When the request is made, Strait resolves it to the origins of every object that Actor authored, and keeps them ([input to ADR 0006](0006-sync-state.md)).
  - **Why resolved origins:** if the person later deletes their source account, their content becomes `ghost` and no longer matches the id. The resolved origins keep it covered.
  - **Why the Actor id is kept as well:** an objection covers what the person posts later too, and without a record of it the next sync would copy that content again. Keeping the id is the least Strait can store to honour the objection. It is an id, with no login and no text.
- **What a replica shows:**
  - **Issue:** the title becomes "Removed at the author's request", and the body becomes a stub. The issue keeps its number, so references from other issues still resolve.
  - **Comment:** a stub body.
  - **Release:** only its attribution is dropped. The release's content belongs to the project.
  - **Actor-typed fields on other objects** (assignees, `closed_by`, attribution): "a removed user". Strait finds them by Actor id, never by searching text.
- **A redaction removes the Actor from any account link**, so no other Actor still points at the person.
- **The stub is destination-side rendering.** The snapshot read from the source is unchanged, and redaction is applied when rendering.
- **The purge also covers:**
  - the base snapshots kept in the sync state (ADR 0004): the redacted object's base is dropped, and the redaction stands in for it;
  - the sync log: its entries for those objects lose their content.
- **The sync log records a redaction as a redaction**, not as degraded.
- **Limits, stated in the docs:**
  - **Quotes and mentions by others.** Text that other people wrote stays as they wrote it.
  - **Git commits.** Author names and emails are part of commit history, and changing them would rewrite every SHA after them.
  - **Edit history on replicas.** A stub doesn't erase earlier text, and no API token can delete that history.
    - **GitLab** keeps every description version on every tier, and anyone who can read the issue can read them through GraphQL. Only the web UI can hide one, on Premium or Ultimate, for a Planner, a Reporter or higher, and it is a soft delete. Comments keep no edit history.
    - **Forgejo** keeps the original body and every edit of issues and comments as content history, which anyone who can read them can see. Only the poster or a repository writer can clear an entry, in the web UI.
    - **Both** keep the old title in the timeline (a GitLab system note, a Forgejo `change_title` event).
    - The docs tell the organization to clear this history by hand where its forge allows it.
    - Sources read: GitLab `app/models/concerns/versioned_description.rb`, `ee/config/routes/issues.rb` and `ee/app/controllers/concerns/description_diff_actions.rb` at gitlab-org/gitlab `6a6cf775` (mirror gitlabhq/gitlabhq `d7b9a617`); Forgejo `routers/web/web.go`, `routers/web/repo/issue_content_history.go`, `models/issues/content_history.go` and `templates/swagger/v1_json.tmpl` at tag v17.0.2 (`eea4b005`).
  - **What forges already sent:** notifications, emails and feeds that went out before the redaction.

## Sync log purge (amends ADR 0002)

ADR 0002 allowed purging one person's sync log entries. The prototype showed that this can't be done reliably: Forgejo's API has no content history and no "edited by" field, a comment's `user` is its author and not its editor, and only title changes appear in the timeline with their actor (prototype, private).

- **Purge by object.** A request names objects (an issue, a comment, or every object of a repository). Strait drops the overwritten content of every correction on them, whoever wrote it. _Amended by [ADR 0015](0015-rejected-objects.md): it also deletes the objects' rejection records and their `rejected` and `cleared` entries._
- **Overwritten content is kept for less time than the rest:** 30 days by default, against 90 for a correction's metadata (when it happened, which object, the fingerprints). Both can be configured.
- **The actor of a correction** is recorded when the forge attributes the change, such as a title change in Forgejo's timeline. Nothing relies on it.

## GDPR Art. 14 notice

Strait publishes no notice on destinations, and writes nothing there beyond what it replicates. The organization running Strait is the controller. The docs give it a template notice to publish, and the signposting the docs already recommend can point to it. A notice generated by Strait would put words in the controller's mouth.

## Considered options

- **Account links in the milestone, for assignees and mentions.** Rejected: mapped mentions would ping people, which the legal research rules out. Replicas are locked, so destination assignees would mostly create duplicate notifications.
- **Sudo authorship where Strait is admin.** It needs instance admin on both forges, and on Forgejo a local account for every GitHub user. It becomes possible later through account links, on self-hosted instances only.
- **Placeholder users,** as GitLab's importer creates them. Only the importer can create them, and no public API offers them for continuous sync.
- **Inferring links** from emails or matching logins. Rejected for the policy and GDPR reasons above.
- **A profile link in the header.** Rejected: a renamed login can be claimed at once.
- **A Person entity, or pairwise links.** A graph of people is more than the record needs, and pairwise links raise transitivity questions in N-to-N.
- **Purging overwritten content by person.** Rejected: forges don't attribute edits.
- **Deleting a redacted object on replicas, or deleting it and recreating it as a stub**, which would leave no edit history. Rejected:
  - deleting an issue also destroys the native comments on it, and ADR 0002 says Strait never touches native objects;
  - Forgejo can't recreate an issue with its number, so references would break;
  - on GitLab it needs the Owner role.
  - _[ADR 0013](0013-source-deletions.md) makes the same choice for an issue deleted at the source: a stub, never a deletion._
- **A notice generated by Strait.** Rejected: the controller owns its notices.

## Horizon check

- **H2 (N-to-N, two-way):** kept open, **narrowed for redacted objects**.
  - The header is destination-side rendering with a marker, so the return path removes it, and the merge base keeps the raw source body.
  - **A stub never flows back to the source as an edit.** A change made to its stub is not propagated.
  - **Narrowed: redacted objects leave two-way merge.** Their base snapshot is dropped, so there is nothing to merge against, and a redacted object stays one-way for good. This is the price of honouring an objection, and it only affects objects someone asked to have removed.
  - Account links carry who did what on the way back. Defined as sets with at most one Actor per instance, they hold for N forges without transitivity.
- **H3 plugins:** kept open. The engine renders attribution, so a plugin connector gets it without writing anything. It only supplies dialect escaping, which the connector interface defines.
- **H3 ForgeFed:** kept open. A ForgeFed actor is an Actor on another instance, and an account link can include it.
- **H3 interconnection:** kept open. Links are scoped per deployment and keyed on Strait-assigned instance ids.
- **H3 point-in-time backups:** served. Attribution text keeps who wrote what, and when, after the source is gone, though its link to the source object then breaks.

## Not covered

- **The staleness bound, and how renames and ghostings are detected:** [ADR 0008](0008-change-detection.md).
- **Finding objects by Actor id, storing a redaction's resolved origins, and dropping base snapshots:** [ADR 0006](0006-sync-state.md).
- **The escaping a connector supplies:** [ADR 0011](0011-connector-protocol.md). _Decided in [ADR 0011](0011-connector-protocol.md): `compose`._
- **Whether to bootstrap with `POST /repos/migrate`:** [ADR 0009](0009-organization-lifecycle.md).
- **The account-link file, consent and sudo authorship:** whoever builds account links.
