// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Issues: read from a source by delta, recorded by their source fingerprint, and rendered
//! and written to each replica in source-number order (ENG-17, ENG-22, FJ-20), locked as
//! the destination's protection says, each write setting the fields of its mask alone
//! (ENG-26, ENG-68). An issue carries its labels and milestone natively where their copies
//! exist (FJ-23); a milestone with no copy, or with one the destination puts no issue in, is
//! rendered on the fields line (ENG-48).

use std::collections::{BTreeMap, BTreeSet};

use strait_sdk::fingerprint;
use strait_sdk::model::{Actor, Comment, Issue, LockReason, ObjectKind, Origin, Snapshot};
use strait_sdk::protocol::{
    Cursor, CursorNow, EmbeddedIn, IncompleteObject, IssueRelations, List, ObjectPath, Outcome,
    Parsed, Read, ReadObject, ReplicaIssue, ReplicaObject, RepositoryPath, Swept,
};

use super::attachments::Embedding;
use super::closed_milestones::{Awaited, Takes};
use super::copies::{CopyWrite, Fetched, Rendered, Wrote, degraded_body};
use super::headers::{HeaderOf, Rewrite};
use super::labels::LabelsRead;
use super::references::Resolver;
use super::rejections::Subject;
use super::rereads::Rereads;
use super::{Connected, Destination, Run, outcome_error, path_of, second};
use crate::render::{self, Resolved, ShownRelation};
use crate::store::{
    Authority, GapStore, ObjectRecord, ObjectStore, RepositoryStore, TombstoneStore, Work,
};
use crate::{ConnectorOperation, Error};

/// The fields of a replica issue, each with the source field it is written from.
pub(super) const ISSUE_FIELDS: [(&str, &str); 6] = [
    ("title", "title"),
    ("body", "body"),
    ("state", "state"),
    ("locked", "locked"),
    ("labels", "labels"),
    ("milestone", "milestone"),
];

/// The issues and comments a pass read from its source, by key, and the repositories with
/// an issue or a comment that may be missing from the state: their creates wait, so that
/// copies keep the source's order (FJ-20). With them, the issue and comment fields the
/// source's probe declared readable.
pub(super) struct IssuesRead {
    pub(super) issues: BTreeMap<String, Issue>,
    pub(super) comments: BTreeMap<String, Comment>,
    pub(super) held: BTreeSet<String>,
    readable: BTreeSet<String>,
    pub(super) comment_readable: BTreeSet<String>,
    /// How many issues of each repository the source listed and couldn't read whole, of those
    /// the state doesn't hold: none for one whose last listing failed.
    pub(super) unread: BTreeMap<String, u64>,
    /// What the destinations' queues read again, each object once for all of them (ENG-24).
    pub(super) reread: Rereads<Issue>,
    pub(super) comments_reread: Rereads<Comment>,
}

impl IssuesRead {
    /// Nothing read yet, from a source that reads `readable` of each issue and
    /// `comment_readable` of each comment.
    pub(super) fn new(readable: BTreeSet<String>, comment_readable: BTreeSet<String>) -> Self {
        IssuesRead {
            issues: BTreeMap::new(),
            comments: BTreeMap::new(),
            held: BTreeSet::new(),
            unread: BTreeMap::new(),
            readable,
            comment_readable,
            reread: Rereads::new(|issue| issue.body.as_ref().map_or(0, |body| body.text.len())),
            comments_reread: Rereads::new(|comment| {
                comment.body.as_ref().map_or(0, |body| body.text.len())
            }),
        }
    }

    /// The queue of `destination` starts: what the others read again is kept for it.
    pub(super) fn join(&self, destination: &str) {
        self.reread.join(destination);
        self.comments_reread.join(destination);
    }

    /// The queue of `destination` is done.
    pub(super) fn leave(&self, destination: &str) {
        self.reread.leave(destination);
        self.comments_reread.leave(destination);
    }
}

/// What a listing of a repository's changed issues read.
struct Listed {
    /// The issues and their comments, by key.
    issues: BTreeMap<String, Issue>,
    comments: BTreeMap<String, Comment>,
    /// How many issues the source couldn't read whole, of those the state doesn't hold.
    unread: u64,
    /// Whether every object was read whole.
    complete: bool,
}

impl Run<'_> {
    /// Reads one repository's changed issues into `read`, and the labels they carry into
    /// `labels` (GH-20). Returns whether every one was recorded: the detection cursor
    /// advances only then (ENG-19).
    pub(super) async fn read_issues(
        &mut self,
        (sync, source): (&str, &Connected),
        swept: &Swept,
        read: &mut IssuesRead,
        labels: &LabelsRead,
    ) -> bool {
        let repository = &swept.repository.origin.key;
        match self.list_issues((sync, source), swept, labels).await {
            Ok(listed) => {
                if !listed.complete {
                    read.held.insert(repository.clone());
                }
                read.unread.insert(repository.clone(), listed.unread);
                read.issues.extend(listed.issues);
                read.comments.extend(listed.comments);
                listed.complete
            }
            Err(error) => {
                tracing::warn!(
                    repository = %repository,
                    "the repository's issues weren't read: {error}"
                );
                self.failure();
                read.held.insert(repository.clone());
                read.unread.remove(repository);
                false
            }
        }
    }

    /// Reads a repository's issues changed since its cursor, with their comments, and records
    /// each one whose source fingerprint changed; an unchanged one writes nothing (ENG-17).
    /// Returns what it read, and whether that is complete: the repository's cursor advances only
    /// then, once every object it covers is recorded, and an object the source couldn't read
    /// whole keeps its copy and the cursor where they were (GH-36, ENG-18, ENG-19).
    ///
    /// A first read, with no cursor yet, is the provisioning read: a cursor at the present
    /// is taken before it, and kept in place of the listing's, so that what changes while
    /// the replica is provisioned is read afterwards (GIT-28, GH-27).
    async fn list_issues(
        &mut self,
        (sync, source): (&str, &Connected),
        swept: &Swept,
        labels: &LabelsRead,
    ) -> Result<Listed, Error> {
        let repository = &swept.repository.origin;
        let cursor = self
            .store
            .cursor(&source.instance, &repository.key, ObjectKind::Issue)?;
        let taken = match cursor {
            Some(_) => None,
            None => self.cursor_now(source, swept).await?,
        };
        let listed = source
            .connector
            .list(List {
                kind: ObjectKind::Issue,
                repository: repository.clone(),
                path: path_of(&swept.repository),
                cursor,
                issues: Vec::new(),
            })
            .await;
        let listed = self
            .settle(source, listed)?
            .map_err(|outcome| outcome_error(ConnectorOperation::List, outcome))?;
        let (mut issues, mut listed_comments) = (BTreeMap::new(), Vec::new());
        for snapshot in listed.snapshots {
            let scope = match &snapshot {
                Snapshot::Issue(issue) => Some(&issue.repository),
                Snapshot::Comment(comment) => Some(&comment.repository),
                Snapshot::Label(label) => Some(&label.repository),
                _ => None,
            };
            if scope != Some(repository) {
                return Err(outcome_error(
                    ConnectorOperation::List,
                    Outcome::ProtocolError {
                        detail: "an object listed under another repository".into(),
                    },
                ));
            }
            match snapshot {
                Snapshot::Issue(issue) => {
                    self.record_issue(&issue)?;
                    issues.insert(issue.origin.key.clone(), issue);
                }
                Snapshot::Comment(comment) => listed_comments.push(comment),
                Snapshot::Label(label) => self.read_label(label, labels)?,
                _ => {}
            }
        }
        // After the issues themselves: a relation is recorded for an issue the state holds.
        for relations in &listed.relations {
            self.record_relations(ConnectorOperation::List, sync, relations)?;
        }
        // A comment is recorded with its issue's number, from the same listing, in the
        // order the source created them (ST-6).
        let mut comments = BTreeMap::new();
        let mut unplaced = false;
        for comment in listed_comments {
            let Some(issue) = issues.get(&comment.issue.key) else {
                tracing::warn!(
                    comment = %comment.origin.key,
                    "a comment listed without its issue isn't synced"
                );
                unplaced = true;
                continue;
            };
            self.record_comment(&comment, issue.number)?;
            comments.insert(comment.origin.key.clone(), comment);
        }
        warn_incomplete(&listed.incomplete);
        if !unplaced {
            self.withdraw_unlisted_comments(&issues, &comments, &listed.incomplete)?;
        }
        let mut unread: BTreeSet<_> = listed
            .incomplete
            .iter()
            .filter(|incomplete| incomplete.origin.kind == ObjectKind::Issue)
            .map(|incomplete| incomplete.origin.key.clone())
            .collect();
        if !unread.is_empty() {
            for issue in self.store.live_issues(repository)? {
                unread.remove(&issue.origin.key);
            }
        }
        let complete = listed.incomplete.is_empty() && !unplaced;
        if complete {
            let stamps: Vec<_> = issues
                .values()
                .map(|issue| (&issue.origin, issue.updated_at))
                .collect();
            self.store.record_stamps(&stamps)?;
            self.store.set_cursor(
                &source.instance,
                &repository.key,
                ObjectKind::Issue,
                taken.as_ref().unwrap_or(&listed.cursor),
            )?;
        }
        Ok(Listed {
            issues,
            comments,
            unread: unread.len() as u64,
            complete,
        })
    }

    /// A cursor of a repository's issues at the present, by the source's clock (GH-27); none
    /// from a source that takes none, whose listing's own cursor is kept.
    async fn cursor_now(
        &mut self,
        source: &Connected,
        swept: &Swept,
    ) -> Result<Option<Cursor>, Error> {
        let taken = source
            .connector
            .cursor_now(CursorNow {
                kind: ObjectKind::Issue,
                repository: swept.repository.origin.clone(),
                path: path_of(&swept.repository),
            })
            .await;
        match self.settle(source, taken)? {
            Ok(cursor) => Ok(Some(cursor)),
            Err(Outcome::Refused { .. }) => Ok(None),
            Err(outcome) => Err(outcome_error(ConnectorOperation::CursorNow, outcome)),
        }
    }

    /// Records an issue as read, if its source fingerprint changed (ENG-17, ST-6).
    pub(super) fn record_issue(&mut self, issue: &Issue) -> Result<String, Error> {
        self.store.requeue_found(&issue.origin)?;
        let fingerprint = source_fingerprint(issue);
        if self.store.fingerprint(&issue.origin)?.as_deref() == Some(fingerprint.as_str()) {
            return Ok(fingerprint);
        }
        let record = ObjectRecord {
            origin: &issue.origin,
            repository: &issue.repository,
            number: Some(issue.number),
            parent: None,
            tag: None,
            created_at: None,
            fingerprint: &fingerprint,
            actors: credited(issue).collect(),
        };
        self.store.record_object(&record, self.clock.now())?;
        self.report.issues_read += 1;
        Ok(fingerprint)
    }

    /// Brings a replica's issues on one destination up to date: each issue whose copy is
    /// missing or behind, in source-number order, rendered and written, its copy recorded
    /// from the write's re-read (ENG-22, FJ-20, FJ-35). Only once the replica exists.
    ///
    /// Copies keep the source's order (FJ-20): when this pass's listing left an issue of the
    /// repository unrecorded, nothing is created; and an issue that can't be read or
    /// created yet stops the creates after it. One the destination refuses to create gets a
    /// stub in its place, or leaves its number free where the destination gives issues theirs,
    /// and the creates after it go on (ENG-81). Updates go on either way.
    ///
    /// Returns whether every issue's copy is up to date, or set aside: provisioning
    /// completes only then (GIT-28). Once it went through them all, `awaited` is the milestones
    /// those left are to be put in.
    pub(super) async fn drain_issues(
        &mut self,
        source: &Connected,
        destination: &Destination,
        swept: &Swept,
        read: &IssuesRead,
        work: Work,
        awaited: &mut Awaited,
    ) -> Result<bool, Error> {
        let repository = &swept.repository.origin;
        let Some(replica) = self
            .store
            .replica(repository, &destination.id)?
            .filter(|replica| replica.authority.writes())
        else {
            return Ok(false);
        };
        let due = self.due(destination, repository, &replica, (ObjectKind::Issue, work))?;
        let mask = issue_mask(&read.readable, destination.protections.lock_issues);
        let creating = !read.held.contains(&repository.key);
        let mut progress = Progress {
            creating,
            complete: creating,
            awaited: BTreeSet::new(),
        };
        // On a first copy, a list that isn't whole may lack issues of any milestone. Later, an
        // issue the source never serves would hold every closing for ever.
        let mut to_create = !creating && replica.authority == Authority::Provisioning;
        for queued in due.queued {
            // Stopping: what is left stays queued in the state.
            if self.stopping() {
                return Ok(false);
            }
            let copy = queued.copy.as_ref();
            if copy.is_none() && !progress.creating {
                to_create = true;
                continue;
            }
            if due.stubs.contains(&queued.origin.key) {
                let place = (repository, &replica, copy);
                let stub = self.write_rejected(destination, place, &queued, &mut progress);
                if !stub.await? {
                    return Ok(false);
                }
                continue;
            }
            let path = path_of(&swept.repository);
            let of = HeaderOf {
                source,
                repository,
                path: &path,
                replica: &replica,
                queued: &queued,
            };
            let mut already_read = match self.rewrite_header(destination, of).await? {
                Rewrite::Done(up_to_date) => {
                    progress.complete &= up_to_date;
                    continue;
                }
                Rewrite::Stopped => return Ok(false),
                Rewrite::Whole(read) => read,
            };
            let mut gone = self.store.tombstone(&queued.origin)?;
            let mut found = None;
            if gone.is_none() {
                let fetched = match read.issues.get(&queued.origin.key) {
                    Some(issue) => Fetched::Found(issue.clone()),
                    None => {
                        let issue = (&queued.origin, queued.number);
                        let reading = self.read_issue((&destination.id.sync, source), swept, issue);
                        read.reread
                            .take(&destination.id.destination, &queued.origin.key, reading)
                            .await?
                    }
                };
                match fetched {
                    Fetched::Found(issue) => found = Some(issue),
                    Fetched::Gone => gone = self.store.tombstone(&queued.origin)?,
                    Fetched::Unread => {}
                }
            }
            if let Some(tombstone) = &gone {
                let place = (repository, &replica, copy);
                let (sides, gone) = ((source, destination), (&queued, tombstone));
                let stub = self.write_gone(sides, swept, place, gone, &mut progress);
                if !stub.await? {
                    return Ok(false);
                }
                continue;
            }
            let Some(issue) = found else {
                progress.creating &= copy.is_some();
                progress.complete = false;
                continue;
            };
            let source_fingerprint = self.record_issue(&issue)?;
            // A replica that drops an issue's milestone gets it on the fields line (ENG-37),
            // from the issue after the write that found it dropped.
            let subject = Subject {
                origin: &issue.origin,
                repository,
                replica: &replica,
                copy: copy.map(|copy| copy.key.key.as_str()),
                mask: &mask,
                source_fingerprint: &source_fingerprint,
                capability: ObjectKind::Issue.as_str(),
                stands_in: false,
            };
            let (milestone, read_as) = (issue.milestone.as_ref(), &mut already_read);
            let takes = self.takes_milestone(destination, &subject, milestone, copy, read_as);
            let takes = match takes.await? {
                Ok(takes) => takes,
                Err(Wrote::ReplicaLost) => return Ok(false),
                Err(wrote) => {
                    if wrote == Wrote::Failed {
                        progress.failed(&issue);
                    }
                    continue;
                }
            };
            let object = EmbeddedIn {
                origin: issue.origin.clone(),
                number: issue.number,
            };
            let embedding = Embedding {
                source,
                destination,
                repository,
                path: &path,
                replica: &replica,
                object: &object,
                copy,
            };
            let texts = render::parse_texts(&issue);
            let Some(attached) = self.attach(embedding, texts).await? else {
                return Ok(false);
            };
            let (copy, mut resolver) = (attached.copy, attached.resolver);
            let read = (&issue, attached.parsed);
            let resolved = resolve_issue(&mut resolver, read, &takes).await?;
            let mut uses = resolver.uses;
            uses.actors = credited(&issue).map(|(actor, _)| actor.into()).collect();
            let render = async |run: &Run<'_>, command_ran| {
                run.render_issue(source, destination, &path, (&issue, &resolved), command_ran)
                    .await
            };
            let rendered = render(self, false).await?;
            let wrote = self
                .write_copy(
                    destination,
                    CopyWrite {
                        origin: &issue.origin,
                        repository,
                        replica: &replica,
                        number: Some(issue.number),
                        copy: copy.as_ref(),
                        parent: None,
                        rendered: &rendered.object,
                        object: ReplicaObject::Issue,
                        mask: &mask,
                        source_fingerprint: &source_fingerprint,
                        degraded: rendered.degraded,
                        render_restore: Some(&async |run: &Run<'_>| render(run, true).await),
                        uses,
                        stands_in: false,
                        file: None,
                        read: already_read,
                        header_alone: false,
                        to_close: false,
                    },
                )
                .await?;
            match wrote {
                Wrote::Unchanged => {}
                Wrote::Written { created } => self.report.count_written(ObjectKind::Issue, created),
                Wrote::Unfinished { created, rejected } => {
                    self.report.count_written(ObjectKind::Issue, created);
                    if !rejected {
                        progress.failed(&issue);
                    }
                }
                Wrote::Rejected { missing: false } => {}
                // Its number stays free, which its rejection recorded (ENG-81, GL-22).
                Wrote::Rejected { missing: true }
                    if self.numbers_issues(destination, &replica.key.key)? => {}
                // A stub takes its number, and the creates after it go on (ENG-81).
                Wrote::Rejected { missing: true } => {
                    let place = (repository, &replica, None);
                    let stub = self.write_rejected(destination, place, &queued, &mut progress);
                    if !stub.await? {
                        return Ok(false);
                    }
                }
                Wrote::Failed => {
                    progress.creating &= copy.is_some();
                    progress.failed(&issue);
                }
                Wrote::Halted { created } => {
                    self.report.count_written(ObjectKind::Issue, created);
                    return Ok(false);
                }
                Wrote::ReplicaLost => return Ok(false),
            }
        }
        // The issues whose create failed or was held back may be of any milestone.
        to_create |= creating && !progress.creating;
        if !to_create {
            *awaited = Awaited::These(progress.awaited);
        }
        Ok(progress.complete)
    }

    /// Reads one issue by its recorded number, with its relations, which are recorded (GH-19):
    /// a queued one this pass's listing didn't cover, or one the source no longer lists. What
    /// became of one the source no longer has is recorded (ENG-20); one it can't read whole
    /// keeps its copy where it was.
    pub(super) async fn read_issue(
        &mut self,
        (sync, source): (&str, &Connected),
        swept: &Swept,
        (issue, number): (&Origin, Option<u64>),
    ) -> Result<Fetched<Issue>, Error> {
        let read = self.fetch_issue(source, swept, (issue, number), false);
        Ok(match read.await? {
            Fetched::Found(read) => {
                if let Some(relations) = &read.relations {
                    self.record_relations(ConnectorOperation::Read, sync, relations)?;
                }
                Fetched::Found(read.issue)
            }
            Fetched::Gone => Fetched::Gone,
            Fetched::Unread => Fetched::Unread,
        })
    }

    /// One issue as its source reads it by its number, with its relations, and its comments
    /// where they are asked for. What became of one the source no longer has is recorded
    /// (ENG-20), and nothing else.
    pub(super) async fn fetch_issue(
        &mut self,
        source: &Connected,
        swept: &Swept,
        (issue, number): (&Origin, Option<u64>),
        comments: bool,
    ) -> Result<Fetched<ReadIssue>, Error> {
        let read = source
            .connector
            .read(Read {
                comments: comments.then_some(true),
                origin: issue.clone(),
                repository: Some(swept.repository.origin.clone()),
                path: path_of(&swept.repository),
                number,
                parent: None,
            })
            .await;
        match self.settle(source, read)? {
            Ok(ReadObject {
                snapshot: Snapshot::Issue(issue),
                relations,
                comments,
                incomplete,
            }) => Ok(Fetched::Found(ReadIssue {
                issue,
                relations,
                comments,
                incomplete,
            })),
            Ok(_) => Err(outcome_error(
                ConnectorOperation::Read,
                Outcome::ProtocolError {
                    detail: "an issue's read answered another kind".into(),
                },
            )),
            Err(gone @ (Outcome::NotFound | Outcome::Deleted | Outcome::Moved { .. })) => {
                self.record_gone(issue, gone)?;
                Ok(Fetched::Gone)
            }
            Err(outcome @ Outcome::Incomplete { .. }) => {
                tracing::warn!(
                    issue = %issue.key,
                    "the issue wasn't read, and its copy stays where it was: {outcome}"
                );
                Ok(Fetched::Unread)
            }
            Err(outcome) => Err(outcome_error(ConnectorOperation::Read, outcome)),
        }
    }

    /// An issue's copy as the destination gets it, from what it refers to, resolved: one
    /// `compose` on the destination, the title cut to the destination's limit (ENG-42, FJ-21),
    /// and its lock (ENG-68). `command_ran` renders its restore, once the destination ran a
    /// command in it (ENG-57). Each fallback `compose` used is a degraded field.
    async fn render_issue(
        &self,
        source: &Connected,
        destination: &Destination,
        path: &RepositoryPath,
        (issue, resolved): (&Issue, &ResolvedIssue),
        command_ran: bool,
    ) -> Result<Rendered<ReplicaIssue>, Error> {
        // A milestone held natively isn't rendered on the fields line too (ENG-48).
        let mut issue = issue.clone();
        if resolved.milestone.is_some() {
            issue.milestone = None;
        }
        let issue = &issue;
        let (forge, url) = source
            .page_of(&ObjectPath::Issue {
                repository: path.clone(),
                number: issue.number,
            })
            .await?;
        let [title, body] = render::compose_issue(
            issue,
            &render::Source {
                forge: &forge,
                url: &url,
            },
            (&resolved.texts, &resolved.relations),
            destination.title_limit,
            async |texts: render::Texts| {
                self.compose(destination, [texts.title, texts.body], command_ran)
                    .await
            },
        )
        .await?;
        let mut fallbacks = Vec::new();
        if !title.degraded.is_empty() {
            fallbacks.push("title".to_string());
        }
        fallbacks.extend(degraded_body(&body));
        let (locked, lock_reason) = issue_lock(issue, destination.protections.lock_issues);
        Ok(Rendered {
            object: ReplicaIssue {
                labels: resolved.labels.clone(),
                milestone: resolved.milestone.clone(),
                title: title.text,
                body: body.text,
                state: issue.state,
                locked,
                lock_reason,
                number: Some(issue.number),
                created_at: Some(second(issue.created_at)),
            },
            degraded: fallbacks,
        })
    }
}

/// What a source `read` of one issue found.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ReadIssue {
    pub(super) issue: Issue,
    pub(super) relations: Option<IssueRelations>,
    /// Its comments, where they were asked for, and those the source couldn't read whole.
    pub(super) comments: Vec<Comment>,
    pub(super) incomplete: Vec<IncompleteObject>,
}

/// Says which objects a source couldn't read whole, and why.
pub(super) fn warn_incomplete(objects: &[IncompleteObject]) {
    for incomplete in objects {
        tracing::warn!(
            object = %incomplete.origin.key,
            kind = %incomplete.origin.kind,
            fields = %incomplete.fields.join(", "),
            "an object the source couldn't read whole isn't synced: {}",
            incomplete.reason
        );
    }
}

/// Whom an issue credits, each with their role, in the order the state keeps (ST-6).
pub(super) fn credited(issue: &Issue) -> impl Iterator<Item = (&Actor, &'static str)> {
    let assignees = issue.assignees.iter().map(|actor| (actor, "assignee"));
    let closer = issue.closed_by.iter().map(|actor| (actor, "closed_by"));
    let author = std::iter::once((&issue.author, "author"));
    author.chain(assignees).chain(closer)
}

/// What an issue refers to, resolved for one destination.
struct ResolvedIssue {
    /// Its title's spans, then its body's.
    texts: Vec<Resolved>,
    /// The relations it is an end of, each target as the destination gets it (ENG-49).
    relations: Vec<ShownRelation>,
    /// The keys of its labels' copies, sorted, and of its milestone's: those with no copy yet
    /// are left out (FJ-23), and the issue is rendered again once they have one (ENG-54).
    labels: Vec<String>,
    milestone: Option<String>,
}

/// Resolves what an issue refers to: what its texts name, as `parsed`, its relations, and its
/// labels and milestone, where `takes` lets it in.
async fn resolve_issue(
    resolver: &mut Resolver<'_>,
    (issue, parsed): (&Issue, Vec<Parsed>),
    takes: &Takes,
) -> Result<ResolvedIssue, Error> {
    let mut labels = Vec::new();
    for label in &issue.labels {
        if let Some(copy) = resolver.copy(label)? {
            labels.push(copy.key.key);
        }
    }
    labels.sort();
    labels.dedup();
    let milestone = match &issue.milestone {
        Some(milestone) => resolver.milestone(&milestone.origin, takes)?,
        None => None,
    };
    Ok(ResolvedIssue {
        relations: resolver.relations(&issue.origin).await?,
        texts: resolver.texts(parsed).await?,
        labels,
        milestone,
    })
}

/// How a drain of a replica's issues goes.
pub(super) struct Progress {
    /// Whether an issue with no copy yet is created: one that can't be stops those after it,
    /// so that copies keep the source's order (FJ-20).
    pub(super) creating: bool,
    /// Whether every issue's copy is up to date so far, or set aside.
    pub(super) complete: bool,
    /// The keys of the milestones of those tried again next pass.
    awaited: BTreeSet<String>,
}

impl Progress {
    /// An issue's write failed, and is tried again next pass.
    fn failed(&mut self, issue: &Issue) {
        self.complete = false;
        let milestone = issue.milestone.iter();
        self.awaited
            .extend(milestone.map(|milestone| milestone.origin.key.clone()));
    }
}

/// An issue's source fingerprint: its canonical snapshot with times truncated to seconds
/// (ENG-17, ST-6).
fn source_fingerprint(issue: &Issue) -> String {
    let mut issue = issue.clone();
    issue.created_at = second(issue.created_at);
    issue.updated_at = second(issue.updated_at);
    issue.closed_at = issue.closed_at.map(second);
    fingerprint::of(&Snapshot::Issue(issue))
}

/// An issue copy's field mask (ENG-26): each field the engine writes whose source field the
/// source connector declares readable, so that a field it can't read is never cleared on a
/// destination; and the lock whenever the lock protection sets it, whatever the source
/// reads (ENG-68). A field whose capability is lower than full leaves it as the copy is
/// written (ENG-37).
fn issue_mask(readable: &BTreeSet<String>, lock_issues: bool) -> Vec<String> {
    ISSUE_FIELDS
        .iter()
        .filter(|(field, source)| readable.contains(*source) || (*field == "locked" && lock_issues))
        .map(|(field, _)| field.to_string())
        .collect()
}

/// An issue copy's lock and its reason (ENG-68, FJ-22): under the lock protection, always,
/// with no reason, which the destination connector gives as the signposting text; with it
/// off, as the source is, with the source's reason, which the destination connector puts
/// in its forge's words.
fn issue_lock(issue: &Issue, lock_issues: bool) -> (bool, Option<LockReason>) {
    if lock_issues {
        return (true, None);
    }
    (issue.locked, issue.lock_reason.filter(|_| issue.locked))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use jiff::Timestamp;

    use strait_sdk::model::{Actor, ActorKind, IssueState, LockReason, Origin};

    use super::*;

    fn readable(fields: &[&str]) -> BTreeSet<String> {
        fields.iter().map(|field| field.to_string()).collect()
    }

    #[test]
    fn a_field_the_source_doesnt_read_is_never_in_the_mask() {
        let all = readable(&[
            "title",
            "body",
            "state",
            "locked",
            "lock_reason",
            "labels",
            "milestone",
        ]);
        let every = ["title", "body", "state", "locked", "labels", "milestone"];
        assert_eq!(issue_mask(&all, true), every);
        assert_eq!(issue_mask(&all, false), every);

        // With the lock protection off, the lock comes from the source alone: a source that
        // can't read it leaves the copy's lock as it is (ENG-26).
        let no_lock = readable(&["title", "body", "state"]);
        assert_eq!(issue_mask(&no_lock, false), ["title", "body", "state"]);
        // Under the protection, every copy is locked whatever the source reads (ENG-68).
        assert_eq!(
            issue_mask(&no_lock, true),
            ["title", "body", "state", "locked"]
        );

        assert_eq!(issue_mask(&readable(&["title"]), false), ["title"]);
        assert!(issue_mask(&BTreeSet::new(), false).is_empty());
    }

    fn issue(locked: bool, reason: Option<LockReason>) -> Issue {
        let at = Timestamp::from_second(1_780_000_000).unwrap();
        let origin = |kind, key: &str| Origin {
            instance: "github".into(),
            kind,
            key: key.into(),
        };
        Issue {
            origin: origin(ObjectKind::Issue, "9"),
            repository: origin(ObjectKind::Repository, "1"),
            number: 1,
            title: "T".into(),
            body: None,
            author: Actor {
                instance: "github".into(),
                id: 1,
                login: "ada".into(),
                url: "https://github.com/ada".into(),
                kind: ActorKind::User,
            },
            state: IssueState::Open,
            close_reason: None,
            closed_by: None,
            created_at: at,
            updated_at: at,
            closed_at: None,
            locked,
            lock_reason: reason,
            assignees: Vec::new(),
            labels: Vec::new(),
            milestone: None,
            issue_type: None,
            reactions: Vec::new(),
        }
    }

    #[test]
    fn under_the_protection_every_copy_is_locked_with_the_signposting_reason() {
        // No reason: the destination connector gives the signposting text.
        for source in [issue(false, None), issue(true, Some(LockReason::TooHeated))] {
            assert_eq!(issue_lock(&source, true), (true, None));
        }
    }

    #[test]
    fn with_the_protection_off_a_copy_is_locked_as_its_source_with_its_reason() {
        assert_eq!(issue_lock(&issue(false, None), false), (false, None));
        assert_eq!(
            issue_lock(&issue(false, Some(LockReason::Spam)), false),
            (false, None)
        );
        for reason in [
            LockReason::OffTopic,
            LockReason::TooHeated,
            LockReason::Resolved,
            LockReason::Spam,
        ] {
            assert_eq!(
                issue_lock(&issue(true, Some(reason)), false),
                (true, Some(reason))
            );
        }
        // Locked with no reason: the signposting text, as under the protection.
        assert_eq!(issue_lock(&issue(true, None), false), (true, None));
    }
}
