---
status: accepted
---

# Rendering text on replicas: same meaning, never a wrong link

The canonical model keeps titles and bodies as the source wrote them (ADR 0004). Strait renders them for each destination when it writes. The rule: **every autolink on a replica matches an autolink on the source and points at the same object or its copy, and nothing on a replica may autolink to a wrong target.** The source connector finds reference spans in its own dialect, the engine resolves them through the sync state (ADR 0006), and the destination connector formats them and **neutralises** whatever else its forge would turn into a link or a command. Edits are spliced into the raw text at the parser's offsets; Strait never re-serialises Markdown. A target with a copy gets a native reference, and a target without one gets a link to the source. When a destination can't prove that it neutralises a syntax, the span is written as inline code and recorded as degraded.

## The rule

- **Autolink parity:** same targets, or their copies, and no new autolinks.
- **Nothing inside code is rewritten:** code spans, code blocks, and raw `<code>` and `<pre>` elements, which destinations leave alone too.
- **Raw HTML tags and their attributes are never rewritten, but the text between them is.** Destinations render and autolink text inside `<details>`, `<summary>` and similar blocks.
- **Splice, never re-serialise.** Text outside the spans stays byte for byte as the source wrote it.
- **Rendering happens at write time and is never stored**, spans included. Read before write compares the destination with the expected rendering (ADR 0005). Changing the rendering bumps the rendering version (ADR 0006).

## Who does what

- **The source connector** parses its dialect with a parser that tracks source positions, and reports spans: offsets plus a target. The target can be a (repository, number), a commit (repository, SHA), a URL to a forge object, a mention (login or team), or an attachment. It covers every form its forge autolinks. On GitHub that is `#N`, `GH-N`, `owner/repo#N`, `owner/repo@SHA`, `user@SHA`, bare SHAs, URLs, `@user` and `@org/team`.
- **The engine** resolves each target through the sync state: a number to its origin, through tombstones to successors (ADR 0004), then the origin to its copy on this destination. It decides between copied and not copied, and records render dependencies (ADR 0006).
- **The destination connector** formats each resolved span in its dialect, neutralises destination-only syntax in the rest, and escapes quick actions. It declares its technique for each syntax.
- **ADR 0004 rejected parsed text in the model.** Spans exist only during a render.

## References

- **Copied target: a native reference.** `#M` in the same repository; `group/project#M` (GitLab) or `owner/repo#M` (Forgejo) across repositories. The replica works natively, GitLab's "mentioned in" notes and Forgejo's cross-references included.
- **Target not copied** (a PR in the first milestone, out of scope, fail-closed): a link whose text is the source's `owner/repo#N` and whose target is the source URL, e.g. `[owner/repo#6](https://github.com/owner/repo/issues/6)`.
  - **Why not plain text:** it links on both destinations. Forgejo links `owner/repo#N` to its own path without checking that it exists. GitLab links it when a project with that path exists there, which is the case when the group mirrors the organization's name.
  - **Why link text is safe:** both leave it alone (GitLab ignores `a` ancestors in `lib/banzai/filter/references/reference_filter.rb` at v19.5.1; Forgejo runs only emoji processing under `a` in `modules/markup/html.go` at v17.0.2).
- **Target deleted at the source:** a native reference to its stub when it has one on this destination. When the sync state holds a "deleted" tombstone and no copy on this destination, plain text `owner/repo#N`, with no link: a link to the source would answer `404`. _Added by [ADR 0013](0013-source-deletions.md)._
- **No title, state or labels**, ever (ADR 0004). Neither destination fetches or unfurls a URL on another host. GitLab expands `#N+` and `#N+s` into the title, so a `+` after a reference is neutralised.
- **A number Strait has no record of** links to `…/issues/N`. GitHub redirects it to a PR; a number that never existed links to a 404. This is a documented approximation, cheaper than a source read per unknown number.
- **Commits:** SHAs stay as they are, because destinations take the source's object format (Git transport research note, private). `owner/repo@SHA` takes the destination path when the repository is copied, and the link form otherwise.
- **A target that appears later** re-renders its referrers through render dependencies (ADR 0006).

## URLs

- **Rewritten to the replica:** URLs to copied issues, releases, commits, and blob and tree paths. Git is identical, so paths map one to one. Backup and exit plan need replicas that still work once the source is gone.
- **Left as they are:** PR URLs in the first milestone, and every other URL.
- Forgejo displays a commit or compare URL on any host as `github.com/owner/repo@abc1234`. The target doesn't change, so it stays.

## Mentions

- **A mention becomes a link to the profile on the source forge:** `@login` links to the login's profile, and `@org/team` to the team's page, at the source forge instance's URLs. From GitHub, that is `[@login](https://github.com/login)` and `[@org/team](https://github.com/orgs/org/teams/team)`. A mention never pings anyone and never links a destination account that happens to share the login (ADR 0005).
- **Mentions that exist only on a destination** are neutralised: `@all` and `@group/subgroup` on GitLab, `@user@host` on Forgejo.

## Attachments

- **Links to an attachment are rewritten through the mapping** to its copy in the destination's upload store (ADR 0004).
- **When the download failed,** the link keeps the source URL and is recorded as degraded. The body still syncs.
- The attachment is a render dependency, so its referrers are rewritten once its copy exists.

## Relations whose other end isn't on the destination

- **Both ends copied:** the relation is written natively where the destination holds that kind. What happens to a kind a destination can't hold is still unspecified (destination rules). _Amended by [ADR 0014](0014-destination-rules.md): in the milestone no relation is written natively on either destination, and both ends show their line, as GitHub shows both; "Duplicate of" shows on the duplicate only._
- **One end not on the destination:** the end that is there shows the relation as a line in Strait's header block (ADR 0005), with the target in the link form above. For example, "Blocks [owner/repo#N](…)" on the `from` end, or the computed reverse, "Blocked by …", on the `to` end. No title (ADR 0004). _Amended by [ADR 0014](0014-destination-rules.md): the line goes on the header block's fourth line, relations._
- **This is the documented rendering, not a degradation,** as assignees are in ADR 0005.
- **Adding or removing such a relation rewrites the body** of the end that shows it, and adds a version to the replica's body history, as an assignment change does (ADR 0005).
- It is a render dependency, so it becomes native once the other end is copied.

## Neutralisation

- **Destination-only syntax** is anything a destination turns into a link or a mention that the source doesn't. These are the sources, pinned; the spec carries the full lists:
  - **GitLab:** `!N`, `GL-N`, `[issue:N]`, `[work_item:N]`, `$N`, `~label`, `%milestone`, `&N`, `[epic:N]`, `*iteration:`, `[vulnerability:N]`, `[feature_flag:N]`, `^alert#N`, `[wiki_page:]`, `[[Page]]`, `ns/project>`, `project#N`, `project@sha`, `sha...sha`, `#N+`, `@group/subgroup`, `@all`, and external-tracker `ABC-N` when one is configured.
  - **Forgejo:** `!N`, `owner/repo!N`, `[[…]]`, `@user@host`, `!user@host`, external-tracker `ABC-N` when one is configured, and `#N`, `owner/repo#N` and `owner/repo@sha` that GitHub didn't link.
- **Each destination connector declares a technique per syntax, and the conformance kit proves it** on a live instance: the result renders unlinked and reads the same. _Amended by [ADR 0011](0011-connector-protocol.md): proven in three layers (a read-only render endpoint, the kit's table of proven versions, an optional scratch namespace), never by writing to a destination; unproven syntax takes a fallback that works by construction._
  - GitLab: a backslash before the sigil works in bodies (comrak's escaped character spans cover `$ % # & @ ! ~ ^ :`). Escaping `[` doesn't help, so the `:` is escaped instead.
  - Forgejo: a backslash doesn't work, because goldmark drops it before references are matched. The technique is left to the kit to prove. _Amended by [ADR 0011](0011-connector-protocol.md): on 17.0.3 a backslash and an HTML entity fail; a joiner after the sigil, a fullwidth sigil, inline code and `#<!-- -->1` work. `#<!-- -->1` displays exactly as `#1`; it is never applied inside Strait's header block, never yields `<!-- strait:`, and is removed exactly on read back._
- **Fallback:** a span a destination can't prove neutralised is written as inline code, which both forges leave alone in bodies, with a fence longer than any backtick run inside it, padded with a space when the span starts or ends with a backtick. It is recorded as degraded.

## Titles

- **Same resolution as bodies.** Titles aren't Markdown, so the link form isn't available: a copied target gets a native reference, and anything else is neutralised.
- **GitLab** renders references in titles. `IssuableTitlePipeline` is `SingleLinePipeline` plus code spans (gitlabhq v19.5.1, `449ed287`). It covers users, issues, work items, external issues, MRs, snippets, commits and ranges, alerts, feature flags and wiki pages, but not labels or milestones.
  - No Markdown parser, so backslash escapes don't apply.
  - Code spans are converted before the reference filters run, and those filters skip `code`.
  - Mentions in titles notify (`attr_mentionable :title`), so mentions and `@all` in titles become inline code on GitLab.
- **Forgejo** links references in titles before it renders code spans (`RenderIssueTitle`, `modules/markup/html.go` at v17.0.2), so inline code may not stop them. If the kit can't prove inline code there, the fallback is to replace the sigil with a visibly different character that never links: `＃` (U+FF03), `！` (U+FF01), `＠` (U+FF20). It is recorded as degraded. _Amended by [ADR 0011](0011-connector-protocol.md): on 17.0.3 inline code does stop references in titles; the fullwidth sigil is Forgejo's title fallback on unproven versions. GitLab's stays inline code._
- **Text that links to a wrong issue is never kept.**

## Quick actions (GitLab)

- **A backslash before a leading `/`, outside code.** The prototype measured that it holds and renders identically. The conformance kit proves it. _Amended by [ADR 0011](0011-connector-protocol.md): on an unproven GitLab version, no line of copied text starts with `/`; such a line is written as inline code. Detection on the write response is the last line of defence, not proof._
- **A failed escape is detected on the write response:** `commands_changes` in a note's create response, or for any object a returned text that differs from what was sent, since GitLab strips the lines it ran. It can't be detected later.
- **On a failed escape, Strait halts first.** The repository goes to `halted` on that destination (ADR 0006), because `/move` and `/clone` can't be undone, and the failure is logged.
- **Then one restore:** the object's body, with the offending line written as inline code so the command can't run again, and its state. Resending the same escape would run the command again.

## Strait's header block

Attribution follows ADR 0005: the header, its marker, and re-rendering from current source state. The origin marker (ADR 0006) sits in the same block. Relations whose other end is missing add a line to it (above). _Amended by [ADR 0014](0014-destination-rules.md): the header block has four lines (attribution; assignees, `closed_by` and `closed_at`; fields; relations), and is one of Strait's blocks, with the reactions footer and the collapse around a minimized comment._

## Considered options

- **Re-serialising from a syntax tree:** it rewrites people's text in ways that show in every edit history, and needs a serialiser per dialect.
- **The engine parsing every dialect:** plugins couldn't bring their own.
- **Plain fully qualified text for targets not copied:** it links to a wrong target on both destinations.
- **Leaving URLs pointing at the source:** it breaks the exit plan.
- **Copying titles verbatim:** on Forgejo, `Fix #12` points at a wrong issue whenever the number map has shifted.
- **A source read for every unknown number:** a request per number to avoid a link to a 404.
- **Fixing each forge's neutralisation technique in this ADR:** untested. The conformance kit decides, and the inline-code fallback covers what it can't prove.

## Horizon check

- **H2 (N-to-N, two-way):** kept open, **on one requirement: the return path must un-render.**
  - It removes the header block and its markers (ADR 0005, ADR 0006). _Amended by [ADR 0014](0014-destination-rules.md): it removes every Strait block, the reactions footer and the collapse included, found by position against the expected rendering, never by searching the text; a fenced collapse is restored from the base snapshot._
  - It turns native references back into source references through the mapping, and unwraps the links for targets not copied and for mentions.
  - It removes escapes and neutralisation.
  - Where the inverse is ambiguous (inline code, fullwidth sigils, a backslash the author typed), it compares with the base snapshot that two-way objects have (ADR 0006). A degraded span is restored from that base.
- **H3 plugins:** kept open. Dialect knowledge sits in connectors, so a plugin brings its own parser and formatter, and the protocol carries spans and formatting ([ADR 0011](0011-connector-protocol.md)).
- **H3 interconnection:** kept open. The rule is per destination, so it holds for N of them.
- **H3 ForgeFed:** kept open. A ForgeFed reference is an origin on another instance.
- **H3 point-in-time backups:** served, with a stated limit. References between copied objects point at the replica and keep working after the source is gone; links to targets not copied point at the source and break with it.

## Not covered

- **Relation kinds and fields a destination can't hold:** still unspecified (destination rules). _Decided in [ADR 0014](0014-destination-rules.md)._
- **The complete syntax lists and each destination's techniques:** the spec and the conformance kit.
- **How spans, formatting and technique declarations cross the protocol:** [ADR 0011](0011-connector-protocol.md). _Decided in [ADR 0011](0011-connector-protocol.md): `parse`, `compose`, `url_of`, and techniques declared in the probe._
- **The budget for re-renders:** [ADR 0008](0008-change-detection.md).
