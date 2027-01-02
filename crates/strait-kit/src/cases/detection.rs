// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! What a source's changes show as: KIT-C2.

use strait_sdk::model::{ObjectKind, Origin, Relation, RelationKind, Snapshot};
use strait_sdk::protocol::{
    Cursor, CursorNow, Detection, IssueRelations, Keys, Known, KnownCount, List, Listed, Namespace,
    ObjectKey, Outcome, Parse, Read, ReadObject, RelationEnd, RepositoryEventKind, RepositoryPath,
    SourceText, Target, TextKind,
};

use super::{README, World};
use crate::report::{Checked, Flaw, Parts, ensure};
use crate::stage::{Change, Made, Push, Tag};
use crate::subject::Party;

/// A source repository of the run, and how far its namespace was read.
pub(super) struct Watched {
    repository: Origin,
    pub(super) path: RepositoryPath,
    detection: Detection,
}

/// An issue of a source repository.
struct SourceIssue {
    number: u64,
    origin: Origin,
}

/// What a sweep must say of a change.
#[derive(Clone, Copy)]
enum Flagged {
    Changed(ObjectKind),
    Event(RepositoryEventKind),
}

impl World<'_> {
    /// KIT-C2.
    pub(super) async fn detection(&self, parts: &mut Parts) {
        if let Err(flaw) = self.source() {
            return parts.add("a source's changes", Err(flaw));
        }
        let main = std::iter::once(self.main());
        for party in main.chain(&self.subject.others) {
            parts.add("the probe of a credential", self.probed(party).await);
        }
        let watched = self.watched("source").await;
        let Some(mut watched) = parts.needs("a source repository", watched) else {
            return;
        };
        let issue = self.issue_changes(parts, &mut watched).await;
        self.collection_changes(parts, &mut watched).await;
        if let Some(issue) = issue {
            let moved = self.issue_left(&mut watched, &issue).await;
            parts.add("an issue's transfer and its deletion", moved);
        }
        let quiet = self.nothing_new(&mut watched).await;
        parts.add("a second pass", quiet);
        self.repository_changes(parts, watched).await;
    }

    /// The account and the expiry a credential's probe reports.
    async fn probed(&self, party: &Party) -> Checked {
        let probe = party.probe(&self.subject.namespace).await?;
        ensure(
            probe.account.id != 0 && !probe.account.login.is_empty(),
            "the probe reports no account",
        )?;
        ensure(
            probe.namespace.is_some(),
            "the probe doesn't find the kit's namespace",
        )?;
        ensure(
            probe.expires_at.is_some() == party.expires,
            "the probe reports no expiry of a credential that has one, or one it hasn't",
        )
    }

    /// A repository a person made, swept once.
    pub(super) async fn watched(&self, name: &str) -> Result<Watched, Flaw> {
        let path = self.path(name);
        let stage = &self.subject.stage;
        let made = stage.create_repository(&path).await?;
        stage.settle().await;
        let namespace = &self.subject.namespace;
        let first = self.sweep(namespace, None).await?;
        let mut held = first.repositories.iter();
        ensure(
            held.any(|held| held.repository.origin.key == made.key),
            "the sweep doesn't return a repository of the namespace",
        )?;
        Ok(Watched {
            repository: self.source_origin(ObjectKind::Repository, &first, &made.key)?,
            path,
            detection: first,
        })
    }

    /// The origin of an object of the source, on the instance the connector says it is.
    fn source_origin(
        &self,
        kind: ObjectKind,
        detection: &Detection,
        key: &str,
    ) -> Result<Origin, Flaw> {
        let swept = detection.repositories.first();
        let swept = swept.ok_or_else(|| Flaw::failed("the sweep returns no repository"))?;
        Ok(Origin {
            instance: swept.repository.origin.instance.clone(),
            kind,
            key: key.to_string(),
        })
    }

    async fn sweep(
        &self,
        namespace: &Namespace,
        last: Option<&Detection>,
    ) -> Result<Detection, Outcome> {
        let counted = last.into_iter().flat_map(|last| &last.repositories);
        let counts = counted.filter_map(|swept| {
            Some(KnownCount {
                repository: swept.repository.origin.key.clone(),
                kind: ObjectKind::Issue,
                count: swept.issue_count?,
            })
        });
        let known = Known {
            counts: counts.collect(),
            collections_due: Some(true),
            relations_due: Some(true),
        };
        let cursor = last.map(|last| &last.cursor);
        self.main()
            .connector
            .detect(namespace, cursor, &known)
            .await
    }

    /// Makes a change, and has the next sweep flag it.
    async fn flagged(
        &self,
        watched: &mut Watched,
        change: Change<'_>,
        flags: Flagged,
    ) -> Result<Made, Flaw> {
        let made = self.subject.stage.change(&watched.path, change).await?;
        self.sees(watched, flags).await?;
        Ok(made)
    }

    /// Has the next sweep flag what was done: the issues it names, where it names some.
    async fn sees(&self, watched: &mut Watched, flags: Flagged) -> Result<Vec<String>, Flaw> {
        let namespace = &self.subject.namespace;
        let next = self.sweep(namespace, Some(&watched.detection)).await?;
        let of = &watched.repository.key;
        let mut named = Vec::new();
        let flagged = match flags {
            Flagged::Changed(kind) => {
                let of_kind = next
                    .changed
                    .iter()
                    .filter(|changed| changed.repository == *of && changed.kind == kind);
                let changed: Vec<_> = of_kind.collect();
                named.extend(changed.iter().flat_map(|changed| changed.issues.clone()));
                !changed.is_empty()
            }
            Flagged::Event(kind) => next
                .events
                .iter()
                .any(|event| event.repository == *of && event.kind == kind),
        };
        watched.detection = next;
        self.subject.stage.settle().await;
        // What the window of that sweep still held is passed over here, not by the next change.
        watched.detection = self.sweep(namespace, Some(&watched.detection)).await?;
        ensure(flagged, "the sweep doesn't flag it")?;
        Ok(named)
    }

    fn list_of(&self, watched: &Watched, kind: ObjectKind, cursor: Option<Cursor>) -> List {
        List {
            cursor,
            issues: Vec::new(),
            kind,
            path: watched.path.clone(),
            repository: watched.repository.clone(),
        }
    }

    pub(super) async fn listed(
        &self,
        watched: &Watched,
        kind: ObjectKind,
        cursor: Option<Cursor>,
    ) -> Result<Listed, Outcome> {
        let list = self.list_of(watched, kind, cursor);
        self.main().connector.list(list).await
    }

    async fn read(
        &self,
        watched: &Watched,
        origin: Origin,
        issue: Option<&SourceIssue>,
    ) -> Result<ReadObject, Outcome> {
        let read = self.read_of(watched, origin, issue);
        self.main().connector.read(read).await
    }

    fn read_of(&self, watched: &Watched, origin: Origin, issue: Option<&SourceIssue>) -> Read {
        let of_comment = origin.kind == ObjectKind::Comment;
        Read {
            comments: None,
            number: issue.map(|issue| issue.number),
            parent: issue
                .map(|issue| issue.origin.clone())
                .filter(|_| of_comment),
            path: watched.path.clone(),
            repository: Some(watched.repository.clone()),
            origin,
        }
    }

    async fn read_issue(
        &self,
        watched: &Watched,
        issue: &SourceIssue,
    ) -> Result<ReadObject, Outcome> {
        self.read(watched, issue.origin.clone(), Some(issue)).await
    }

    /// An issue's key as the repository's are listed, alone or as the reconciliation pass has
    /// them.
    async fn issue_key(
        &self,
        watched: &Watched,
        key: &str,
        reconciling: bool,
    ) -> Result<Option<ObjectKey>, Flaw> {
        let keys = Keys {
            kind: ObjectKind::Issue,
            path: watched.path.clone(),
            reconciling: Some(reconciling),
            repository: watched.repository.clone(),
        };
        let found = self.main().connector.keys(keys).await?;
        Ok(found.keys.into_iter().find(|held| held.key == key))
    }

    /// Issues, comments, an attachment and a relation: one issue stays, with its number.
    async fn issue_changes(&self, parts: &mut Parts, watched: &mut Watched) -> Option<SourceIssue> {
        let opened = self.issue_opened(watched).await;
        let issue = parts.needs("an issue", opened)?;
        parts.add("an issue", Ok(()));
        let edited = self.issue_edited(watched, &issue).await;
        parts.add("an issue's edit", edited);
        let commented = self.commented(watched, &issue).await;
        parts.add("a comment", commented);
        let attached = self.attached(watched, &issue).await;
        parts.add("an attachment", attached);
        let related = self.related(watched, &issue).await;
        parts.add("a relation", related);
        Some(issue)
    }

    async fn issue_opened(&self, watched: &mut Watched) -> Result<SourceIssue, Flaw> {
        let now = CursorNow {
            kind: ObjectKind::Issue,
            path: watched.path.clone(),
            repository: watched.repository.clone(),
        };
        let now = self.main().connector.cursor_now(now).await?;
        let open = Change::OpenIssue {
            title: "Kit issue",
            body: "What a person writes.",
        };
        let made = self
            .flagged(watched, open, Flagged::Changed(ObjectKind::Issue))
            .await?;
        let origin = self.source_origin(ObjectKind::Issue, &watched.detection, &made.key)?;
        let listed = self.listed(watched, ObjectKind::Issue, Some(now)).await?;
        let found = listed.snapshots.iter().find_map(|snapshot| match snapshot {
            Snapshot::Issue(found) if found.origin == origin => Some(found),
            _ => None,
        });
        let found = found.ok_or_else(|| Flaw::failed("the listing doesn't return it"))?;
        ensure(found.title == "Kit issue", "it is listed otherwise")?;
        let issue = SourceIssue {
            number: found.number,
            origin,
        };
        let read = self.read_issue(watched, &issue).await?;
        let same = matches!(read.snapshot, Snapshot::Issue(read) if read.origin == issue.origin);
        ensure(same, "a read returns another object")?;
        let held = self.issue_key(watched, &issue.origin.key, false).await?;
        ensure(held.is_some(), "its key isn't listed")?;
        let held = self.issue_key(watched, &issue.origin.key, true).await?;
        let held = held.ok_or_else(|| Flaw::failed("the pass doesn't list its key"))?;
        let stamped = held.number == Some(issue.number) && held.updated_at.is_some();
        ensure(
            stamped,
            "the pass lists its key with another number or no stamp",
        )?;
        Ok(issue)
    }

    async fn issue_edited(&self, watched: &mut Watched, issue: &SourceIssue) -> Checked {
        let edit = Change::EditIssue {
            number: issue.number,
            title: "Kit issue, edited",
        };
        self.flagged(watched, edit, Flagged::Changed(ObjectKind::Issue))
            .await?;
        let edited = matches!(
            self.read_issue(watched, issue).await?.snapshot,
            Snapshot::Issue(read) if read.title == "Kit issue, edited"
        );
        ensure(edited, "a read returns the issue as it was")
    }

    async fn commented(&self, watched: &mut Watched, issue: &SourceIssue) -> Checked {
        let comment = Change::Comment {
            number: issue.number,
            body: "What a person answers.",
        };
        let made = self
            .flagged(watched, comment, Flagged::Changed(ObjectKind::Issue))
            .await?;
        let body = self.comment_body(watched, &made, issue).await?;
        let with_comments = Read {
            comments: Some(true),
            ..self.read_of(watched, issue.origin.clone(), Some(issue))
        };
        let read = self.main().connector.read(with_comments).await?;
        let found = read.comments.iter().any(|comment| {
            let text = comment.body.as_ref().map(|body| body.text.as_str());
            comment.origin.key == made.key && text == Some(body.as_str())
        });
        ensure(
            found,
            "a read of its issue with its comments doesn't return it",
        )
    }

    /// A comment's body, as the listing and a read of it both return it.
    async fn comment_body(
        &self,
        watched: &Watched,
        made: &Made,
        issue: &SourceIssue,
    ) -> Result<String, Flaw> {
        let comment = self.source_origin(ObjectKind::Comment, &watched.detection, &made.key)?;
        let listed = self.listed(watched, ObjectKind::Issue, None).await?;
        let listed = listed
            .snapshots
            .into_iter()
            .find_map(|snapshot| match snapshot {
                Snapshot::Comment(found) if found.origin == comment => Some(found.body),
                _ => None,
            });
        let listed = listed.ok_or_else(|| Flaw::failed("the listing doesn't return it"))?;
        let read = self.read(watched, comment, Some(issue)).await?;
        let Snapshot::Comment(read) = read.snapshot else {
            return Err(Flaw::failed("a read returns another object"));
        };
        ensure(read.body == listed, "a read and a listing differ")?;
        Ok(read.body.map(|body| body.text).unwrap_or_default())
    }

    async fn attached(&self, watched: &mut Watched, issue: &SourceIssue) -> Checked {
        let attach = Change::Attach {
            number: issue.number,
            file: "kit.png",
            content: PIXEL,
        };
        let made = self
            .flagged(watched, attach, Flagged::Changed(ObjectKind::Issue))
            .await?;
        let text = self.comment_body(watched, &made, issue).await?;
        let parse = Parse {
            repository: watched.path.clone(),
            texts: vec![SourceText {
                kind: TextKind::Body,
                text,
            }],
        };
        let parsed = self.main().connector.parse(parse).await?;
        let mut spans = parsed.iter().flat_map(|parsed| &parsed.spans);
        ensure(
            spans.any(|span| matches!(span.target, Target::Attachment { .. })),
            "the text's attachment isn't recognised",
        )
    }

    async fn related(&self, watched: &mut Watched, issue: &SourceIssue) -> Checked {
        let open = Change::OpenIssue {
            title: "Kit parent",
            body: "What a person writes.",
        };
        let parent = self
            .flagged(watched, open, Flagged::Changed(ObjectKind::Issue))
            .await?;
        let to = Origin {
            key: parent.key.clone(),
            ..issue.origin.clone()
        };
        let parent = self.numbered(parent)?;
        let relate = Change::Relate {
            kind: RelationKind::Parent,
            from: issue.number,
            to: parent,
        };
        self.subject.stage.change(&watched.path, relate).await?;
        let relations = Flagged::Changed(ObjectKind::Relation);
        let named = self.sees(watched, relations).await?;
        let from = issue.origin.clone();
        let relation = Relation::between(RelationKind::Parent, from, to.clone());
        let end = RelationEnd {
            number: parent,
            origin: to,
            path: watched.path.clone(),
            repository: watched.repository.clone(),
        };
        let has_it = |read: &IssueRelations| {
            let named = read.relations.contains(&relation) && read.ends.contains(&end);
            read.issue == issue.origin && named
        };
        let read = self.read_issue(watched, issue).await?;
        ensure(
            read.relations.as_ref().is_some_and(has_it),
            "a read of the issue doesn't return its relation, or where it leads",
        )?;
        let list = List {
            issues: named,
            ..self.list_of(watched, ObjectKind::Relation, None)
        };
        let listed = self.main().connector.list(list).await?;
        ensure(
            listed.relations.iter().any(has_it),
            "the relations of the issues the sweep names don't have it, or where it leads",
        )
    }

    fn numbered(&self, made: Made) -> Result<u64, Flaw> {
        made.number
            .ok_or_else(|| Flaw::failed("the stage gives a new issue no number"))
    }

    /// A label, a milestone, a release and its asset, each listed whole.
    async fn collection_changes(&self, parts: &mut Parts, watched: &mut Watched) {
        let changes = [
            (
                "a label",
                ObjectKind::Label,
                Change::CreateLabel { name: "kit label" },
            ),
            (
                "a milestone",
                ObjectKind::Milestone,
                Change::CreateMilestone {
                    title: "Kit milestone",
                    due: None,
                },
            ),
        ];
        for (name, kind, change) in changes {
            let seen = self.collected(watched, kind, change).await;
            parts.add(name, seen.map(|_| ()));
        }
        let released = self.released(watched).await;
        parts.add("a release and its asset", released);
    }

    async fn collected(
        &self,
        watched: &mut Watched,
        kind: ObjectKind,
        change: Change<'_>,
    ) -> Result<(Made, Snapshot), Flaw> {
        let made = self
            .flagged(watched, change, Flagged::Changed(kind))
            .await?;
        let listed = self.listed(watched, kind, None).await?;
        let mut listed = listed.snapshots.into_iter();
        let found = listed.find(|snapshot| match snapshot {
            Snapshot::Label(found) => found.origin.key == made.key,
            Snapshot::Milestone(found) => found.origin.key == made.key,
            Snapshot::Release(found) => found.origin.key == made.key,
            _ => false,
        });
        let found = found.ok_or_else(|| Flaw::failed("the listing doesn't return it"))?;
        Ok((made, found))
    }

    async fn released(&self, watched: &mut Watched) -> Checked {
        let push = Push {
            files: &README,
            tag: Some(Tag {
                name: "v1",
                tagged_at: None,
            }),
            ..Push::default()
        };
        self.subject.stage.push(&watched.path, push).await?;
        let release = Change::CreateRelease { tag: "v1" };
        let (made, _) = self
            .collected(watched, ObjectKind::Release, release)
            .await?;
        let asset = Change::AddAsset {
            release: &made.key,
            file: "kit.txt",
            content: b"What a person uploads.",
        };
        self.flagged(watched, asset, Flagged::Changed(ObjectKind::Release))
            .await?;
        let listed = self.listed(watched, ObjectKind::Release, None).await?;
        let holds = listed.snapshots.iter().any(|snapshot| {
            matches!(snapshot, Snapshot::Release(release)
                if release.assets.iter().any(|asset| asset.name == "kit.txt"))
        });
        ensure(holds, "the listing doesn't return the asset")
    }

    /// An issue transferred to another repository, then one deleted.
    async fn issue_left(&self, watched: &mut Watched, issue: &SourceIssue) -> Checked {
        let there = self.path("successor");
        self.subject.stage.create_repository(&there).await?;
        let transfer = Change::TransferIssue {
            number: issue.number,
            to: &there.name,
        };
        self.flagged(watched, transfer, Flagged::Changed(ObjectKind::Issue))
            .await?;
        match self.read_issue(watched, issue).await {
            Err(Outcome::Moved { successor }) if successor.path == there => {}
            _ => {
                return Err(Flaw::failed(
                    "a transferred issue's read names no successor",
                ));
            }
        }
        let open = Change::OpenIssue {
            title: "Kit issue to delete",
            body: "What a person writes.",
        };
        let made = self
            .flagged(watched, open, Flagged::Changed(ObjectKind::Issue))
            .await?;
        let gone = SourceIssue {
            origin: self.source_origin(ObjectKind::Issue, &watched.detection, &made.key)?,
            number: self.numbered(made)?,
        };
        let delete = Change::DeleteIssue {
            number: gone.number,
        };
        self.flagged(watched, delete, Flagged::Changed(ObjectKind::Issue))
            .await?;
        let held = self.issue_key(watched, &gone.origin.key, false).await?;
        ensure(held.is_none(), "a deleted issue's key is listed")?;
        let read = self.read_issue(watched, &gone).await;
        let gone = matches!(read, Err(Outcome::NotFound | Outcome::Deleted));
        ensure(gone, "a deleted issue is still read")
    }

    /// Nothing changed since the last sweep, so the next one has nothing to say.
    async fn nothing_new(&self, watched: &mut Watched) -> Checked {
        let namespace = &self.subject.namespace;
        let next = self.sweep(namespace, Some(&watched.detection)).await?;
        let of = &watched.repository.key;
        let changed = next.changed.iter().any(|one| one.repository == *of);
        let events = next.events.iter().any(|one| one.repository == *of);
        watched.detection = next;
        ensure(!changed && !events, "it flags what it flagged before")
    }

    async fn repository_changes(&self, parts: &mut Parts, mut watched: Watched) {
        let renamed = self.name("renamed");
        let changes = [
            (
                "a rename",
                Change::Rename { to: &renamed },
                RepositoryEventKind::Renamed,
            ),
            (
                "a visibility change",
                Change::MakePrivate,
                RepositoryEventKind::VisibilityChanged,
            ),
            ("an archive", Change::Archive, RepositoryEventKind::Archived),
        ];
        for (name, change, event) in changes {
            let seen = self.flagged(&mut watched, change, Flagged::Event(event));
            let seen = seen.await;
            if seen.is_ok() && matches!(change, Change::Rename { .. }) {
                watched.path.name.clone_from(&renamed);
            }
            parts.add(name, seen.map(|_| ()));
        }
        let deleted = self.deleted(&mut watched).await;
        parts.add("a repository's deletion", deleted);
    }

    async fn deleted(&self, watched: &mut Watched) -> Checked {
        let stage = &self.subject.stage;
        stage.delete_repository(&watched.path).await?;
        self.sees(watched, Flagged::Event(RepositoryEventKind::Vanished))
            .await?;
        let read = self.read(watched, watched.repository.clone(), None);
        let gone = matches!(read.await, Err(Outcome::NotFound | Outcome::Deleted));
        ensure(gone, "a deleted repository is still read")
    }
}

/// A PNG of one pixel, which any forge takes for an image.
const PIXEL: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0x50,
    0x0f, 0x00, 0x04, 0x85, 0x01, 0x80, 0x84, 0xa9, 0x8c, 0x21, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];
