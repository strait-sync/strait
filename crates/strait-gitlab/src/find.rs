// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `find`: what Strait may have written in a group, or in one replica of it (GL-43). GitLab's
//! listings and its searches only narrow it down: anyone can copy a marker into a text of
//! theirs, or push one, so each is checked here, where Strait puts it, and so is the author
//! where one matters.
//!
//! With Owner, Strait gives an issue and a comment their source's dates (GL-21, GL-26), and
//! GitLab then dates a note's last update the same: neither says when a copy was made. An
//! issue's last update does, which is never before it was created, nor, but for a minute, before
//! its last note was made; so does a note's event, once GitLab wrote it.

use std::collections::{BTreeMap, BTreeSet};

use gitlab::api::projects::Project as GetProject;
use gitlab::api::projects::repository::commits::Commit as GetCommit;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use strait_sdk::marker;
use strait_sdk::model::{ObjectKind, Origin};
use strait_sdk::protocol::{
    Candidate, CandidatesFound, CopyKey, Find, FindFilter, NamespaceKind, Outcome, ReplicaKey,
    ReplicaObject, ReportReason, ReportedReplica, Unreadable,
};

use crate::client::Client;
use crate::labels::Label;
use crate::listing::Listing;
use crate::milestones::Milestone;
use crate::outcome::Refusal;
use crate::probe::Groups;
use crate::projects::{Project, id_of};
use crate::read::not_found_or_no_access;
use crate::repositories::built;
use crate::{comments, issues, labels, milestones};

/// How long before a note GitLab may have dated its issue's last update: it dates one for its
/// notes once a minute at most. Twice that, for clocks that differ.
const NOTED: SignedDuration = SignedDuration::from_mins(2);

/// How far back the day is that events are asked for after, which GitLab leaves out whole: it
/// ends in the instance's time zone, up to half a day after it does in UTC.
const EVENT_DAYS: SignedDuration = SignedDuration::from_hours(48);

/// What GitLab's links to a project's tags hold between the project's path and the tag.
const TAGS: &str = "/-/tags/";

pub(crate) async fn find(
    client: &Client,
    groups: &Groups,
    arguments: Find,
) -> Result<CandidatesFound, Outcome> {
    if arguments.namespace.kind != NamespaceKind::Organization {
        return Err(Outcome::refused(
            "a group: GitLab replicas are projects of one",
        ));
    }
    let (kind, filter) = (arguments.kind, arguments.filter.clone());
    let mut finder = Finder {
        client,
        groups,
        arguments,
        places: BTreeMap::new(),
    };
    match (kind, filter) {
        (ObjectKind::Repository, FindFilter::CreatedBySelfSince { since }) => {
            finder.replicas_since(since).await
        }
        (ObjectKind::Repository, FindFilter::Path { name }) => finder.replica_at(&name).await,
        (ObjectKind::Issue, FindFilter::CreatedBySelfSince { since }) => {
            let mut texts = Vec::new();
            for account in finder.accounts() {
                let by = [
                    ("author_id", account.to_string()),
                    ("updated_after", since.to_string()),
                ];
                let mut held = finder.issues(by).await?;
                held.retain(|issue| finder.is_ours(&issue.author));
                texts.extend(held.into_iter().map(Text::from));
            }
            finder.marked(texts).await
        }
        (ObjectKind::Issue, FindFilter::ActivitySince { since }) => {
            let held = finder
                .issues([("updated_after", since.to_string())])
                .await?;
            finder.marked(held.into_iter().map(Text::from)).await
        }
        (ObjectKind::Issue, FindFilter::OriginMarker { origin }) => {
            let by = [
                ("search", quoted(&origin)),
                ("in", "description".to_string()),
            ];
            let held = finder.issues(by).await?.into_iter().map(Text::from);
            finder.holding(held, &origin).await
        }
        (ObjectKind::Comment, FindFilter::CreatedBySelfSince { since }) => {
            let notes = match &finder.arguments.replica {
                Some(replica) => finder.written_since(replica, since).await?,
                None => finder.commented_since(since).await?,
            };
            finder.marked(texts(notes)?).await
        }
        (ObjectKind::Comment, FindFilter::ActivitySince { since }) => {
            let notes = finder.notes_updated_since(since).await?;
            finder.marked(texts(notes)?).await
        }
        (ObjectKind::Comment, FindFilter::OriginMarker { origin }) => {
            let notes = finder.notes_with(&origin).await?;
            finder.holding(texts(notes)?, &origin).await
        }
        (ObjectKind::Release, FindFilter::CreatedBySelfSince { since }) => {
            finder.releases_since(since).await
        }
        (ObjectKind::Label, FindFilter::CreatedBySelfSince { .. }) => finder.labels().await,
        (ObjectKind::Milestone, FindFilter::CreatedBySelfSince { since }) => {
            finder.milestones_since(since).await
        }
        _ => Err(Outcome::refused(format!("a find of {kind} so"))),
    }
}

/// An account, as what it wrote names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
struct Author {
    id: u64,
}

/// An issue, as a listing or a search of them answers it.
#[derive(Debug, Clone, Deserialize)]
struct Issue {
    id: u64,
    iid: u64,
    project_id: u64,
    description: Option<String>,
    author: Option<Author>,
}

/// A note, as a listing, a search or an event of one answers it.
#[derive(Debug, Clone, Deserialize)]
struct Note {
    id: u64,
    body: String,
    /// None on what no project holds: an epic, a personal snippet.
    project_id: Option<u64>,
    author: Option<Author>,
    /// What it is on: an issue, a merge request, a commit or a snippet.
    noteable_type: Option<String>,
    noteable_iid: Option<u64>,
    updated_at: Timestamp,
    /// Whether GitLab wrote it, when a label is added say.
    system: bool,
}

/// What an account did, once.
#[derive(Debug, Clone, Deserialize)]
struct Event {
    id: u64,
    created_at: Timestamp,
    /// None once it is deleted.
    note: Option<Note>,
}

/// A release, as its listings answer it. Only its links say which project it is of.
#[derive(Debug, Clone, Deserialize)]
struct Release {
    tag_name: String,
    description: Option<String>,
    /// When GitLab made it, which nothing sets; `released_at` is its source's.
    created_at: Timestamp,
    author: Option<Author>,
    tag_path: Option<String>,
}

/// A milestone, with when GitLab made it, which nothing sets.
#[derive(Debug, Clone, Deserialize)]
struct Dated {
    #[serde(flatten)]
    milestone: Milestone,
    created_at: Timestamp,
}

/// A project of the group, and who created it.
#[derive(Debug, Clone, Deserialize)]
struct Created {
    #[serde(flatten)]
    project: Project,
    created_at: Timestamp,
    creator_id: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
struct Commit {
    message: String,
}

/// Which of a project's features hold issues and merge requests, the two a milestone is for.
#[derive(Debug, Clone, Deserialize)]
struct Trackers {
    issues_access_level: Option<String>,
    merge_requests_access_level: Option<String>,
}

/// A text that may be a copy's body: its project's id, its copy and itself.
struct Text {
    project: u64,
    copy: CopyKey,
    body: String,
}

impl From<Issue> for Text {
    fn from(issue: Issue) -> Self {
        Text {
            project: issue.project_id,
            copy: CopyKey {
                key: issue.id.to_string(),
                number: Some(issue.iid),
            },
            body: issue.description.unwrap_or_default(),
        }
    }
}

/// The texts of the notes that people and Strait wrote on a project's issues, each by its
/// issue's `iid`, under which alone GitLab finds it again.
fn texts(notes: Vec<Note>) -> Result<Vec<Text>, Outcome> {
    let on_issues = notes.into_iter().filter_map(|note| {
        let on_issue = !note.system && note.noteable_type.as_deref() == Some("Issue");
        let project = note.project_id.filter(|_| on_issue)?;
        Some((project, note))
    });
    let texts = on_issues.map(|(project, note)| {
        let number = note.noteable_iid.ok_or_else(|| Unreadable::MissingField {
            field: "noteable_iid".into(),
        })?;
        Ok(Text {
            project,
            copy: CopyKey {
                key: note.id.to_string(),
                number: Some(number),
            },
            body: note.body,
        })
    });
    texts.collect()
}

/// The issues a note may have been made on since: each updated since, or a little before.
fn noted(since: Timestamp) -> (&'static str, String) {
    let noted = since.checked_sub(NOTED).unwrap_or(since);
    ("updated_after", noted.to_string())
}

/// The listing of an issue's notes, without those GitLab writes.
fn notes_of(issue: &Issue) -> Listing {
    let Issue {
        project_id, iid, ..
    } = issue;
    Listing::new(format!("projects/{project_id}/issues/{iid}/notes"))
        .with("activity_filter", "only_comments")
}

/// What an origin's marker is searched by: its words in their order, which GitLab looks for
/// one by one without the quotes.
fn quoted(origin: &Origin) -> String {
    format!("\"{}\"", marker::encode(origin))
}

struct Finder<'a> {
    client: &'a Client,
    groups: &'a Groups,
    arguments: Find,
    /// The replica of each project looked up, by its id or its path: none for a project that
    /// isn't one of the group's own.
    places: BTreeMap<String, Option<ReplicaKey>>,
}

impl Finder<'_> {
    fn accounts(&self) -> Vec<u64> {
        let accounts = self.arguments.accounts.iter();
        accounts.map(|account| account.id).collect()
    }

    fn is_ours(&self, author: &Option<Author>) -> bool {
        author.is_some_and(|author| self.accounts().contains(&author.id))
    }

    /// The group's id. One out of sight is `no_access`: an answer of nothing found would have
    /// its copies made again (GL-41).
    async fn group(&self) -> Result<u64, Outcome> {
        let login = &self.arguments.namespace.login;
        match self.groups.id(self.client, login).await {
            Err(Outcome::NotFound) => Err(Outcome::NoAccess),
            group => group,
        }
    }

    /// The listing of `what` in the replica asked for, or else in the whole group.
    async fn held(&self, what: &str) -> Result<Listing, Outcome> {
        Ok(Listing::new(match &self.arguments.replica {
            Some(replica) => format!("projects/{}/{what}", id_of(replica)?),
            None => format!("groups/{}/{what}", self.group().await?),
        }))
    }

    /// What a listing of the replica asked for, or of the group, failed with (GL-41). Its `404`
    /// is never a copy's: the engine named none.
    async fn unlisted(&self, refusal: Refusal) -> Outcome {
        let Outcome::NotFound = refusal.outcome else {
            return refusal.into();
        };
        let Some(replica) = &self.arguments.replica else {
            return Outcome::NoAccess;
        };
        match not_found_or_no_access(self.client, replica).await {
            Outcome::NotFound => Outcome::refused("a listing of what a replica holds"),
            outcome => outcome,
        }
    }

    /// The issues `by` says, of every project of the group, archived ones too. The oldest
    /// first, so that one created meanwhile moves none to a page already read.
    async fn issues(
        &self,
        by: impl IntoIterator<Item = (&'static str, String)>,
    ) -> Result<Vec<Issue>, Outcome> {
        let mut listing = self
            .held("issues")
            .await?
            .with("scope", "all")
            .with("state", "all")
            .with("order_by", "created_at")
            .with("sort", "asc");
        if self.arguments.replica.is_none() {
            listing = listing.with("non_archived", false);
        }
        for (name, value) in by {
            listing = listing.with(name, value);
        }
        let issues = listing.entries(self.client, |issue: &Issue| issue.id, |_| false);
        match issues.await {
            Ok(issues) => Ok(issues),
            Err(refusal) => Err(self.unlisted(refusal).await),
        }
    }

    /// The notes Strait's accounts made since in the whole group, by their events: each is dated
    /// by itself, but may come after its note. An account that is gone has none.
    async fn commented_since(&self, since: Timestamp) -> Result<Vec<Note>, Outcome> {
        let day = since.checked_sub(EVENT_DAYS).unwrap_or(Timestamp::MIN);
        let day = day.to_zoned(TimeZone::UTC).date();
        let mut notes = Vec::new();
        for account in self.accounts() {
            let events = Listing::new(format!("users/{account}/events"))
                .with("action", "commented")
                .with("after", day)
                .with("sort", "desc")
                .entries(
                    self.client,
                    |event: &Event| event.id,
                    |event| event.created_at < since,
                );
            let events = match events.await {
                Err(refusal) if refusal.outcome == Outcome::NotFound => continue,
                events => events?,
            };
            let events = events.into_iter().filter(|event| event.created_at >= since);
            notes.extend(events.filter_map(|event| event.note));
        }
        Ok(notes)
    }

    /// The notes of Strait's accounts on the issues of `replica` that one may have been made on
    /// since. GitLab writes a note's event after its answer, in a job of its own: right after a
    /// crash, one that landed may have none yet. It updates the issue with the note itself.
    ///
    /// Neither of a note's dates says when it was made, so every one is answered, older ones
    /// too.
    async fn written_since(
        &self,
        replica: &ReplicaKey,
        since: Timestamp,
    ) -> Result<Vec<Note>, Outcome> {
        let mut notes = Vec::new();
        for issue in self.issues([noted(since)]).await? {
            let listing = notes_of(&issue)
                .with("order_by", "created_at")
                .with("sort", "asc");
            let held = listing.entries(self.client, |note: &Note| note.id, |_| false);
            match held.await {
                Err(refusal) if refusal.outcome == Outcome::NotFound => {
                    match not_found_or_no_access(self.client, replica).await {
                        // Deleted since it was listed, and its notes with it.
                        Outcome::NotFound => {}
                        outcome => return Err(outcome),
                    }
                }
                held => notes.extend(held?.into_iter().filter(|note| self.is_ours(&note.author))),
            }
        }
        Ok(notes)
    }

    /// The notes updated since, of each issue that was. Every issue's, whatever its body holds:
    /// a person may have taken the marker out of one Strait commented on.
    async fn notes_updated_since(&mut self, since: Timestamp) -> Result<Vec<Note>, Outcome> {
        let mut notes = Vec::new();
        for issue in self.issues([noted(since)]).await? {
            if self.place(issue.project_id.to_string()).await?.is_none() {
                continue;
            }
            let held = notes_of(&issue)
                .with("order_by", "updated_at")
                .with("sort", "desc")
                .entries(
                    self.client,
                    |note: &Note| note.id,
                    |note| note.updated_at < since,
                );
            match held.await {
                // The issue was listed right before: it was deleted since.
                Err(refusal) if refusal.outcome == Outcome::NotFound => {}
                held => notes.extend(held?.into_iter().filter(|note| note.updated_at >= since)),
            }
        }
        Ok(notes)
    }

    /// The notes a search of an origin's marker finds. A group's own search of notes takes
    /// Premium, so each project is searched.
    async fn notes_with(&self, origin: &Origin) -> Result<Vec<Note>, Outcome> {
        let mut notes = Vec::new();
        for replica in self.replicas().await? {
            let search = Listing::new(format!("projects/{}/search", id_of(&replica)?))
                .with("scope", "notes")
                .with("search", quoted(origin));
            let found = search.entries(self.client, |note: &Note| note.id, |_| false);
            notes.extend(self.in_project(&replica, found.await).await?);
        }
        Ok(notes)
    }

    /// The projects of the group itself, the newest first, down to those created before `since`.
    async fn projects(&self, since: Option<Timestamp>) -> Result<Vec<Created>, Outcome> {
        let older = |created: &Created| since.is_some_and(|since| created.created_at < since);
        let listing = Listing::new(format!("groups/{}/projects", self.group().await?))
            .with("include_subgroups", false)
            .with("with_shared", false)
            .with("order_by", "created_at")
            .with("sort", "desc");
        let projects = listing.entries(self.client, |held: &Created| held.project.id, older);
        let mut projects = match projects.await {
            Ok(projects) => projects,
            // Not the replica's asked for, if one is.
            Err(refusal) if refusal.outcome == Outcome::NotFound => return Err(Outcome::NoAccess),
            Err(refusal) => return Err(refusal.into()),
        };
        projects.retain(|held| !older(held) && !held.project.pending_deletion());
        Ok(projects)
    }

    /// The replica asked for, or else every project of the group.
    async fn replicas(&self) -> Result<Vec<ReplicaKey>, Outcome> {
        if let Some(replica) = &self.arguments.replica {
            return Ok(vec![replica.clone()]);
        }
        let projects = self.projects(None).await?.into_iter();
        Ok(projects.map(|held| held.project.key()).collect())
    }

    /// What a listing of one project answered: nothing of one that is gone since the group's
    /// was read.
    async fn in_project<T>(
        &self,
        replica: &ReplicaKey,
        listed: Result<Vec<T>, Refusal>,
    ) -> Result<Vec<T>, Outcome> {
        match listed {
            Err(refusal) if refusal.outcome == Outcome::NotFound => {
                match not_found_or_no_access(self.client, replica).await {
                    Outcome::NoAccess if self.arguments.replica.is_none() => Ok(Vec::new()),
                    Outcome::NotFound => Err(Outcome::refused("a listing of what a replica holds")),
                    outcome => Err(outcome),
                }
            }
            listed => Ok(listed?),
        }
    }

    /// The replica a project is, looked up once, by its id or by its path in full. None for a
    /// project of a subgroup, one being deleted and one that is gone, or for any but the
    /// replica asked for.
    async fn place(&mut self, project: String) -> Result<Option<ReplicaKey>, Outcome> {
        if let Some(asked) = &self.arguments.replica {
            return Ok(Some(asked.clone()).filter(|asked| asked.key == project));
        }
        if let Some(place) = self.places.get(&project) {
            return Ok(place.clone());
        }
        let get = GetProject::builder().project(project.as_str()).build();
        let place = match self.client.get::<Project, _>(&built(get)?).await {
            Ok(held) if self.is_replica(&held) => Some(held.key()),
            Ok(_) => None,
            Err(refusal) if refusal.outcome == Outcome::NotFound => None,
            Err(refusal) => return Err(refusal.into()),
        };
        self.places.insert(project, place.clone());
        Ok(place)
    }

    /// Whether a project is one of the group itself, and stays there.
    fn is_replica(&self, project: &Project) -> bool {
        self.is_group(&project.namespace.full_path) && !project.pending_deletion()
    }

    fn is_group(&self, path: &str) -> bool {
        path.eq_ignore_ascii_case(&self.arguments.namespace.login)
    }

    /// Those of the texts that hold a marker where Strait's header does, each with its origin.
    async fn marked(
        &mut self,
        texts: impl IntoIterator<Item = Text>,
    ) -> Result<CandidatesFound, Outcome> {
        let mut found = CandidatesFound::default();
        for text in texts {
            let Some(origin) = marker::in_body(&text.body) else {
                continue;
            };
            if let Some(replica) = self.place(text.project.to_string()).await? {
                found.candidates.push(Candidate {
                    copy: Some(text.copy),
                    object: None,
                    origin: Some(origin),
                    replica,
                });
            }
        }
        Ok(found)
    }

    /// Those of the texts a search found that are the copies of `origin`, each fetched, since
    /// what a search answers may be of before (ADR 0006).
    async fn holding(
        &mut self,
        texts: impl IntoIterator<Item = Text>,
        origin: &Origin,
    ) -> Result<CandidatesFound, Outcome> {
        let mut found = self.marked(texts).await?;
        let mut candidates = Vec::new();
        for candidate in std::mem::take(&mut found.candidates) {
            let Some(copy) = candidate.copy.clone() else {
                continue;
            };
            if candidate.origin.as_ref() != Some(origin) {
                continue;
            }
            let replica = &candidate.replica;
            let read = match self.arguments.kind {
                ObjectKind::Issue => issues::read(self.client, replica, copy)
                    .await
                    .map(|issue| issue.body),
                _ => comments::read(self.client, replica, copy)
                    .await
                    .map(|comment| comment.body),
            };
            match read {
                Ok(body) if marker::in_body(&body).as_ref() == Some(origin) => {
                    candidates.push(candidate);
                }
                Ok(_) | Err(Outcome::NotFound) => {}
                Err(outcome) => return Err(outcome),
            }
        }
        found.candidates = candidates;
        Ok(found)
    }

    /// The releases Strait's accounts made since, by their marker and their author. A group's
    /// come by the date their source has, so that listing is read whole, and only a link of
    /// each says its project; one replica's come by their own.
    async fn releases_since(&mut self, since: Timestamp) -> Result<CandidatesFound, Outcome> {
        let mut listing = self.held("releases").await?;
        let dated = self.arguments.replica.is_some();
        if dated {
            listing = listing.with("order_by", "created_at").with("sort", "desc");
        }
        let releases = listing.entries(
            self.client,
            |release: &Release| {
                let (path, tag) = (&release.tag_path, &release.tag_name);
                (path.clone(), tag.clone(), release.created_at)
            },
            |release| dated && release.created_at < since,
        );
        let releases = match releases.await {
            Ok(releases) => releases,
            Err(refusal) => return Err(self.unlisted(refusal).await),
        };
        let mut found = CandidatesFound::default();
        for release in releases {
            let origin = marker::in_body(release.description.as_deref().unwrap_or_default());
            if origin.is_none() || release.created_at < since || !self.is_ours(&release.author) {
                continue;
            }
            let replica = match &self.arguments.replica {
                Some(replica) => Some(replica.clone()),
                None => {
                    let path = self.project_of(&release)?;
                    match path.rsplit_once('/') {
                        Some((group, _)) if self.is_group(group) => self.place(path).await?,
                        _ => None,
                    }
                }
            };
            if let Some(replica) = replica {
                found.candidates.push(Candidate {
                    copy: Some(CopyKey {
                        key: format!("{}/{}", replica.key, release.tag_name),
                        number: None,
                    }),
                    object: None,
                    origin,
                    replica,
                });
            }
        }
        Ok(found)
    }

    /// The path in full of the project a release is of, from the path of its tag's page, which
    /// holds the instance's own too. Left out without a word, it would be created again.
    fn project_of(&self, release: &Release) -> Result<String, Outcome> {
        let path = release.tag_path.as_deref();
        let path = path.and_then(|path| path.split_once(TAGS));
        let project = path.and_then(|(path, _)| {
            let root = self.client.under([]);
            path.strip_prefix(root.path().trim_end_matches('/'))
        });
        match project {
            Some(project) => Ok(project.trim_start_matches('/').to_string()),
            None => Err(Outcome::Incomplete {
                reason: "a release of the group's names no project".into(),
                fields: Vec::new(),
            }),
        }
    }

    /// The labels of each replica's own, which GitLab says neither the author nor the date of.
    async fn labels(&self) -> Result<CandidatesFound, Outcome> {
        let mut found = CandidatesFound::default();
        for replica in self.replicas().await? {
            let listing = labels::listing(id_of(&replica)?);
            let held = listing.entries(self.client, |label: &Label| label.id, |_| false);
            let held = self.tracked(&replica, held.await).await?;
            for label in held.into_iter().filter(Label::is_own) {
                let (id, object) = (label.id, ReplicaObject::Label(label.copy()));
                found.candidates.push(unmarked(&replica, id, object));
            }
        }
        Ok(found)
    }

    /// The milestones made since of each replica's own, which GitLab doesn't say the author of.
    async fn milestones_since(&self, since: Timestamp) -> Result<CandidatesFound, Outcome> {
        let mut found = CandidatesFound::default();
        for replica in self.replicas().await? {
            let listing = milestones::listing(id_of(&replica)?);
            let held = listing.entries(self.client, |held: &Dated| held.milestone.id, |_| false);
            let held = self.tracked(&replica, held.await).await?;
            for held in held.into_iter().filter(|held| held.created_at >= since) {
                let (id, object) = (
                    held.milestone.id,
                    ReplicaObject::Milestone(held.milestone.copy()),
                );
                found.candidates.push(unmarked(&replica, id, object));
            }
        }
        Ok(found)
    }

    /// The labels or the milestones a project's listing answered. GitLab refuses to list those
    /// of a project with neither issues nor merge requests, which has none.
    async fn tracked<T>(
        &self,
        replica: &ReplicaKey,
        listed: Result<Vec<T>, Refusal>,
    ) -> Result<Vec<T>, Outcome> {
        if let Err(refusal) = &listed
            && matches!(refusal.outcome, Outcome::Refused { .. })
        {
            let get = GetProject::builder().project(id_of(replica)?).build();
            let held: Trackers = self.client.get(&built(get)?).await?;
            let off = |level: &Option<String>| level.as_deref() == Some("disabled");
            if off(&held.issues_access_level) && off(&held.merge_requests_access_level) {
                return Ok(Vec::new());
            }
        }
        self.in_project(replica, listed).await
    }

    async fn replicas_since(&self, since: Timestamp) -> Result<CandidatesFound, Outcome> {
        self.recognised(self.projects(Some(since)).await?).await
    }

    /// The project at a path of the group. GitLab answers at the path a project left too, by a
    /// redirect: that one isn't there.
    async fn replica_at(&self, name: &str) -> Result<CandidatesFound, Outcome> {
        let login = &self.arguments.namespace.login;
        let get = GetProject::builder()
            .project(format!("{login}/{name}"))
            .build();
        let held = match self.client.get::<Created, _>(&built(get)?).await {
            Ok(held) => Some(held).filter(|held| {
                self.is_replica(&held.project) && held.project.path.eq_ignore_ascii_case(name)
            }),
            Err(refusal) if refusal.outcome == Outcome::NotFound => {
                if !self.groups.seen(self.client, login).await? {
                    return Err(Outcome::NoAccess);
                }
                None
            }
            Err(refusal) => return Err(refusal.into()),
        };
        self.recognised(held).await
    }

    /// Which projects are replicas: those one of Strait's accounts created that hold a
    /// repository's marker. One with either alone is reported, for a person to confirm, and one
    /// with neither is a person's.
    async fn recognised(
        &self,
        projects: impl IntoIterator<Item = Created>,
    ) -> Result<CandidatesFound, Outcome> {
        let accounts: BTreeSet<u64> = self.accounts().into_iter().collect();
        let mut found = CandidatesFound::default();
        for held in projects {
            let replica = held.project.key();
            let asked = self.arguments.replica.as_ref();
            if asked.is_some_and(|asked| asked.key != replica.key) {
                continue;
            }
            let origin = self.marker_of(held.project.id).await?;
            let ours = held.creator_id.is_some_and(|id| accounts.contains(&id));
            let reason = match (&origin, ours) {
                (Some(_), true) => {
                    found.candidates.push(Candidate {
                        copy: None,
                        object: None,
                        origin,
                        replica,
                    });
                    continue;
                }
                (Some(_), false) => ReportReason::Unattributed,
                (None, true) => ReportReason::Unmarked,
                (None, false) => continue,
            };
            found.reported.push(ReportedReplica {
                replica,
                reason,
                origin,
            });
        }
        Ok(found)
    }

    /// The origin a project's marker ref holds (GIT-20): none in an empty repository, which
    /// GitLab answers as it does for a ref that isn't there.
    async fn marker_of(&self, project: u64) -> Result<Option<Origin>, Outcome> {
        let get = GetCommit::builder()
            .project(project)
            .commit(marker::REPLICA_REF)
            .stats(false)
            .build();
        match self.client.get::<Commit, _>(&built(get)?).await {
            Ok(commit) => Ok(marker::decode(&commit.message)
                .filter(|origin| origin.kind == ObjectKind::Repository)),
            Err(refusal) if refusal.outcome == Outcome::NotFound => Ok(None),
            Err(refusal) => Err(refusal.into()),
        }
    }
}

/// A label or a milestone, which carries no marker: its fields tell the engine what it is.
fn unmarked(replica: &ReplicaKey, id: u64, object: ReplicaObject) -> Candidate {
    Candidate {
        copy: Some(CopyKey {
            key: id.to_string(),
            number: None,
        }),
        object: Some(object),
        origin: None,
        replica: replica.clone(),
    }
}
