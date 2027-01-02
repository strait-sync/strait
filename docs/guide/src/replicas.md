# What a replica holds

A replica is a repository Strait created on a destination from a GitHub repository and keeps in step with it. This page describes a replica on Forgejo; [On GitLab](#on-gitlab) says what differs there. It is created under the source repository's name, or the path [below](#paths) when Forgejo refuses that name, at the visibility [below](#visibility), and holds:

- **Branches and tags**, as on GitHub, through Git, in the source's object format, SHA-1 or SHA-256, never converted: commit ids are GitHub's. Strait also pushes refs of its own under `refs/strait/`: `refs/strait/replica`, the marker that tells it this repository is its replica, and the kept tips below.
- **Git LFS objects**, on Forgejo's LFS server, uploaded before the branches and tags that need them, within [the LFS allowance](#git-lfs).
- **Issues and their comments.** Strait creates issues in the order of their GitHub numbers. Forgejo numbers them itself, so a number differs from GitHub's where a pull request took a number there.
- **Labels and milestones**, set on each issue natively.
- **The attachments of issues and comments**, the images, videos and files in their texts, as [below](#attachments).
- **Published releases and their assets**, as [below](#releases).
- **Relations between issues**, sub-issues and blockers among them, as [text in each issue's header](#relations-between-issues).
- **The repository's description, topics and default branch**, and whether it is archived, as [below](#following-the-source-repository).

It doesn't hold pull requests or the wiki in the preview: see [the limits](limits.md#what-isnt-copied-yet).

## The settings Strait sets

Unless a destination's [`protections`](configuration.md#destinations) switch one off:

- **Signposting:** the replica's website field holds the GitHub repository's URL.
- **Features off:** the replica's Actions, packages, wiki and pull requests are off, so it doesn't run the source's workflows or take contributions.
- **Locked issues:** every copied issue is locked, with the reason "Replica: comment on the source". Discussion happens on GitHub.

Strait sets these when it creates the replica, and the website field again when the source is renamed. It doesn't check them otherwise in the preview. Someone with Admin on a replica can turn Actions back on, and the replica then runs the source's workflows on Strait's next push. Keep Admin on replicas to Strait's account.

## Paths

A replica takes its source repository's name when Forgejo accepts it. Forgejo refuses a name that ends in `.git`, `.wiki`, `.rss` or `.atom`, in any case, one with characters other than ASCII letters, digits, `-`, `_` and `.`, and one over 100 characters. For those, Strait derives a path:

- the dot before such an ending becomes a dash: `docs.wiki` is `docs-wiki`, `feed.rss` is `feed-rss`, `x.git` is `x-git`;
- each run of other characters becomes one dash;
- a name over 100 characters is cut to 100.

A derived path is reported as `degraded` in the sync log, once. It never takes the name of another repository of the source, selected or not, compared without case: with a `tools-git` on GitHub, `tools.git` isn't provisioned. Nor is a repository whose path is taken on Forgejo, by a native repository or another replica: Strait never takes over a repository it didn't create. Neither is [provisioned](#repositories-forgejo-cant-host). For those, and to choose any other name, set the replica's path with [`paths`](configuration.md#destinations):

```toml
[syncs.acme]
source = { credential = "github-acme", org = "acme" }

[syncs.acme.destinations.forgejo]
credential = "forgejo"
org = "acme-replicas"
paths = { "acme/tools.git" = "tools", "id:123456" = "widgets-replica" }
```

A key names the repository on GitHub by its full name, case ignored, or by `id:` and its numeric id, which survives a rename. An override always wins: a replica already at another path is renamed to it.

Strait chooses a path once, when it provisions the replica, and again only when the source is renamed. A later release of Strait that derives paths differently doesn't move your replicas.

**A rename on GitHub is followed** on the next cycle: Strait renames the replica, by its id, to the new name, or to the path derived from it, and points its website field to the new URL. The end of the run counts it as `renamed`. Forgejo keeps a redirect from the old path for its web pages, its API and Git over HTTP, so those links and remotes keep working until another repository is created at the old path or renamed to it, which ends the redirect. **Remotes over SSH break**: point them to the new path. When the new path is taken on Forgejo, or Forgejo refuses it, the replica keeps its old one, `path` is reported as `degraded` once, and Strait goes on copying it; an override names another path.

Issues, comments and releases copied before a rename are then written again with the new GitHub URL in their header, and so is every reference to them from another replica, [once nothing else waits](#references-mentions-and-links). GitHub redirects the old URL meanwhile.

**Don't rename a replica on the destination**: name its path in `paths` instead. Strait does go on with one that was renamed there. It knows a replica by its id, and looks where it is before it pushes to it or creates anything in it: branches, tags, issues, comments, attachments, labels, milestones and releases go to the replica, and not to another repository created at its old path. The new name stays until the source is renamed, unless `paths` names another. Only a rename made while a sync is writing to the replica can be missed, until the next sync: don't create another repository at the old path meanwhile.

## Repositories Forgejo can't host

A repository Forgejo can't host isn't provisioned there, and the end of a run counts it as `not_provisioned`. Its log line names the reason, `path_colliding` or `path_taken` for [a path](#paths), `namespace_full` for a full namespace and `no_lfs_server` for [LFS objects](#git-lfs) it can't take, and `since`: when Strait first saw it, which a restart keeps. Strait checks again every cycle, and provisions the repository once the reason is gone, such as once you set its path.

- **Object format.** Strait counts on Forgejo creating SHA-256 repositories, as it does with Git 2.42 or later. On one that can't, creating a SHA-256 replica fails, and the run counts a failure each cycle.
- **Size.** Forgejo states no repository size limit, so Strait checks none there.
- **A full namespace.** A Forgejo instance can cap how many repositories a user or an organization holds, and Codeberg caps each at 100. A new repository Forgejo refuses for that isn't provisioned, and Strait tries no other create there until the next cycle. Free a slot or have the cap raised, and the next cycle provisions what waited. Forgejo 17.0 doesn't say that the namespace is full: it answers an error of its own, a `500`. Strait then asks it one more thing, and takes the namespace for full if Forgejo answers. That is the probable cause, and the log says "probably": if the namespace has room, look for the cause in Forgejo's own log. Meanwhile the repositories that failed so take turns after the others, so they don't keep them out.
- **No LFS server.** A Forgejo whose administrator turned its LFS server off, `LFS_START_SERVER = false`, can't hold LFS objects. A repository whose branches and tags reach some isn't provisioned there, `no_lfs_server`, unless the destination has [`lfs = false`](#git-lfs). Strait reads it from Forgejo's settings every cycle: once the server runs, the repository is provisioned.
- **A push too big for one go.** A push Forgejo refuses with Git's `pack exceeds maximum allowed size`, as one whose administrator set Git's `receive.maxInputSize` does, goes again in chunks: each branch's commits in turn, in a smaller step after each refusal. A single commit too big for it can't be cut: its branch stays at the commit before, counted in `refs_refused`, and is tried again next cycle. A chunk never takes a branch back from the commit the replica held, and a branch isn't cut while Forgejo refuses to keep the commit a source force push replaced on it ([`keep_rewritten_tips`](configuration.md)): either way the branch stays, refused, until the next cycle. Neither holds for a branch [someone moved on the replica](#edits-on-a-replica).

## What Forgejo refuses

**An issue, comment, label, milestone or release Forgejo refuses,** or GitLab, is set aside, and Strait goes on with the others. It is *rejected*: Strait doesn't send it again every cycle, since it would be refused the same way. It tries again when something the refusal depended on changes:

- the object itself, on GitHub;
- Strait's version;
- Forgejo's version, or what Strait's account may do there;
- the destination's section of the configuration;
- or when you ask, with [`strait retry`](running.md#after-fixing-a-refusal).

**An object that makes the destination fail is set aside too.** When it answers a write with an error of its own, a `500`, Strait asks it one more thing right away. If it answers, the object is probably what it can't take: Strait sets it aside, doesn't slow down for the other objects and replicas there, and tries it again every [`rejected_retry_interval`](configuration.md), a day by default, or when one of the above changes. On a Forgejo that uses PostgreSQL, a milestone's title, a label's name or a label's description over 255 characters is such an object; with SQLite, Forgejo keeps them whole. An object that makes the destination fail in another way three times in a row, while it answers everything else, is treated the same.

If the destination answers nothing more, or has failed on several writes in a row and taken none, it is the one in trouble: Strait sets no other object aside and [waits before it asks again](running.md#when-a-forge-is-down).

Meanwhile:

- **A rejected change** leaves the copy as it was before it.
- **A rejected new issue** gets a stub in its place, titled "Not available on this replica", closed and locked, so that the issues after it keep their numbers. Its comments wait. Once Forgejo takes the issue, it is written over the stub, at the same number. If Forgejo refuses the stub as well, the numbers after it shift. On GitLab with Owner there is no stub: the number stays free, and the issue takes it once GitLab takes the issue.
- **A rejected label or milestone** is left off the issues that use it.
- **A rejected new release** isn't on the replica, nor are its assets.
- **A rejected [deletion](#when-something-else-is-deleted)** leaves the copy where it is.
- **Rejected settings** of a new replica, such as its website field, keep the replica empty: [its protections](#the-settings-strait-sets) come before anything of its source.
- **A rejected description, topics or default branch** stays as it was on the replica, and everything else is copied.

**When the replica itself takes no writes,** none of its objects is rejected: someone archived it on Forgejo, or Strait's account lost its rights there. The run counts one failure and the writes wait. On the next cycle Strait unarchives a replica whose source isn't archived; lost rights are yours to give back.

Each rejection is one warning in the log, one more in the `rejected` count, and a `rejected` entry in the sync log with what kind of refusal it was, never Forgejo's words nor the object's text. A `cleared` entry follows once the object is written or you ask for a retry.

**A branch or tag a protection refuses,** or any other hook of the Forgejo repository, is counted in `refs_refused` and named in the log. Strait pushes it again when it changes on GitHub, when the destination's section of the configuration changes, on `strait retry`, and every `rejected_retry_interval`, each time in a push of its own, so that the other branches and tags land. A refusal of any other kind is tried again next cycle.

## Git LFS

A file Git LFS tracks is a small pointer file in Git, and its content, the LFS object, sits on the forge's LFS server. Strait downloads each object once, into its cache, with `git-lfs`, and uploads it to Forgejo's LFS server before it pushes any branch or tag that needs it. A branch or a tag never reaches a replica as pointers alone: a ref whose objects Strait can't copy waits, and everything else goes on.

**GitHub bills LFS downloads** to the namespace that owns the repository, whoever downloads them, and your developers' clones draw on the same monthly quota. On GitHub Free, going over without a payment method turns LFS off for the whole namespace until the next month. So Strait downloads at most an **LFS allowance** per source namespace and calendar month, in UTC: 5 GiB by default, [`lfs_allowance`](configuration.md#syncs) to change it. It counts each download from the sizes the pointer files state, before downloading, and keeps the count in its data directory. The count is the namespace's, by its GitHub id, so a rename doesn't reset it: two syncs of one namespace share it, each held to its own `lfs_allowance`. It counts its own downloads only: it doesn't read what GitHub billed this month, so leave room in the allowance for your developers.

Each branch and tag is charged for the objects its history reaches that the cache doesn't hold yet. Once the cache holds a repository's objects, a push is charged for its new commits' objects alone. The default branch comes first, then the others by name.

- **When the allowance is spent,** a branch or tag whose objects don't fit what is left waits for the next month, and so do the releases on its tags. Every other ref, the other releases, and the issues, comments, labels and milestones, keep syncing. The end of the run counts the replica in `lfs_waiting`, every cycle until the ref lands, and its log line says which repository. Of a ref that waits, Strait still downloads as much of its history as fits, oldest commits first, so a branch whose objects take more than a whole month's allowance lands over several months; its log line says so. A commit that alone brings more than a whole month's allowance can't land that way: its branch waits until you raise `lfs_allowance`, which its log line asks for. A replica that is still being provisioned keeps the visibility it was created with, private unless [`protections.create_private`](configuration.md#destinations) is off, and stays `provisioning` until those refs land: it is widened last, as [below](#visibility).
- **An object GitHub can't serve,** such as a pointer someone committed without uploading its object, keeps its ref waiting too, counted in `lfs_missing` and logged every cycle. Strait doesn't charge what it couldn't download: within the same cycle, that part of the allowance goes to the refs that don't need the object. An object Forgejo didn't take, such as while its LFS server is down, keeps its ref waiting the same way, and the refs that need no new object still go.
- **A lost cache** is fetched again from GitHub, and every LFS object of its replicas is downloaded again: those downloads count against the allowance like any other. What this month's allowance doesn't take comes down later, when a branch or tag that reaches it moves or a new replica needs it; the replicas hold it already. Keep the data directory, cache included.
- **`lfs_downloaded`** at the end of the run says how many bytes Strait downloaded.

With **`lfs = false`** on a destination, Strait copies no LFS object: the replica holds the pointer files as plain files, so a clone of it gets pointers rather than content, and Strait logs `lfs` as `degraded` for it, once, as it creates it. Strait turns LFS off on such a replica where the destination has a switch for it; Forgejo has none, its LFS server being the instance's. Strait downloads nothing for it, so it draws on no allowance. The value is fixed when Strait creates a replica: changing it later changes what new replicas get, not the existing ones. A replica Strait 0.0.3 or an earlier preview created holds its pointers as plain files, as with `lfs = false`, and keeps them so: Strait logs `lfs` as `degraded` for it, once, the first time this release syncs it.

## Releases

Strait copies each published release once the replica holds its tag: its name, or the tag's where it has none, [cut as an issue's title is](#how-a-copy-reads) where the destination keeps none that long, its text behind the [header block](#how-a-copy-reads), whether it is a pre-release, and its assets. A release whose tag waits, such as for [LFS objects](#git-lfs), or was [refused](#what-forgejo-refuses), waits with it, and so does a change to one already copied, its assets included.

- **Drafts aren't copied,** and Strait never creates one on a replica.
- **A release turned back into a draft goes from the replica,** with its assets, and its tag stays. GitHub shows a draft only to a token that can push, and [Strait's](credentials.md#a-github-organization) can only read: to it the release is gone, as if [deleted](#when-something-else-is-deleted). Published again, it gets a new copy.
- **One release a tag.** When a release is [deleted](#when-something-else-is-deleted) on GitHub and another is made on the same tag, Strait removes the copy of the first, then makes the new one's. If the destination refuses to remove it, the new one waits, without counting as refused.
- **Dates.** Forgejo dates a release by its tag and takes no other date. The header has the day it was published on GitHub.
- **The latest release** is the one Forgejo finds newest, pre-releases aside, whichever GitHub shows as such. Where the two differ, the sync log holds a `degraded` entry.
- **Assets** keep their file names, so `/releases/download/<tag>/<name>` leads to the same file on both. The label one has on GitHub is in the release's header: `Assets: app-linux.tar.gz (Linux build)`. One removed or replaced on GitHub is removed or replaced on the replica too.
- **An asset the destination can't take is left out,** and the release is copied without it: one over the size Forgejo takes, or of a type it refuses. So is one Strait can't download three times in a row, or whose bytes aren't those GitHub says it holds. Each is a `degraded` entry in the sync log and one more in the `assets_degraded` count, and Strait tries it again when it would [a rejected object](#what-forgejo-refuses).

Strait downloads an asset once per destination, into a temporary file beside its Git cache, checks its size and its digest, and uploads it. Leave room there for your largest asset. These downloads don't count against the LFS allowance.

## Attachments

An image or a file dropped into an issue or a comment on GitHub is an *attachment*: GitHub stores it, and the text links to it. Strait copies each to the destination and makes the link lead to the copy, so a replica shows its images without GitHub. On Forgejo, an attachment is in the list of the issue or comment whose text holds it.

- **On Forgejo, a new issue or comment first links to GitHub.** Forgejo takes an attachment only for an issue or a comment that exists: Strait writes the text, uploads the attachments, then writes the text again with their links there, [once every change on GitHub is written](#references-mentions-and-links).
- **An image in raw HTML isn't copied.** Strait never changes HTML in a text, so `<img src="https://github.com/user-attachments/…">` keeps leading to GitHub, where an image of a private repository shows only to someone signed in who can see it. GitHub's editor writes such a tag, with the image's width and height, for many images pasted into it. A Markdown image, `![](…)`, a link and a URL on its own are copied.
- **An attachment the destination can't take, or Strait can't download, keeps its link to GitHub,** and the issue or comment is copied all the same. Such are a file over the size Forgejo takes, one of a type it refuses, any file where the instance has attachments turned off, and one GitHub's storage no longer serves. Each is a `degraded` entry in the sync log and one more in the `attachments_degraded` count, and Strait tries it again when it would [a rejected object](#what-forgejo-refuses). One it couldn't download is also tried again when the text that holds it changes, or when another text holds it.
- **A private repository's files aren't copied, only its images and videos.** GitHub gives a token no access to an attachment of a private repository, and lets Strait download only what it shows in the text itself. Any other file, such as a PDF, a log or a ZIP archive, and an image that a text links to without showing it, keeps its link to GitHub, as above. A public repository's files are copied like its images.
- **One that only a release's text holds isn't copied,** and keeps its link to GitHub.
- **One taken out of a text goes from the replica** once no text there links to it any more ([When something else is deleted](#when-something-else-is-deleted)). One you delete by hand on a replica isn't uploaded again.

Strait downloads an attachment as it does an [asset](#releases), into a temporary file beside its Git cache, once per destination, and on Forgejo once for each issue or comment that holds it. GitHub's storage gets no token.

## Following the source repository

- **Archiving.** A repository archived on GitHub is archived on its replica, once Strait has written what it still owed it. One unarchived on GitHub is unarchived first, then copied as before. Forgejo refuses pushes and issue writes on an archived repository, so a write Strait still owes an archived replica unarchives it, writes, and archives it again, once for the whole batch of that repository's writes. If Strait stops in between, the next cycle archives it again first. When Forgejo refuses to archive the replica, the run counts one failure and Strait goes on copying to it, unarchived: it archives it once its daily check finds its rights there changed, or after [`strait retry`](running.md#after-fixing-a-refusal). The end of a run counts these as `archived` and `unarchived`.
- **Default branch.** A new default branch on GitHub is pushed first, then made the replica's default.
- **Description and topics** are copied when they change. Forgejo takes a topic of at most 35 characters, starting with a letter or a digit, then letters, digits, `-` and `.`, and at most 25 of them. Strait writes the topics Forgejo takes, and reports `topics` as `degraded`, once per change, when it had to leave one out. A description over 2,048 characters is cut, and reported the same way. GitHub's homepage field isn't copied: the website field holds signposting.

## Visibility

A replica takes its source repository's visibility, as far as its destination's [`ceiling`](configuration.md#destinations) allows. A public GitHub repository is public on Forgejo; an internal or private one is private, since Forgejo has nothing in between. The ceiling is `"private"` unless you set it, so by default every replica is private, and the end of a run counts those it holds below their source as `capped`. Strait never opens a replica past its ceiling.

**A replica opens last.** Strait creates it private and makes it public only once its branches, tags, labels, milestones, issues, comments and releases are all copied, so nobody sees a half-built replica. While a branch or tag can't be copied, the replica stays private and everything else goes on: one that would take the replica past the destination's size limit (`refs_behind` at the end of the run), one [too big to push](#repositories-forgejo-cant-host) or refused because of its name (`refs_refused`), or one that waits for [LFS objects](#git-lfs). The log says each cycle that the replica stays in provisioning until its refs land. Raise the limit, or take the commit that is too big out of the branch on GitHub, and the next cycle opens the replica. A branch or tag [a protection refuses](#what-forgejo-refuses) doesn't hold it back. With [`protections.create_private`](configuration.md#destinations) off, the default on Codeberg, a replica is created at its final visibility instead; its website field points to the source before any of the source's content is pushed. Strait's marker ref, which holds no content of the source's, is pushed first either way.

**A source that goes private is followed first.** On the next cycle, before it reads anything or writes anything else, Strait makes the replica private. An archived replica is unarchived, made private and archived again, since Forgejo changes nothing else on an archived repository; when Strait can't archive it again, it writes nothing else to the replica and archives it again on a later cycle. When Forgejo fails to answer, such as with a `503`, the replica stays as it was for now: Strait writes nothing else to it and tries again on the next cycle. A replica Strait has lost access to is made private once it can read it again. When Forgejo refuses, the repository is **halted**: its replica is now more open than its source, Strait writes nothing more to it, and the sync log holds a `halted` entry that says which replica it is. Make the replica private yourself: Strait doesn't ask Forgejo again, unless the source is made public and then private once more. Strait doesn't resume a halted repository by itself, and a command that does comes later ([#50](https://github.com/strait-sync/strait/issues/50)).

**An instance that keeps repositories private,** such as a Forgejo with `FORCE_PRIVATE` set, keeps every replica private whatever Strait asks. Strait notices it the first time, writes one `capability` entry to the sync log for the instance, and doesn't ask again until Forgejo answers its checks differently, after an upgrade say, or you run [`strait retry`](running.md#after-fixing-a-refusal); those replicas count as `capped`.

## Leaving the selection

A destination copies the repositories its [selection](configuration.md#selection) takes. When a repository leaves it, because the repository changed or the rules did, its replica is **stopped**: Strait no longer reads that repository's source for this destination, and keeps the replica and what it knows about it as they are. The one thing it still writes to a stopped replica is a narrowing: a source that goes private is made private on its replica first, as above, stopped or not, even when going private is what took it out of the selection. A replica made private on its way out waits for you to keep it or delete it, with `strait replica keep` or `strait replica delete` ([Running Strait](running.md#deciding-on-a-replica)). Strait deletes nothing by itself.

When the repository matches the selection again, its replica resumes: Strait sets its settings again, reads what the source did meanwhile and copies it. Removing a destination or a whole sync from the file stops its replicas the same way, and putting it back resumes them ([Stopping a sync](stopping.md)).

With [`auto_join`](configuration.md#destinations) off, a repository that appears in the source after the destination's first cycle isn't copied, even when the selection matches it: the end of each run counts it as `waiting`, until you turn `auto_join` on.

## When the source repository goes

A repository deleted on GitHub, or transferred to another organization or account, no longer shows in the source's sweep. Strait then reads it where it was: a transferred repository answers at its new place, through GitHub's redirect, and a deleted one answers "not found" while the organization or account still reads. Either makes its replicas **orphaned** on that cycle, and the end of the run counts them as `orphaned`. When Strait can read neither the repository nor its organization or account, or GitHub refuses the credential outright, as an organization's single sign-on does, it leaves the replicas as they are and checks again on the next cycle. GitHub answers alike for a repository it deleted and one your credential can no longer see, so a private repository your credential lost access to reads as deleted.

An orphaned replica is kept as it is: Strait writes nothing more to it, except

- **signposting**: after a transfer, its website field, or its issue tracker link on GitLab, points to the repository's new address. After a deletion it keeps the old address, which no longer leads anywhere;
- **an archive**, with [`archive_orphaned`](configuration.md#destinations) on: the replica is archived on the cycle it goes orphaned.

**The same repository coming back within 90 days recovers its replica by itself.** GitHub restores a deleted repository within 90 days with its id, and a repository transferred back keeps its id too: Strait recognises it by that id, under whatever name it comes back, and the end of the run counts it as `recovered`. Its signposting points to the source again, an archived replica is unarchived, and Strait copies what changed meanwhile from where it stopped reading.

A new repository created under the old name has another id: it is a new repository, provisioned like any other, and the old replica stays orphaned. Until you decide on the old one, the new one would take its path on Forgejo, so it isn't provisioned; and both answer to the name, so a command that names it lists both, and `id:<n>` names each.

**After 90 days**, Strait makes the orphaned replica private and records the visibility its source last had, which `strait replica keep` and `strait replica delete` print, so you can restore it by hand. The end of the run counts it as `narrowed`; when Forgejo refuses, the run counts a failure, and Strait tries again on each cycle. A repository that comes back after 90 days no longer recovers its replica. The replica waits for you to decide, with one of two commands ([Running Strait](running.md#deciding-on-a-replica)):

- `strait replica keep` keeps it as it is: it is stopped, and Strait doesn't make it public again. Strait asks nothing more about it: to delete it later, delete it on Forgejo yourself;
- `strait replica delete` deletes it on Forgejo, with everything it holds, and forgets what Strait knew about it.

Both also work before the 90 days are up. **Keeping the replica of a deleted repository is your choice and your responsibility.** It keeps text people wrote on GitHub, and deleted there, readable to whoever can read the replica: making it private narrows who that is, and deletes nothing.

## On GitLab

A replica on GitLab is a project in the destination group. It holds the source's branches, tags, Git LFS objects, description, topics and default branch, and follows its archiving, its renames and its visibility as on Forgejo. It holds the source's issues, comments and releases too, written [as below](#how-a-copy-reads), with their labels, milestones, attachments and assets. What differs:

- **Issue numbers and dates.** Where Strait's account is Owner, an issue keeps its GitHub number and the date it was opened, and a comment keeps its date. A number a pull request took on GitHub stays free, and so does that of an issue GitLab [refuses](#what-forgejo-refuses): it gets no stub, and takes its number once GitLab takes it. If Strait's account is no longer Owner by then, the issue waits until it is again, rather than take another number. When someone opened an issue of their own on the replica and it holds the number, the copy takes the next free one, and a warning in the log names both. With another role, GitLab numbers the issues itself, as Forgejo does, and dates each copy the day it is made: the header has the source's date.
- **Issues are locked,** so that only the project's members can comment. GitLab reopens no locked issue: to reopen a copy, Strait unlocks it, reopens it and locks it again, and its history shows both.

- **Labels and milestones belong to the project,** never to its group. Strait takes no label or milestone of the group's for its copy, nor of a group above it.
- **A label with `::` in its name isn't scoped.** On its paid plans, GitLab lets an issue hold only one label of a scope, and `priority::high` would be one of the scope `priority`. On every plan, Strait writes a zero-width space between the two colons, so the label looks the same and an issue keeps all of its labels. Filtering by `priority::high` on the replica therefore finds nothing: pick the label from GitLab's list instead. The sync log holds a `degraded` entry for each such label.
- **A label's name or a milestone's title already taken is refused.** GitLab refuses a project a new label or a milestone named as one its group has, or a group above it. Strait's copy is [rejected](#what-forgejo-refuses), and the issues that use it go without the label, or name the milestone in their header. Rename or delete the group's, then run `strait retry`: the next sync gives the project its own, and those issues take it [once every change on GitHub is written](#references-mentions-and-links), in a later cycle if there is no time left.
- **A milestone's number and dates aren't kept.** GitLab numbers and dates a milestone itself, and shows no closing date. Its title, description, due date and whether it is closed are as on GitHub.
- **Before GitLab 19.8, a closed milestone takes no more issues.** Those versions don't put an issue in a milestone that is closed. There, Strait creates a milestone open, puts its issues in it, then closes it: during a long first copy, a milestone closed on GitHub shows as open until the issues are copied. An issue that joins the milestone after that is in no milestone on the replica, and its header names it, `Milestone: v1.0`. The same goes for an issue someone takes out of a closed milestone on the replica. Reopen the milestone on GitHub, or upgrade GitLab to 19.8, and they are put in it. The sync log holds one `capability` entry for this per GitLab instance, `issue.closed_milestone`.
- **A release has its date,** the day it was published on GitHub. GitLab has no pre-releases: the header says `Pre-release`.
- **An asset is two things on GitLab:** a file among the project's uploads, and a link to it in the release. The link is named by the asset's label, or by its file name where it has none or another link has that name. An asset over 100 MiB is [left out](#releases), since GitLab's uploads stop there.
- **A token can't download an asset from a private replica.** GitLab serves an upload of a private project only to a person signed in who can see the project. A script that fetches assets with a token needs GitHub, or a replica open to all.
- **Assets on an older GitLab.** Before 17.1, GitLab gives an upload no address that outlasts a rename: the release links to each asset on GitHub instead, and Strait uploads them once GitLab is upgraded. Before 17.2, a file stays among the project's uploads, where Strait can't delete it, when its asset is removed or replaced, its release is deleted, or no text holds the attachment any more: anyone who may see the project and has the address can still download it. On 17.2 itself, when GitLab takes a file and then fails to list it, Strait uploads the file again with the asset, and the first one stays among the uploads, with no link to it.
- **Deleting a release by hand leaves its files.** GitLab removes the release and its links, and keeps the uploads they led to: anyone who may see the project and has the address can still download them. Delete them as well, with [GitLab's uploads API](https://docs.gitlab.com/api/project_markdown_uploads/), which needs Maintainer and GitLab 17.2 or later.
- **An attachment is a file among the project's uploads,** one for all the texts that hold it, and is there before them: a new issue or comment links to it at once. The link goes by the project's id, so it outlasts a rename. Like an asset's, it opens on a private replica only for a person signed in, and a file over 100 MiB is left out. Before GitLab 17.1, attachments aren't copied: each link keeps leading to GitHub, the sync log says so once for the whole instance, and Strait uploads them once GitLab is upgraded. On 17.2, one GitLab takes and then fails to list is uploaded twice, as an asset is.
- **Features off.** Its CI/CD, Pages, packages, container registry, wiki and merge requests are off from the moment it is created. A person who is Maintainer of the group can turn CI/CD back on, and the replica then runs the source's pipelines on Strait's next push: keep Maintainer and Owner to Strait's account, and give people Reporter at most. So is forking, unless [`protections.forking_off`](configuration.md#destinations) is off, so that nobody opens a merge request from a fork.
- **The default branch is protected,** as GitLab protects one, so that nobody below Maintainer pushes to it. Strait opens that protection to force pushes, so that a branch rewritten on GitHub is rewritten on the replica, and moves it when the default branch changes. With [`protections.branch_protection`](configuration.md#destinations) off, Strait doesn't touch GitLab's own protection, which refuses a force push: a default branch rewritten on GitHub then stays behind, counted in `refs_refused`.
- **Signposting is the issue tracker link.** A GitLab project has no website field. Strait sets the project's *Custom issue tracker* integration to the source's issues, so the project's menu links there.
- **Paths.** GitLab takes ASCII letters and digits with one `-`, `_` or `.` between two of them. For any other name, each run of other characters becomes one, those at either end are dropped, a `.git` or `.atom` ending becomes `-git` or `-atom`, and a word GitLab reserves gets `-repo`: `.github` becomes `github`, `a..b` becomes `a.b`, and `blob` becomes `blob-repo`.
- **Visibility.** GitLab has an internal visibility, open to anyone signed in to the instance. A public GitHub repository takes it under a ceiling of `"internal"`. An internal one is private there, as on Forgejo. A project is never more open than its group: where the group or the instance refuses to open a replica, it stays as it was, and counts as `capped`.
- **Object format.** A SHA-256 repository isn't provisioned, `object_format`: GitLab doesn't say whether it can hold one.
- **Size.** On GitLab.com's Free plan, a repository of over 10 GiB, Git LFS objects included, isn't provisioned, `size`. Strait knows a group's plan only where its account is Owner; on another plan, with another role and on a self-managed GitLab, it knows no limit and checks none. GitLab.com takes 5 GiB in one push: a bigger one goes in chunks, as [on Forgejo](#repositories-forgejo-cant-host).
- **Archiving** takes Owner, as does opening a replica beyond private and deleting it. What a Maintainer's replicas go without is under [Credentials](credentials.md#a-gitlab-group).
- **Git LFS** follows the group's own LFS setting: with it off, a repository with LFS objects isn't provisioned, `no_lfs_server`, unless the destination has `lfs = false`.
- **Description and topics.** A description is cut at 2,000 characters. A topic of over 255 characters is left out.
- **Deleting** a replica with `strait replica delete` marks the project for deletion. GitLab keeps it for a while before it is gone, and Strait treats it as gone at once.

**On GitLab.com, a first sync of a large organization takes days.** GitLab.com takes 200 new projects a day from one account, then tells Strait how long to wait, up to a day. Strait waits before it sends that account's destinations anything else, and goes on with the other destinations meanwhile.

### When GitLab runs a command

GitLab runs a line of a text that starts with `/`, such as `/close` or `/move`, as a command, and takes the line out. Strait writes such lines as code so that it doesn't. If GitLab runs one all the same, Strait can't undo what it did, and stops there: the repository is **halted** on that destination before anything else is written to it. Strait then writes that issue or comment once more, with the line as code. An issue is also reopened or closed again, as it is on GitHub, and locked; the issue of a comment stays as the command left it. Nothing is written after that, with two exceptions: a replica that was archived is archived again, and one whose source goes private is [made private](#visibility). The run fails, and the sync log holds two entries: a `failed escape`, which names the issue or comment, and a `halted`, which names the replica.

Look at the copy, and at what the command says it does: it may have moved or cloned the issue, changed its title or labels, or closed another one, and Strait puts none of that back. Strait doesn't resume a halted repository by itself, and a command that does comes later ([#50](https://github.com/strait-sync/strait/issues/50)). Until then the replica follows its source in one thing only: it is made private when its source goes private, and stays private and halted after that, even if the source is made public again.

## On Codeberg

A Forgejo instance whose `url` host is `codeberg.org` is Codeberg, and Strait treats it as its terms ask. Codeberg takes public free-software projects, so its destination must set `ceiling = "public"`: Strait refuses to start otherwise. Its default selection is the source's public repositories, and its replicas are created at their final visibility, so a large repository never counts against Codeberg's allowance for private content while it is copied.

Two risks come with it:

- **Codeberg may remove what looks inactive.** Its terms let it remove repositories with no contributions of their own, which a replica is, and organizations with none. Put the replicas in a namespace with real activity on Codeberg, such as your project's own organization or a personal account, rather than one that holds only replicas. A replica Codeberg removes is `missing` for Strait, which never creates it again by itself.
- **Members are notified.** Every member of that organization watches each new repository, so they get one notification thread per issue Strait copies, once per repository. For a large organization, ask Codeberg first.

Codeberg also caps a namespace at 100 repositories, and raises the cap on request. Past it, a new repository isn't provisioned, `namespace_full`, until the namespace has room: see [above](#repositories-forgejo-cant-host), also for why the log says "probably full".

## How a copy reads

Neither Forgejo nor GitLab can post as someone else, so every issue, comment and release on a replica is created by Strait's account, or by you in a [personal namespace](quick-start/personal.md). Each starts with a **header block** that says who wrote it and where:

- the author's GitHub login, as text, never a link to a profile there, "on GitHub", a link to the original, and its date;
- when set, who it is assigned to and who closed it;
- a line of fields the destination has no place for: the full title when the destination's limit cut it (255 bytes on Forgejo, where an accented letter takes two or three and an emoji three or more; 255 characters on GitLab, where an emoji joined from several counts as several), the issue type, why it was closed, why it was locked, and its milestone when that milestone has no copy, or [was already closed on GitLab](#on-gitlab); for a [release](#releases), its full title when it was cut in the same way, that it is a pre-release on GitLab, and its assets' labels on Forgejo;
- its [relations to other issues](#relations-between-issues).

These renderings stand for fields the replica can't hold natively. The source's own text follows the header, as written. What it refers to is [resolved for the replica](#references-mentions-and-links). What the replica's forge alone would link, or run, is [written so that it doesn't](#what-only-the-replica-would-link). Turning `signposting` off later doesn't remove that tracker: remove it on GitLab yourself, or an `ABC-12` written from then on links to it. A comment hidden on GitHub is folded away ("Hidden on the source as off-topic"). Reactions are counted in a footer, `👍 3 · 🎉 1`.

**Reaction counts can lag.** GitHub doesn't mark an issue as changed when someone reacts to it, so a copy's counts refresh only when something else on the issue or comment changes, or when Strait [writes the copy again](#references-mentions-and-links) for another reason.

### Relations between issues

A relation GitHub records between two issues is a line at the end of the header block, never a native link or dependency on the replica. Both issues show it, apart from a duplicate's original:

| On GitHub | One issue shows | The other shows |
|---|---|---|
| a sub-issue and its parent | `Sub-issue of #7` | `Sub-issues: #9, #10` |
| an issue that blocks another | `Blocks #12` | `Blocked by #4` |
| a duplicate and its original | `Duplicate of #3` | nothing |
| two related issues | `Relates to #5` | `Relates to #4` |

An issue with a copy on the destination is named by the copy's number there, with the replica's path when it is in another repository. Any other is a link to it on GitHub, such as `acme/widgets#124`.

- **A relation can name a private repository.** Strait names the issue at the other end wherever it is, as long as the token of the replica's own sync can read it, while GitHub hides it from people who can't open it. A public replica of an issue blocked by one in a private repository then says `Blocked by acme/secrets#5`: the repository's name and the issue's number, never its title. The link opens only for people with access.
- **Only the blocked issue and the sub-issue say so.** Strait reads a blocker from the issue it blocks, and a parent from its sub-issues. When that issue is in a repository the sync doesn't read, even one another sync does, the other one doesn't show the relation.
- **A relation can land later than an edit.** GitHub doesn't mark an issue as changed when a relation is added or removed, so Strait asks for those apart, every [`relation_probe_interval`](configuration.md#top-level): an hour by default, or `cycle` when longer. It comes with the next cycle when the issue that says so changes for another reason. One added or removed while no destination selected the repository, or while the repository was [orphaned](#when-the-source-repository-goes), comes with [the daily listing of its issues](#when-an-issue-is-deleted-or-transferred) after that.

### References, mentions and links

Numbers differ between GitHub and a replica, so Strait writes what a text refers to for the replica it goes to. Nothing in a code block or in inline code is touched.

| On GitHub | On the replica |
|---|---|
| `#123`, an issue the replica holds | `#130`, the number its copy has there |
| `acme/gadgets#7`, an issue another replica of the same sync holds on this destination | the same, with that replica's path and its copy's number |
| `#124`, a pull request or any issue with no copy there | `acme/widgets#124`, a link to it on GitHub |
| `#125`, an issue [deleted on GitHub](#when-an-issue-is-deleted-or-transferred) | the number of the stub in its place, or `acme/widgets#125` with no link when there is none |
| `#126`, an issue transferred to another repository | that issue where it is now: its copy there, or a link to it on GitHub |
| a commit | the same commit id; `acme/gadgets@1a2b3c4` takes the replica's path, or links to GitHub when there is none |
| the URL of an issue or a comment copied to one of these replicas | the copy's URL |
| the URL of a commit, a file or a folder on a branch or tag such a replica holds | its URL there |
| the URL of a release copied to one of these replicas | the copy's URL |
| the URL of an [attachment](#attachments), wherever Markdown takes one | its copy's URL |
| any other URL, such as a pull request's, a release asset's or that of a commit only a pull request holds | unchanged |
| `@octocat`, `@acme/team` | a link to the profile or the team on GitHub, which notifies nobody |

A link with a text of its own, `[text](https://…)`, keeps its address, whatever it leads to but an attachment: any other URL is rewritten only where it is written as such. A title takes no link: what would be one is written there as text that links nowhere.

**Copies follow what they refer to.** When an issue, a release or an attachment gets its copy, when a repository is renamed, or when a label or milestone the destination refused is finally taken, Strait writes again the issues, comments and releases that use it. So does a release of Strait that renders texts otherwise, for every copy. This work comes after everything that changed on GitHub, at the pace the destination's request limit leaves, and reads each issue, comment and release from GitHub again, unless its header is all that changes, as for most copies of a renamed repository: after an upgrade or the rename of a large repository, it can take several cycles.

### What only the replica would link

A text can hold what GitHub left as text and the replica's forge would take for a reference, a mention or a command:

- **on Forgejo,** a `#123` or an `@name` that GitHub doesn't link, as in `v2#123`, `!123`, `@name@host`, `!name@host`, `[[Page]]`, `acme/widgets!7`;
- **on GitLab,** a line that starts with `/`, such as `/close`, which GitLab runs, that same `#123`, and its short forms: `!123`, `GL-12`, `~bug`, `%"v1"`, `&12`, `$12`, `[issue:12]`, `[[Page]]`, `group/project>` and the like, and `ABC-12` where the source's issues are the replica's issue tracker.

Strait writes each so that the forge leaves it alone. The ways that read as on GitHub depend on the forge's version, so Strait uses them only where they are proven, and otherwise one that works on any version and shows:

| | Proven on your forge's version | Otherwise |
|---|---|---|
| a text on Forgejo, for what starts with `#`, `!` or `@` | an empty comment after the sign, `#<!-- -->123`, which doesn't show | inline code |
| a text on GitLab | a backslash, `\!123` or `\/close`, which doesn't show | inline code |
| an issue's title on Forgejo | inline code | a wide sign, `＃123` |
| an issue's title on GitLab | inline code | inline code |

A form no such way works for, such as `[[Page]]` on Forgejo or `GL-12` on GitLab, is inline code everywhere. An issue, a comment or a release with a text in the last column has a `degraded` entry in the sync log.

#### Proving it on your forge

**This release holds no forge version as proven,** so by default every text takes the last column. You can have Strait prove the other ways on your own forge:

1. Create an organization on Forgejo, or a group on GitLab, for this alone: a sync's source or destination, or a group under one, is refused.
2. Give Strait's account the right to create repositories there. The token's [permissions](credentials.md) stay the same.
3. Name it in the instance's [`scratch_namespace`](configuration.md#instances):

```toml
[instances.forgejo]
kind = "forgejo"
url = "https://forgejo.example"
scratch_namespace = "strait-proofs"
```

When it next starts, Strait creates the repository `strait-scratch` there, writes an issue that holds a sample of each form, and reads back what the forge makes of it. The samples hold nothing of your repositories; the account's own login is in one of them on Forgejo. **On Forgejo, Codeberg included, that repository is public:** Forgejo shows how it renders a private one only to someone signed in. On GitLab it is private. A Forgejo that shows its pages only to people signed in proves nothing this way.

The copies whose text changes are then written again, [once nothing else waits](#references-mentions-and-links). Strait writes a new issue there when the forge's version or Strait's changes, and a day after samples that didn't hold or that it couldn't read; you can delete the old ones. It writes the samples nowhere else. When it can't write them, or some don't hold, a warning in the log says so, and those forms keep the last column.

The sync log says which way is in use, one `capability` entry per form, for texts and for titles, such as `neutralisation.body.number` going from `inline_code` to `empty_comment`. Take `scratch_namespace` out, and the copies go back to the last column.

## When an issue is deleted or transferred

Each cycle, Strait compares how many issues GitHub counts in a repository with how many it knows there. When some are missing, it asks GitHub what became of each, and turns its copy into a **stub**: the copy keeps its number, is titled "Deleted at the source", closed and locked, and loses its text, its header, its labels and its milestone. Strait's copies of its comments are deleted. A comment someone else wrote on the replica stays.

Every 23 hours, at a time of its own for each repository, Strait also lists every issue GitHub has there, without its content: its id, its number, when it was last updated and its relations. That finds what the cycles missed, so that an issue whose deletion didn't show in the count still becomes a stub within a day. An issue or an edit they missed is read then, with its comments, however old it is.

- **A deleted issue's stub** says `This issue was deleted at the source.` The issues related to it stop showing it. An issue converted to a discussion counts as deleted, since Strait doesn't copy discussions. So does one transferred to a repository Strait's token can't read: GitHub answers the same for both.
- **A transferred issue's stub** says where it went, such as `This issue was moved to acme-replicas/gadgets#12.` The issue is copied to that repository's replica as a new one, with its comments. When the repository has no replica on the destination, the stub links to the issue on GitHub instead, and shows the repository's name even where that is private, as [a relation does](#relations-between-issues). Texts and relations that named the issue name it where it is now.
- **An issue gone before it had a copy** gets a stub as well, so that the issues after it keep their numbers. On GitLab with Owner, its number stays free instead.
- **A repository that doesn't answer isn't a deletion.** When Strait's token can't read the repository any more, or its issues are turned off on GitHub, the copies stay as they are.

**A stub erases less than it seems.** The forge keeps the copy's old title and text in its history, where people who can read the issue can find them, and [before GitLab 17.2](#on-gitlab) the files attached to the issue and its comments stay there too. When they must go, [clear the history by hand](#what-attribution-cant-cover) where the forge allows it.

## When something else is deleted

What is deleted on GitHub goes from each replica on the next cycle that reads the repository.

- **A comment's copy is deleted,** with the attachments no other text there holds. The comments other people wrote on the replica stay.
- **A release's copy is deleted,** with its assets. Its tag stays as long as GitHub has it.
- **An attachment's copy is deleted** once no text on the replica links to it. That comes after every issue and comment is written, in a later cycle if there is no time left. Before GitLab 17.2, its file [stays](#on-gitlab).
- **A label or a milestone is deleted,** unless an issue or a pull or merge request that Strait didn't write uses it, open or closed. Strait then keeps it for them. It takes it off its own copies, and gives it the description `This label was deleted at the source.`, or `This milestone was deleted at the source.` The sync log holds a `native object found` entry that names what uses it. Strait looks again every day and deletes it once nothing does. If GitHub has a label or a milestone of that name again, it takes over the kept one.

Someone who puts a label on an issue of their own on the replica just as Strait deletes it loses it there.

**A deletion the destination refuses** is set aside like [a rejected object](#what-forgejo-refuses), and tried again when it would be. Until then the copy stays, and people who can see the replica can read it: a warning in the log and the `rejected` count tell you.

## Edits on a replica

A replica is a copy, not a place to work. In the preview, Strait doesn't scan replicas for edits: it finds one when it next writes what was edited, which is when that thing changes on GitHub or [renders otherwise](#references-mentions-and-links).

- **A branch or tag moved on a replica** is put back to the source's the next time that branch or tag changes on GitHub. Strait keeps the commit it overwrote reachable for 90 days under `refs/strait/overwritten/` (see [`keep_overwritten_tips`](configuration.md#destinations)). Until then, the replica's branch or tag differs from GitHub's. A branch whose commits are too big for one push is put back in [chunks](#repositories-forgejo-cant-host), like any other, so it holds earlier commits of GitHub's branch until the last chunk lands. When not even the first chunk can land, because one commit is too big by itself, the branch is put back to the commit Strait last pushed there, and stays behind GitHub's until the replica's forge takes the push. It stays where someone moved it instead if Strait had never pushed it, if a force push took that commit away on GitHub, or if the forge refuses to have it put back; so does a tag. Either way it is counted in `refs_refused` every cycle, and logged as a correction once.
- **An issue, comment or release edited by hand on a replica** is put back the next time Strait writes it. So is a release or an asset deleted there.

A branch or tag that exists only on the replica, and an issue, comment or release that someone else wrote there without Strait's marker, are theirs: Strait leaves them alone. Don't copy Strait's header or its marker lines into an object of your own: a marker tells Strait the object is its copy.

## Who may do what

Strait's account needs Owner (or Admin) to keep a replica as the source has it. Everyone else gets **read-only** access, or none: a person with Write can push, edit and comment there. Strait undoes their pushes and edits once the source changes, as above, and leaves their own branches and comments in place. In an organization set up as [the quick start](quick-start/organization.md) says, with no human members, nobody has more than what you grant per repository.

**Strait checks its own account** before it writes anything: its role in the organization on every cycle, and its permissions on each replica when Strait starts, daily, when Forgejo's version or the token's account changes, and when it finds a replica it didn't create. An account that is neither Owner of the organization nor allowed to create repositories in it is refused, and so is one that can't push to a replica it already has. That destination then gets nothing more: Strait still [makes private](#visibility) its replicas whose source went private, writes nothing else to it, and goes on with the sync's other destinations. The log says what the account lacks. A `--once` run exits `1`; the daemon counts the failure in its `cycle done` line and checks again on the next cycle ([Logs and exit codes](running.md#logs-and-exit-codes)). An account that may create repositories without being Owner is taken, but Forgejo refuses it [`strait replica delete`](running.md#deciding-on-a-replica). On a replica where it lacks Admin, Strait sets none of [its settings](#the-settings-strait-sets) and doesn't archive or unarchive it. It still pushes to it and copies its issues, which Write allows, unless the replica is archived: then it gets nothing. Each finding is one `capability` entry in the sync log, and Strait picks the replica up again once a check finds Admin back.

In a personal namespace, the owner can do everything, and no role is above them. The protections still stop everyone else, and Strait treats the owner's edits like anyone's.

## When an account is renamed or deleted

The header names the people behind an issue, a comment or a release: who wrote it, who is assigned to it, who closed it. Every 15 minutes, Strait asks GitHub about the accounts it names, 100 at a time.

- **An account that changed its login** is named by the new one in every header.
- **A deleted account** reads "a deleted user", as GitHub shows it under `ghost`. Strait reads one of the account's issues, comments or releases first, to tell a deleted account from one GitHub merely hides, such as a suspended one. Whoever GitHub still names keeps their name, and is checked again a day later.

**Within an hour of the change,** Strait has rewritten the copies that name the account, up to about 500 an hour on each destination, however many accounts changed. When they would be late, these go before what changed on GitHub. Beyond 500, the others follow at the pace the destination's request limit leaves, and the log warns once some are past the hour. [`attribution_bound`](configuration.md#top-level) sets that hour, and the accounts are checked at a quarter of it.

Only the header is rewritten, with nothing read from GitHub, unless someone changed the copy: then Strait writes all of it again, [as it does with any edit](#edits-on-a-replica). A mention of the old login in a text stays as its author wrote it.

**When GitHub's ids stop following the pattern Strait knows,** it can't ask for 100 accounts at a time any more. It then asks for each on its own, once a day, and a warning in the log says that a renamed or deleted account shows within a day instead of an hour.

## What attribution can't cover

The header credits each object's author. Some things it can't change:

- **Quotes and mentions by others.** Text other people wrote stays as they wrote it.
- **Git commits.** Author names and emails are part of the history; changing them would rewrite every commit after them.
- **Edit history on the replica.** Forgejo keeps the original text and every edit of an issue or comment as its content history, which anyone who can read it can see, and keeps an old title in the timeline. Strait can't delete that through the API. When text must go from a replica, its poster or a repository writer clears the history entries by hand in Forgejo's web interface. GitLab keeps every version of an issue's description, on every plan, and anyone who can read the issue can read them through its API. Only its web interface can remove one, on Premium or Ultimate, for a person whose role is Planner, Reporter or higher. Its comments keep no history.
