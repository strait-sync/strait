// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: Apache-2.0

//! KIT-C1: what a connector writes of each kind reads back as its results say.

use jiff::Timestamp;
use jiff::civil::Date;
use strait_sdk::field_mask::FieldMask;
use strait_sdk::model::{IssueState, MilestoneState, ObjectKind, Visibility};
use strait_sdk::protocol::{
    Action, BlobUpload, CopyKey, ReplicaAsset, ReplicaComment, ReplicaIssue, ReplicaKey,
    ReplicaLabel, ReplicaMilestone, ReplicaObject, ReplicaRelease, ReplicaSettings, WriteItem,
    Written,
};

use super::uploads::attachment;
use super::{SOURCE, World, fingerprint, item, mask, named, repository, whole};
use crate::report::{Checked, Fact, Flaw, Parts, ensure};

/// An object of a replica, written once, and what it is written again as.
struct Draft {
    name: &'static str,
    kind: ObjectKind,
    parent: Option<CopyKey>,
    object: ReplicaObject,
    fields: Vec<&'static str>,
    edited: ReplicaObject,
    edited_fields: Vec<&'static str>,
}

impl World<'_> {
    /// KIT-C1.
    pub(super) async fn writes(&self, parts: &mut Parts) {
        let replica = self.replica("writes", Visibility::Public).await;
        let Some(replica) = parts.needs("a replica", replica) else {
            return;
        };
        let replayed = self.repository_replayed(&replica).await;
        parts.add("a replayed write of the replica", replayed);
        let replayed = self.settings_replayed().await;
        parts.add("a replayed write of a replica's settings", replayed);
        let label = self.written(parts, &replica, label()).await;
        let milestone = self.written(parts, &replica, milestone()).await;
        let (closed, of_closed) = match self.declared_not_held(CLOSED_MILESTONE) {
            true => self.closed_after_its_issue(parts, &replica, &label).await,
            false => {
                let closed = self.written(parts, &replica, closed_milestone()).await;
                let of_closed = issue("an issue of a closed milestone", &label, copy_of(&closed));
                let of_closed = self.written(parts, &replica, of_closed).await;
                (closed, of_closed)
            }
        };
        let issue = issue("an issue", &label, copy_of(&milestone));
        let issue = self.written(parts, &replica, issue).await;
        let comment = match &issue {
            Some((_, copy)) => self.written(parts, &replica, comment(copy)).await,
            None => None,
        };
        if let Some((_, issue)) = &issue {
            let attached = self.attached_as_sent(&replica, issue).await;
            parts.add("an attachment", attached);
        }
        let batch: Vec<_> = [label, milestone, closed, of_closed, issue, comment]
            .into_iter()
            .flatten()
            .collect();
        let replayed = self.batch_replayed(&replica, batch).await;
        parts.add("a replayed batch", replayed);
        let released = self.release_and_asset(parts).await;
        parts.add("a release and an asset", released);
    }

    /// Writes one object, reads it back, and writes the same edit of it twice.
    async fn written(
        &self,
        parts: &mut Parts,
        replica: &ReplicaKey,
        draft: Draft,
    ) -> Option<(Draft, CopyKey)> {
        let created = self.created(replica, &draft).await;
        let (written, copy) = parts.needs(draft.name, created)?;
        let agrees = self.agrees(replica, &draft, &written, &copy).await;
        parts.add(draft.name, agrees);
        Some((draft, copy))
    }

    /// Writes a milestone, an issue in it, then closes it, where the probe declares that an
    /// instance puts no issue in a closed one: the issue is still in it, and an issue created
    /// since isn't, or what is declared is out of date.
    async fn closed_after_its_issue(
        &self,
        parts: &mut Parts,
        replica: &ReplicaKey,
        label: &Option<(Draft, CopyKey)>,
    ) -> (Option<(Draft, CopyKey)>, Option<(Draft, CopyKey)>) {
        let milestone = closed_milestone();
        let created = self.created(replica, &milestone).await;
        let Some((written, copy)) = parts.needs(milestone.name, created) else {
            return (None, None);
        };
        let of_closed = issue("an issue of a milestone to close", label, Some(&copy));
        let of_closed = self.written(parts, replica, of_closed).await;
        let ignored = issue("a closed milestone put on an issue", label, Some(&copy));
        let closed = self.agrees(replica, &milestone, &written, &copy).await;
        parts.add(milestone.name, closed);
        if let Some((draft, copy)) = &of_closed {
            let kept = self.still_in_its_milestone(replica, draft, copy).await;
            parts.add("an issue of a closed milestone", kept);
        }
        let left_out = self.left_out_of_its_milestone(replica, &ignored).await;
        parts.add(ignored.name, left_out);
        (Some((milestone, copy)), of_closed)
    }

    /// Whether an issue is in the milestone it was put in, closed since, and stays in it once
    /// edited.
    async fn still_in_its_milestone(
        &self,
        replica: &ReplicaKey,
        draft: &Draft,
        copy: &CopyKey,
    ) -> Checked {
        for edited in [false, true] {
            if edited {
                whole(
                    self.write(self.main(), edit(replica, draft, copy.clone()))
                        .await?,
                )?;
            }
            let read = self.copy(replica, None, ObjectKind::Issue, copy).await?;
            ensure(
                milestone_of(&read) == milestone_of(&draft.object),
                "an issue left the milestone it was in, closed since",
            )?;
        }
        Ok(())
    }

    /// Whether a new issue is left out of the closed milestone it is sent in, as declared.
    async fn left_out_of_its_milestone(&self, replica: &ReplicaKey, draft: &Draft) -> Checked {
        let (_, copy) = self.created(replica, draft).await?;
        let read = self.copy(replica, None, ObjectKind::Issue, &copy).await?;
        ensure(
            milestone_of(&read).is_none(),
            "a closed milestone takes an issue, though declared not to",
        )
    }

    async fn created(
        &self,
        replica: &ReplicaKey,
        draft: &Draft,
    ) -> Result<(Written, CopyKey), Flaw> {
        let mark = self.main().traffic.mark();
        let (parent, object) = (draft.parent.as_ref(), draft.object.clone());
        let written = self.make(replica, parent, object, &draft.fields).await?;
        let copy = named(&written)?;
        // Its dates and its fingerprint are what a read says, never what the create answered.
        let asked = self.main().traffic.since(mark);
        let last = |reads: bool| asked.iter().rposition(|one| one.reads() == reads);
        ensure(
            last(true) > last(false),
            "a create's result isn't of a read made after it",
        )?;
        Ok((written, copy))
    }

    /// Whether a copy is stored as sent and as its create's result says of it, and then as an
    /// edit of it, written twice.
    async fn agrees(
        &self,
        replica: &ReplicaKey,
        draft: &Draft,
        written: &Written,
        copy: &CopyKey,
    ) -> Checked {
        let sent = (&draft.object, &draft.fields[..]);
        self.stored(replica, draft, copy, sent, written).await?;
        let mut ends = Vec::new();
        for _ in 0..2 {
            let item = edit(replica, draft, copy.clone());
            let written = whole(self.write(self.main(), item).await?)?;
            let sent = (&draft.edited, &draft.edited_fields[..]);
            ends.push(self.stored(replica, draft, copy, sent, &written).await?);
        }
        ensure(ends[0] == ends[1], "a replayed write ends otherwise")
    }

    /// Reads a copy back, and holds its fields to what was sent of them, and its fingerprint to
    /// the one its write's result gives. The kit sends what any forge can store, by a credential
    /// that may write it all: only a field the probe declares the instance can't keep reads
    /// otherwise, and the result tells of it too. The fingerprint read.
    async fn stored(
        &self,
        replica: &ReplicaKey,
        draft: &Draft,
        copy: &CopyKey,
        (sent, fields): (&ReplicaObject, &[&'static str]),
        written: &Written,
    ) -> Result<String, Flaw> {
        let read = self.copy(replica, draft.parent.as_ref(), draft.kind, copy);
        let read = read.await?;
        let of = |object, fields: &[&str]| fingerprint(object, FieldMask::new(&mask(fields)));
        let stored = of(&read, fields);
        ensure(
            written.fingerprint.as_ref() == Some(&stored),
            "the written fingerprint isn't that of the copy read back",
        )?;
        for field in fields {
            let kept = of(&read, &[field]) == of(sent, &[field]);
            let mut told = written.degraded.iter().chain(&written.dropped);
            let told = self.declared_lost(draft.kind, field) && told.any(|told| told == field);
            if !kept && !told {
                let flaw = Flaw::failed("a field isn't stored as sent, nor declared lost");
                return Err(flaw.with(Fact::Word(field)));
            }
        }
        Ok(stored)
    }

    /// The settings the engine computes for a replica, among those the manifest declares
    /// (ENG-67). No read returns them: the write's result says which it found dropped.
    async fn settings_replayed(&self) -> Checked {
        let replica = self.replica("settings", Visibility::Public).await?;
        let manifest = self.main().connector.manifest();
        let declares = |setting: &str| {
            let name = format!("replica_settings.{setting}");
            let mut declared = manifest.capabilities.iter();
            declared.any(|declared| declared.name == name)
        };
        let tracker = format!("{SOURCE}/issues");
        let settings = ReplicaSettings {
            features_off: true,
            forking_off: declares("forking_off").then_some(true),
            issue_tracker: declares("issue_tracker").then_some(tracker),
            lfs_off: Some(true),
            protected_branch: declares("protected_branch").then(|| "main".into()),
            signpost: Some(SOURCE.into()),
        };
        let fields = [
            ("features_off", true),
            ("forking_off", settings.forking_off.is_some()),
            ("issue_tracker", settings.issue_tracker.is_some()),
            ("lfs_off", true),
            ("protected_branch", settings.protected_branch.is_some()),
            ("signpost", true),
        ];
        let fields = fields.into_iter().filter(|(_, set)| *set);
        let fields: Vec<_> = fields.map(|(field, _)| field).collect();
        let settings = ReplicaObject::ReplicaSettings(settings);
        let mut ends = Vec::new();
        for _ in 0..2 {
            let write = item(Action::Update, &replica, settings.clone(), &fields);
            let written = whole(self.write(self.main(), write).await?)?;
            ensure(
                written.key.key == replica.key,
                "a write names another replica",
            )?;
            let lost = fields.iter().find(|field| {
                let mut dropped = written.dropped.iter();
                dropped.any(|dropped| dropped == *field)
            });
            if let Some(field) = lost {
                return Err(Flaw::failed("a setting isn't kept").with(Fact::Word(field)));
            }
            ends.push((written.degraded, written.dropped));
        }
        ensure(ends[0] == ends[1], "a replayed write ends otherwise")
    }

    async fn repository_replayed(&self, replica: &ReplicaKey) -> Checked {
        let described = strait_sdk::protocol::ReplicaRepository {
            description: Some("Made by Strait's conformance kit".into()),
            topics: vec!["strait-kit".into()],
            ..repository(&replica.path.name, Visibility::Public)
        };
        let fields = ["description", "topics"];
        let mut ends = Vec::new();
        for _ in 0..2 {
            let key = self
                .change(self.main(), replica, described.clone(), &fields)
                .await?;
            let read = strait_sdk::protocol::ReadCopy {
                replica: key,
                parent: None,
                kind: ObjectKind::Repository,
                copy: None,
            };
            ends.push(self.main().connector.read_copy(read).await?);
        }
        let mask = mask(&fields);
        let sent = ReplicaObject::Repository(described);
        let of = |object| fingerprint(object, FieldMask::new(&mask));
        ensure(ends[0] == ends[1], "a replayed write ends otherwise")?;
        ensure(
            of(&ends[0]) == of(&sent),
            "a replica's fields read back otherwise than written",
        )
    }

    /// Writes one edit of each object twice, in one batch each time.
    async fn batch_replayed(&self, replica: &ReplicaKey, batch: Vec<(Draft, CopyKey)>) -> Checked {
        if batch.is_empty() {
            return Err(Flaw::skipped("nothing was written to replay"));
        }
        let mut ends = Vec::new();
        for _ in 0..2 {
            let items = batch.iter();
            let items = items.map(|(draft, copy)| edit(replica, draft, copy.clone()));
            let results = self.main().write(items.collect()).await;
            ensure(
                results.len() == batch.len(),
                "a batch has no result an item",
            )?;
            let mut end = Vec::new();
            for ((draft, copy), result) in batch.iter().zip(results) {
                let written = whole(result?)?;
                ensure(
                    written.key.key == replica.key,
                    "a write names another replica",
                )?;
                let sent = (&draft.edited, &draft.edited_fields[..]);
                end.push(self.stored(replica, draft, copy, sent, &written).await?);
            }
            ends.push(end);
        }
        ensure(ends[0] == ends[1], "a replayed batch ends otherwise")
    }

    /// No operation reads an attachment back: its upload's result is held to what was sent. The
    /// bytes its link serves are KIT-C16's.
    async fn attached_as_sent(&self, replica: &ReplicaKey, on: &CopyKey) -> Checked {
        self.uploads()?;
        let written = self.attach(self.main(), replica, on, None).await?;
        named(&written)?;
        is_of(written.fingerprint.as_deref(), &attachment(), &["name"])
    }

    /// A release on a tag that was pushed, then an asset on it.
    async fn release_and_asset(&self, parts: &mut Parts) -> Checked {
        let replica = self.tagged_replica("released").await?;
        let release = self.written(parts, &replica, release()).await;
        let Some((_, release)) = release else {
            return Err(Flaw::skipped("no release was written for an asset"));
        };
        let draft = asset(&release);
        let upload = BlobUpload {
            blob: self
                .main()
                .traffic
                .hold(b"Made by Strait's conformance kit."),
            mask: mask(&draft.fields),
            object: draft.object.clone(),
            parent: Some(release),
            replica: replica.clone(),
            resume: None,
        };
        let written = whole(self.upload(self.main(), upload).await?)?;
        let copy = named(&written)?;
        self.agrees(&replica, &draft, &written, &copy).await
    }
}

/// Whether a result's fingerprint is that of the fields sent.
fn is_of(written: Option<&str>, sent: &ReplicaObject, fields: &[&'static str]) -> Checked {
    let sent = fingerprint(sent, FieldMask::new(&mask(fields)));
    ensure(
        written == Some(&*sent),
        "the written fingerprint isn't that of what was sent",
    )
}

fn edit(replica: &ReplicaKey, draft: &Draft, copy: CopyKey) -> WriteItem {
    let object = draft.edited.clone();
    WriteItem {
        copy: Some(copy),
        parent: draft.parent.clone(),
        ..item(Action::Update, replica, object, &draft.edited_fields)
    }
}

fn copy_of(made: &Option<(Draft, CopyKey)>) -> Option<&CopyKey> {
    made.as_ref().map(|(_, copy)| copy)
}

fn milestone_of(object: &ReplicaObject) -> Option<&str> {
    match object {
        ReplicaObject::Issue(issue) => issue.milestone.as_deref(),
        _ => None,
    }
}

/// The capability of putting an issue in a closed milestone.
const CLOSED_MILESTONE: &str = "issue.closed_milestone";

/// When what the kit writes was made on its source.
const MADE: Timestamp = Timestamp::constant(1_614_852_000, 0);

fn label() -> Draft {
    let of = |description: &str| {
        ReplicaObject::Label(ReplicaLabel {
            name: "kit label".into(),
            color: "#1d76db".into(),
            description: description.into(),
        })
    };
    Draft {
        name: "a label",
        kind: ObjectKind::Label,
        parent: None,
        object: of("What the kit writes"),
        fields: vec!["name", "color", "description"],
        edited: of("What the kit writes again"),
        edited_fields: vec!["description"],
    }
}

fn milestone() -> Draft {
    let of = |description: &str| ReplicaMilestone {
        title: "Kit milestone".into(),
        description: description.into(),
        state: MilestoneState::Open,
        due: Some(Date::constant(2031, 3, 14)),
    };
    Draft {
        name: "a milestone",
        kind: ObjectKind::Milestone,
        parent: None,
        object: ReplicaObject::Milestone(of("What the kit writes")),
        fields: vec!["title", "description", "state", "due"],
        edited: ReplicaObject::Milestone(of("What the kit writes again")),
        edited_fields: vec!["description"],
    }
}

/// A milestone its edit closes, as that of most issues a source has had for long.
fn closed_milestone() -> Draft {
    let of = |state| {
        ReplicaObject::Milestone(ReplicaMilestone {
            title: "Kit milestone, closed".into(),
            description: String::new(),
            state,
            due: None,
        })
    };
    Draft {
        name: "a milestone to close",
        kind: ObjectKind::Milestone,
        parent: None,
        object: of(MilestoneState::Open),
        fields: vec!["title", "state"],
        edited: of(MilestoneState::Closed),
        edited_fields: vec!["state"],
    }
}

fn issue(
    name: &'static str,
    label: &Option<(Draft, CopyKey)>,
    milestone: Option<&CopyKey>,
) -> Draft {
    let key = |copy: Option<&CopyKey>| copy.map(|copy| copy.key.clone());
    let of = |title: &str, state| {
        ReplicaObject::Issue(ReplicaIssue {
            labels: key(copy_of(label)).into_iter().collect(),
            milestone: key(milestone),
            state,
            created_at: Some(MADE),
            ..super::issue(title, "What the kit *writes*.")
        })
    };
    let fields = [
        "title",
        "body",
        "state",
        "created_at",
        "labels",
        "milestone",
    ];
    Draft {
        name,
        kind: ObjectKind::Issue,
        parent: None,
        object: of("Kit issue", IssueState::Closed),
        fields: fields.to_vec(),
        edited: of("Kit issue, edited", IssueState::Open),
        edited_fields: vec!["title", "state"],
    }
}

fn comment(on: &CopyKey) -> Draft {
    let of = |body: &str| {
        ReplicaObject::Comment(ReplicaComment {
            body: body.into(),
            created_at: Some(MADE),
        })
    };
    Draft {
        name: "a comment",
        kind: ObjectKind::Comment,
        parent: Some(on.clone()),
        object: of("What the kit *writes*."),
        fields: vec!["body", "created_at"],
        edited: of("What the kit *writes* again."),
        edited_fields: vec!["body"],
    }
}

fn release() -> Draft {
    let of = |body: &str| {
        ReplicaObject::Release(ReplicaRelease {
            tag: "v1".into(),
            name: "Kit release".into(),
            body: body.into(),
            prerelease: true,
            latest: None,
            published_at: Some(MADE),
        })
    };
    Draft {
        name: "a release",
        kind: ObjectKind::Release,
        parent: None,
        object: of("What the kit *writes*."),
        fields: vec!["name", "body", "prerelease"],
        edited: of("What the kit *writes* again."),
        edited_fields: vec!["body"],
    }
}

fn asset(of: &CopyKey) -> Draft {
    let object = |name: &str| {
        ReplicaObject::Asset(ReplicaAsset {
            name: name.into(),
            label: None,
            url: None,
        })
    };
    Draft {
        name: "an asset",
        kind: ObjectKind::Asset,
        parent: Some(of.clone()),
        object: object("kit.txt"),
        fields: vec!["name"],
        edited: object("kit-again.txt"),
        edited_fields: vec!["name"],
    }
}

#[cfg(test)]
mod tests {
    use strait_sdk::protocol::ReplicaAttachment;

    use super::*;

    #[test]
    fn an_attachments_result_is_of_the_file_sent_alone() {
        let of = |name: &str| {
            let attachment = ReplicaObject::Attachment(ReplicaAttachment {
                held_by: Some(ObjectKind::Issue),
                name: name.into(),
            });
            fingerprint(&attachment, FieldMask::new(&mask(&["name"])))
        };
        let checked = |written: Option<&str>| is_of(written, &attachment(), &["name"]);
        assert_eq!(checked(Some(&of("kit.txt"))), Ok(()));
        assert!(checked(Some(&of("kit-1.txt"))).is_err(), "another name");
        assert!(checked(None).is_err(), "a result that says nothing of it");
    }
}
